/*
 * External C host probe for the Zio embedding SDK (ADR-094, R3).
 *
 * The program is compiled and linked against ONLY the unpacked SDK
 * (`include/zio.h` plus the static library) and one portable `.zioc`
 * artifact. It never sees the checkout, the Rust sources or the CLI:
 * whatever the release archive carries is what the host gets.
 *
 * Every check is an observable behaviour of the published ABI:
 *   - the ABI version query and its refusal of an incompatible caller,
 *   - a failed load committing nothing,
 *   - calls, their structured errors and the size-negotiated result,
 *   - the default zero-grant session,
 *   - two isolated sessions,
 *   - the release of result buffers and the idempotent session close.
 *
 * Usage: embed-host-probe PATH-TO-demo.zioc
 * Exit status is 0 when every check passed.
 */

#include "zio.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#include <windows.h>
typedef HANDLE zio_thread;
#else
#include <pthread.h>
typedef pthread_t zio_thread;
#endif

static int failures = 0;

#define CHECK(cond, ...)                                    \
  do {                                                      \
    if (!(cond)) {                                          \
      fprintf(stderr, "FAIL %s:%d: ", __FILE__, __LINE__);  \
      fprintf(stderr, __VA_ARGS__);                         \
      fprintf(stderr, "\n");                                \
      failures++;                                           \
    }                                                       \
  } while (0)

/* Result structs are size-negotiated: zero them and declare their size. */
static void reset_call_result(zio_call_result *result) {
  memset(result, 0, sizeof *result);
  result->struct_size = (uint32_t)sizeof *result;
}

static void reset_load_result(zio_load_result *result) {
  memset(result, 0, sizeof *result);
  result->struct_size = (uint32_t)sizeof *result;
}

static zio_value value_int(int64_t integer) {
  zio_value value;
  memset(&value, 0, sizeof value);
  value.kind = ZIO_VALUE_INT64;
  value.as.int64 = integer;
  return value;
}

static uint8_t *read_file(const char *path, size_t *out_len) {
  FILE *file = fopen(path, "rb");
  if (file == NULL) {
    perror(path);
    return NULL;
  }
  if (fseek(file, 0, SEEK_END) != 0) {
    fclose(file);
    return NULL;
  }
  long size = ftell(file);
  if (size < 0) {
    fclose(file);
    return NULL;
  }
  rewind(file);
  uint8_t *bytes = (uint8_t *)malloc((size_t)size + 1);
  if (bytes == NULL) {
    fclose(file);
    return NULL;
  }
  size_t read = fread(bytes, 1, (size_t)size, file);
  fclose(file);
  if (read != (size_t)size) {
    free(bytes);
    return NULL;
  }
  bytes[size] = 0;
  *out_len = (size_t)size;
  return bytes;
}

/* The demo module the release ships as its example artifact. */
static const char *MODULE = "embed.demo";

/* ── Foreign-thread call ───────────────────────────────────────────── */

static zio_session *thread_session;
static zio_status thread_status = ZIO_OK;

static void foreign_thread_call(void) {
  zio_call_result result;
  reset_call_result(&result);
  thread_status =
      zio_session_call(thread_session, MODULE, "add", NULL, 0, &result);
  zio_result_free(&result);
}

#if defined(_WIN32)
static DWORD WINAPI thread_main(LPVOID arg) {
  (void)arg;
  foreign_thread_call();
  return 0;
}

static int start_thread(zio_thread *thread) {
  *thread = CreateThread(NULL, 0, thread_main, NULL, 0, NULL);
  return *thread == NULL ? 0 : 1;
}

static int join_thread(zio_thread thread) {
  WaitForSingleObject(thread, INFINITE);
  CloseHandle(thread);
  return 1;
}
#else
static void *thread_main(void *arg) {
  (void)arg;
  foreign_thread_call();
  return NULL;
}

static int start_thread(zio_thread *thread) {
  return pthread_create(thread, NULL, thread_main, NULL) == 0;
}

static int join_thread(zio_thread thread) {
  return pthread_join(thread, NULL) == 0;
}
#endif

/* Escape a path for a Zio string literal. */
static void quote_path(const char *path, char *out, size_t cap) {
  size_t written = 0;
  for (size_t i = 0; path[i] != '\0'; i++) {
    char escaped[3];
    size_t len;
    if (path[i] == '\\' || path[i] == '"') {
      escaped[0] = '\\';
      escaped[1] = path[i];
      escaped[2] = '\0';
      len = 2;
    } else {
      escaped[0] = path[i];
      escaped[1] = '\0';
      len = 1;
    }
    if (written + len + 1 >= cap) {
      break;
    }
    memcpy(out + written, escaped, len);
    written += len;
  }
  out[written] = '\0';
}

int main(int argc, char **argv) {
  if (argc < 2) {
    fprintf(stderr, "usage: %s PATH-TO-demo.zioc\n", argv[0]);
    return 2;
  }
  size_t artifact_len = 0;
  uint8_t *artifact = read_file(argv[1], &artifact_len);
  if (artifact == NULL) {
    return 2;
  }

  /* 1. The runtime's ABI version must match the header it was built with. */
  uint32_t abi = zio_embed_abi_version();
  CHECK((abi >> 16) == ZIO_EMBED_ABI_MAJOR, "major version mismatch: %u",
        (unsigned)(abi >> 16));
  CHECK((abi & 0xffffu) == ZIO_EMBED_ABI_MINOR, "minor version mismatch: %u",
        (unsigned)(abi & 0xffffu));
  printf("abi %u.%u\n", (unsigned)(abi >> 16), (unsigned)(abi & 0xffffu));

  /* 2. An incompatible caller is refused, before any session exists. */
  zio_session_options options;
  memset(&options, 0, sizeof options);
  options.struct_size = (uint32_t)sizeof options;
  options.abi_major = ZIO_EMBED_ABI_MAJOR;
  options.abi_minor = ZIO_EMBED_ABI_MINOR;
  options.capabilities = 0;
  options.fuel = 100000;

  zio_session *session = NULL;
  zio_status status = zio_session_open(&options, &session);
  CHECK(status == ZIO_OK && session != NULL, "open: status %d", (int)status);
  if (status != ZIO_OK || session == NULL) {
    free(artifact);
    return 1;
  }
  zio_session_close(session);

  /* A caller whose ABI major differs is refused before any session
   * exists; so is one whose minor is newer than the runtime's. */
  options.abi_major = ZIO_EMBED_ABI_MAJOR + 1;
  session = NULL;
  status = zio_session_open(&options, &session);
  CHECK(status == ZIO_ERR_ABI_MISMATCH, "newer major status %d", (int)status);
  CHECK(session == NULL, "a refused open must not hand out a session");
  options.abi_major = ZIO_EMBED_ABI_MAJOR;
  options.abi_minor = ZIO_EMBED_ABI_MINOR + 1;
  session = NULL;
  status = zio_session_open(&options, &session);
  CHECK(status == ZIO_ERR_ABI_MISMATCH, "newer minor status %d", (int)status);
  CHECK(session == NULL, "a refused open must not hand out a session");
  options.abi_minor = ZIO_EMBED_ABI_MINOR;
  printf("incompatible ABI refused\n");

  /* 3. An unknown grant bit is refused: the runtime never widens a set. */
  options.abi_minor = ZIO_EMBED_ABI_MINOR;
  options.capabilities = (uint64_t)1 << 40;
  status = zio_session_open(&options, &session);
  CHECK(status == ZIO_ERR_INVALID_ARGUMENT, "unknown capability status %d",
        (int)status);
  options.capabilities = 0;

  /* 4. The zero-grant session opens and loads the artifact. */
  status = zio_session_open(&options, &session);
  CHECK(status == ZIO_OK && session != NULL, "open: status %d", (int)status);
  if (status != ZIO_OK || session == NULL) {
    free(artifact);
    return 1;
  }

  zio_load_result loaded;
  reset_load_result(&loaded);
  status = zio_session_load(session, artifact, artifact_len, MODULE, &loaded);
  CHECK(status == ZIO_OK, "load: status %d class %s message %s", (int)status,
        loaded.error_class ? loaded.error_class : "-",
        loaded.error_message ? loaded.error_message : "-");
  CHECK(loaded.module != NULL && strcmp(loaded.module, MODULE) == 0,
        "loaded module name: %s", loaded.module ? loaded.module : "(null)");
  CHECK(loaded.export_count >= 3, "expected exports, got %zu",
        loaded.export_count);
  int has_add = 0;
  for (size_t i = 0; i < loaded.export_count; i++) {
    if (loaded.exports != NULL && loaded.exports[i] != NULL &&
        strcmp(loaded.exports[i], "add") == 0) {
      has_add = 1;
    }
  }
  CHECK(has_add, "the artifact does not declare `add`");
  printf("loaded %s with %zu exports\n", loaded.module ? loaded.module : "-",
         loaded.export_count);
  zio_load_result_free(&loaded);

  /* 5. A failed load commits nothing: the loaded module stays callable. */
  reset_load_result(&loaded);
  const uint8_t garbage[] = {'n', 'o', 't', ' ', 'a', ' ', 'm', 'o', 'd', 'u',
                             'l', 'e'};
  status = zio_session_load(session, garbage, sizeof garbage, "embed.other",
                             &loaded);
  CHECK(status == ZIO_ERR_LOAD_FAILED, "garbage load status %d", (int)status);
  CHECK(loaded.error_class != NULL &&
            strcmp(loaded.error_class, "load-error") == 0,
        "garbage load class %s",
        loaded.error_class ? loaded.error_class : "(null)");
  zio_load_result_free(&loaded);

  zio_call_result result;
  reset_call_result(&result);
  zio_value add_args[2] = {value_int(20), value_int(22)};
  status = zio_session_call(session, MODULE, "add", add_args, 2, &result);
  CHECK(status == ZIO_OK, "add after a failed load: status %d", (int)status);
  CHECK(result.value.kind == ZIO_VALUE_INT64 && result.value.as.int64 == 42,
        "add returned %lld", (long long)result.value.as.int64);
  zio_result_free(&result);
  printf("add(20, 22) = 42\n");

  /* 6. A missing export is a structured error, and the session survives. */
  reset_call_result(&result);
  status = zio_session_call(session, MODULE, "missing", NULL, 0, &result);
  CHECK(status == ZIO_ERR_EXPORT_NOT_FOUND, "missing export status %d",
        (int)status);
  CHECK(result.error_class != NULL &&
            strcmp(result.error_class, "export-not-found") == 0,
        "missing export class %s",
        result.error_class ? result.error_class : "(null)");
  CHECK(result.error_message != NULL, "missing export message");
  zio_result_free(&result);
  reset_call_result(&result);
  status = zio_session_call(session, MODULE, "add", add_args, 2, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 42,
        "the session must stay usable after an error");
  zio_result_free(&result);

  /* 7. A result capacity below the ABI prefix is refused, and the library
   *    never writes past the declared size. */
  struct {
    uint32_t struct_size;
    uint32_t status;
    uint64_t guard;
  } truncated = {8, 0, UINT64_C(0xdeadbeef)};
  status = zio_session_call(session, MODULE, "add", add_args, 2,
                            (zio_call_result *)&truncated);
  CHECK(status == ZIO_ERR_INVALID_ARGUMENT, "truncated capacity status %d",
        (int)status);
  CHECK(truncated.status == ZIO_ERR_INVALID_ARGUMENT,
        "truncated result status %u", (unsigned)truncated.status);
  CHECK(truncated.guard == UINT64_C(0xdeadbeef),
        "the library wrote past the declared capacity");
  printf("truncated result capacity refused\n");

  /* 8. Releasing a result twice is a no-op, and the struct is reusable. */
  reset_call_result(&result);
  status = zio_session_call(session, MODULE, "add", add_args, 2, &result);
  CHECK(status == ZIO_OK, "add before the release: status %d", (int)status);
  zio_result_free(&result);
  zio_result_free(&result);
  reset_call_result(&result);
  status = zio_session_call(session, MODULE, "add", add_args, 2, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 42,
        "a reused result struct must work");
  zio_result_free(&result);
  printf("result release is idempotent\n");

  /* 9. The default session grants nothing: a file read is refused by
   *    name, before the host is asked anything. */
  char literal[4096];
  quote_path(argv[1], literal, sizeof literal);
  char source[4200];
  snprintf(source, sizeof source, "(slurp \"%s\")", literal);
  reset_call_result(&result);
  status = zio_session_eval(session, source, &result);
  CHECK(status == ZIO_ERR_CAPABILITY_DENIED, "zero-grant read status %d",
        (int)status);
  CHECK(result.error_class != NULL &&
            strcmp(result.error_class, "capability-denied") == 0,
        "zero-grant read class %s",
        result.error_class ? result.error_class : "(null)");
  zio_result_free(&result);
  printf("zero-grant session refused a file read\n");

  /* 10. Two sessions are isolated: the second one starts at zero. */
  zio_session *second = NULL;
  status = zio_session_open(&options, &second);
  CHECK(status == ZIO_OK && second != NULL, "second open: status %d",
        (int)status);
  if (second != NULL) {
    reset_load_result(&loaded);
    status = zio_session_load(second, artifact, artifact_len, MODULE, &loaded);
    CHECK(status == ZIO_OK, "second load: status %d", (int)status);
    zio_load_result_free(&loaded);

    reset_call_result(&result);
    zio_session_call(session, MODULE, "bump", NULL, 0, &result);
    zio_result_free(&result);
    reset_call_result(&result);
    zio_session_call(session, MODULE, "bump", NULL, 0, &result);
    zio_result_free(&result);
    reset_call_result(&result);
    status = zio_session_call(session, MODULE, "count", NULL, 0, &result);
    CHECK(status == ZIO_OK && result.value.as.int64 == 2, "first counter");
    zio_result_free(&result);
    reset_call_result(&result);
    status = zio_session_call(second, MODULE, "count", NULL, 0, &result);
    CHECK(status == ZIO_OK && result.value.as.int64 == 0,
          "the second session is not isolated: %lld",
          (long long)result.value.as.int64);
    zio_result_free(&result);
    printf("sessions isolated\n");
  }

  /* 11. A call from another thread is refused before any heap access. */
  thread_session = session;
  zio_thread thread;
  if (!start_thread(&thread)) {
    CHECK(0, "could not start the foreign thread");
  } else {
    /* The status is only meaningful once the thread has been joined. */
    if (join_thread(thread)) {
      CHECK(thread_status == ZIO_ERR_THREAD, "foreign-thread status %d",
            (int)thread_status);
      printf("foreign-thread call refused with ZIO_ERR_THREAD\n");
    } else {
      CHECK(0, "could not join the foreign thread");
    }
  }

  /* 12. Close is idempotent, and a closed session refuses further calls. */
  zio_session_close(session);
  zio_session_close(session);
  zio_session_close(NULL);
  if (second != NULL) {
    zio_session_close(second);
    zio_session_close(second);
  }
  reset_call_result(&result);
  status = zio_session_call(session, MODULE, "add", add_args, 2, &result);
  CHECK(status == ZIO_ERR_SESSION_CLOSED, "closed session status %d",
        (int)status);
  zio_result_free(&result);
  printf("closed sessions refuse further calls\n");

  free(artifact);
  if (failures != 0) {
    fprintf(stderr, "%d check(s) failed\n", failures);
    return 1;
  }
  printf("PASS\n");
  return 0;
}
