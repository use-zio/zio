/*
 * C embedding SDK example / acceptance program (ADR-094).
 *
 * Usage:  embed-demo PATH-TO-demo.zioc
 *
 * It exercises the whole published ABI: version query, a zero-grant
 * session, artifact load, calls, UTF-8/bytes/BigInt round trips, a
 * synchronous host callback (including the refused re-entrant call), a
 * second isolated session, a foreign-thread refusal, fuel exhaustion, a
 * truncated result struct and an idempotent close. Exit status is 0 when
 * every check passed.
 */

#include "zio.h"

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures = 0;

#define CHECK(cond, ...)                                          \
  do {                                                            \
    if (!(cond)) {                                                \
      fprintf(stderr, "FAIL %s:%d: ", __FILE__, __LINE__);        \
      fprintf(stderr, __VA_ARGS__);                               \
      fprintf(stderr, "\n");                                      \
      failures++;                                                 \
    }                                                             \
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

static zio_value value_nil(void) {
  zio_value value;
  memset(&value, 0, sizeof value);
  value.kind = ZIO_VALUE_NIL;
  return value;
}

static zio_value value_int(int64_t integer) {
  zio_value value = value_nil();
  value.kind = ZIO_VALUE_INT64;
  value.as.int64 = integer;
  return value;
}

static zio_value value_text(const char *text) {
  zio_value value = value_nil();
  value.kind = ZIO_VALUE_UTF8;
  value.as.utf8.ptr = text;
  value.as.utf8.len = strlen(text);
  return value;
}

static zio_value value_bytes(const uint8_t *bytes, size_t len) {
  zio_value value = value_nil();
  value.kind = ZIO_VALUE_BYTES;
  value.as.bytes.ptr = bytes;
  value.as.bytes.len = len;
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
  uint8_t *bytes = malloc((size_t)size + 1);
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

/* ── Synchronous host callback ─────────────────────────────────────── */

static zio_session *callback_session;
static int reentry_checked = 0;
static zio_status reentry_status = ZIO_OK;
static char reentry_class[64];

static zio_status host_double(void *user, const zio_value *args, size_t argc,
                              zio_value *out) {
  (void)user;

  /* A re-entrant call on the same session must be refused with the
   * runtime's module-session-busy error, not reset the budget. */
  zio_value first = value_int(1);
  zio_value second = value_int(2);
  zio_value call_args[2] = {first, second};
  zio_call_result reentry;
  reset_call_result(&reentry);
  reentry_status =
      zio_session_call(callback_session, "embed.demo", "add", call_args, 2,
                       &reentry);
  if (reentry.error_class != NULL) {
    snprintf(reentry_class, sizeof reentry_class, "%s", reentry.error_class);
  }
  reentry_checked = 1;
  zio_result_free(&reentry);

  if (argc != 1 || args[0].kind != ZIO_VALUE_INT64) {
    return ZIO_ERR_INVALID_ARGUMENT;
  }
  *out = value_int(args[0].as.int64 * 2);
  return ZIO_OK;
}

/* ── Foreign-thread call ───────────────────────────────────────────── */

static zio_session *thread_session;
static zio_status thread_status = ZIO_OK;

static void *thread_main(void *arg) {
  (void)arg;
  zio_call_result result;
  reset_call_result(&result);
  thread_status =
      zio_session_call(thread_session, "embed.demo", "add", NULL, 0, &result);
  zio_result_free(&result);
  return NULL;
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

  /* 1. Report the ABI version. */
  uint32_t abi = zio_embed_abi_version();
  printf("abi %u.%u (packed %u)\n", (unsigned)(abi >> 16),
         (unsigned)(abi & 0xffffu), (unsigned)abi);
  CHECK((abi >> 16) == ZIO_EMBED_ABI_MAJOR, "major version mismatch");
  CHECK((abi & 0xffffu) == ZIO_EMBED_ABI_MINOR, "minor version mismatch");

  /* 2. Open a zero-grant session with a small per-operation fuel budget. */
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
  callback_session = session;

  /* 3. Load the artifact. */
  zio_load_result loaded;
  reset_load_result(&loaded);
  status = zio_session_load(session, artifact, artifact_len, "embed.demo",
                            &loaded);
  CHECK(status == ZIO_OK, "load: status %d class %s message %s", (int)status,
        loaded.error_class ? loaded.error_class : "-",
        loaded.error_message ? loaded.error_message : "-");
  CHECK(loaded.module != NULL && strcmp(loaded.module, "embed.demo") == 0,
        "loaded module name: %s", loaded.module ? loaded.module : "(null)");
  CHECK(loaded.export_count >= 4, "expected exports, got %zu",
        loaded.export_count);
  printf("loaded %s with %zu exports (%llu fuel)\n",
         loaded.module ? loaded.module : "(null)", loaded.export_count,
         (unsigned long long)loaded.fuel_spent);
  zio_load_result_free(&loaded);

  /* 4. Call `add`: 20 + 22 = 42. */
  zio_call_result result;
  reset_call_result(&result);
  zio_value add_args[2] = {value_int(20), value_int(22)};
  status = zio_session_call(session, "embed.demo", "add", add_args, 2, &result);
  CHECK(status == ZIO_OK, "add: status %d class %s", (int)status,
        result.error_class ? result.error_class : "-");
  CHECK(result.value.kind == ZIO_VALUE_INT64 && result.value.as.int64 == 42,
        "add returned %d", (int)result.value.as.int64);
  printf("add(20, 22) = %lld\n", (long long)result.value.as.int64);
  zio_result_free(&result);

  /* A result struct below the ABI-0.1 prefix is refused, and the library
   * must not write past the declared capacity (the guard stays intact). */
  struct {
    uint32_t struct_size;
    uint32_t status;
    uint64_t guard;
  } truncated = {8, 0, UINT64_C(0xdeadbeef)};
  status = zio_session_call(session, "embed.demo", "add", add_args, 2,
                            (zio_call_result *)&truncated);
  CHECK(status == ZIO_ERR_INVALID_ARGUMENT, "truncated capacity status %d",
        (int)status);
  CHECK(truncated.status == ZIO_ERR_INVALID_ARGUMENT,
        "truncated result status %u", (unsigned)truncated.status);
  CHECK(truncated.guard == UINT64_C(0xdeadbeef),
        "library wrote past the declared capacity");
  printf("truncated result capacity refused\n");

  /* 5. Round-trip UTF-8 and bytes. */
  const char *text = "h\xc3\xa9llo \xe2\x86\x92 \xe4\xb8\x96\xe7\x95\x8c";
  zio_value text_arg = value_text(text);
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "echo-text", &text_arg, 1,
                            &result);
  CHECK(status == ZIO_OK, "echo-text: status %d", (int)status);
  CHECK(result.value.kind == ZIO_VALUE_UTF8 &&
            result.value.as.utf8.len == strlen(text) &&
            memcmp(result.value.as.utf8.ptr, text, strlen(text)) == 0,
        "echo-text round trip");
  printf("echo-text round-trip: %zu bytes\n", result.value.as.utf8.len);
  zio_result_free(&result);

  const uint8_t payload[] = {0x00, 0x01, 0x02, 0xff, 0xfe};
  zio_value bytes_arg = value_bytes(payload, sizeof payload);
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "echo-bytes", &bytes_arg, 1,
                            &result);
  CHECK(status == ZIO_OK, "echo-bytes: status %d", (int)status);
  CHECK(result.value.kind == ZIO_VALUE_BYTES &&
            result.value.as.bytes.len == sizeof payload &&
            memcmp(result.value.as.bytes.ptr, payload, sizeof payload) == 0,
        "echo-bytes round trip");
  printf("echo-bytes round-trip: %zu bytes\n", result.value.as.bytes.len);
  zio_result_free(&result);

  /* 6. BigInt: exact sign plus big-endian magnitude. */
  static const uint8_t expected_magnitude[] = {0x01, 0x8e, 0xe9, 0x0f, 0xf6,
                                               0xc3, 0x73, 0xe0, 0xee, 0x4e,
                                               0x3f, 0x0a, 0xd2};
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "big", NULL, 0, &result);
  CHECK(status == ZIO_OK, "big: status %d", (int)status);
  CHECK(result.value.kind == ZIO_VALUE_BIGINT &&
            result.value.as.bigint.sign == 1 &&
            result.value.as.bigint.len == sizeof expected_magnitude &&
            memcmp(result.value.as.bigint.magnitude, expected_magnitude,
                   sizeof expected_magnitude) == 0,
        "big is not 123456789012345678901234567890");
  printf("big = sign %d, %zu magnitude bytes\n", (int)result.value.as.bigint.sign,
         result.value.as.bigint.len);
  zio_value big_value = result.value;
  reset_call_result(&result);
  status =
      zio_session_call(session, "embed.demo", "echo-big", &big_value, 1, &result);
  CHECK(status == ZIO_OK, "echo-big: status %d", (int)status);
  CHECK(result.value.kind == ZIO_VALUE_BIGINT &&
            result.value.as.bigint.sign == big_value.as.bigint.sign &&
            result.value.as.bigint.len == big_value.as.bigint.len &&
            memcmp(result.value.as.bigint.magnitude, big_value.as.bigint.magnitude,
                   big_value.as.bigint.len) == 0,
        "big round trip is not lossless");
  zio_result_free(&result);

  /* 7. Synchronous host callback invoked from Zio. */
  zio_value callback_value = value_nil();
  callback_value.kind = ZIO_VALUE_CALLBACK;
  callback_value.as.callback.fn = host_double;
  callback_value.as.callback.user = NULL;
  zio_value call_host_args[2] = {callback_value, value_int(21)};
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "call-host", call_host_args,
                            2, &result);
  CHECK(status == ZIO_OK, "call-host: status %d", (int)status);
  CHECK(result.value.kind == ZIO_VALUE_INT64 && result.value.as.int64 == 42,
        "host callback result");
  printf("host callback returned %lld\n", (long long)result.value.as.int64);
  zio_result_free(&result);
  CHECK(reentry_checked, "the callback never ran");
  CHECK(reentry_status == ZIO_ERR_BUSY, "re-entrant call status %d",
        (int)reentry_status);
  CHECK(strcmp(reentry_class, "module-session-busy") == 0,
        "re-entrant call class %s", reentry_class);
  printf("re-entrant call refused as %s\n", reentry_class);

  /* 8. Missing export: a structured error, and the session keeps working. */
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "missing", NULL, 0, &result);
  CHECK(status == ZIO_ERR_EXPORT_NOT_FOUND, "missing export status %d",
        (int)status);
  CHECK(result.error_class != NULL &&
            strcmp(result.error_class, "export-not-found") == 0,
        "missing export class %s",
        result.error_class ? result.error_class : "(null)");
  CHECK(result.error_message != NULL, "missing export message");
  printf("missing export: class %s\n", result.error_class);
  zio_result_free(&result);

  zio_value add_again[2] = {value_int(1), value_int(2)};
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "add", add_again, 2, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 3,
        "session must stay usable after an error");
  zio_result_free(&result);

  /* 9. A second session is isolated: its counter starts at zero. */
  zio_session *second = NULL;
  status = zio_session_open(&options, &second);
  CHECK(status == ZIO_OK && second != NULL, "second open: status %d",
        (int)status);
  reset_load_result(&loaded);
  status =
      zio_session_load(second, artifact, artifact_len, "embed.demo", &loaded);
  CHECK(status == ZIO_OK, "second load: status %d", (int)status);
  zio_load_result_free(&loaded);

  reset_call_result(&result);
  zio_session_call(session, "embed.demo", "bump", NULL, 0, &result);
  zio_result_free(&result);
  reset_call_result(&result);
  zio_session_call(session, "embed.demo", "bump", NULL, 0, &result);
  zio_result_free(&result);
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "count", NULL, 0, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 2, "first counter");
  zio_result_free(&result);
  reset_call_result(&result);
  status = zio_session_call(second, "embed.demo", "count", NULL, 0, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 0,
        "second session is not isolated: %lld",
        (long long)result.value.as.int64);
  printf("sessions isolated: %lld vs 0\n", 2LL);
  zio_result_free(&result);

  /* 10. A call from a spawned thread is refused before any heap
   *     access. A thread that never started must not be joined. */
  thread_session = session;
  pthread_t thread;
  int started = pthread_create(&thread, NULL, thread_main, NULL) == 0;
  CHECK(started, "pthread_create failed");
  if (started) {
    CHECK(pthread_join(thread, NULL) == 0, "pthread_join failed");
    CHECK(thread_status == ZIO_ERR_THREAD, "foreign-thread call status %d",
          (int)thread_status);
    printf("foreign-thread call refused with ZIO_ERR_THREAD\n");
  }

  /* 11. Exhaust the fuel budget; the next operation re-arms it. */
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "spin", NULL, 0, &result);
  CHECK(status == ZIO_ERR_BUDGET, "spin status %d", (int)status);
  CHECK(result.error_class != NULL &&
            strcmp(result.error_class, "fuel-exhausted") == 0,
        "spin class %s", result.error_class ? result.error_class : "(null)");
  printf("fuel exhausted: class %s\n", result.error_class);
  zio_result_free(&result);
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "add", add_again, 2, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 3,
        "a later call must work after fuel exhaustion");
  zio_result_free(&result);

  /* 12. Source evaluation is an independent entry point. */
  reset_call_result(&result);
  status = zio_session_eval(session, "(+ 20 22)", &result);
  CHECK(status == ZIO_OK && result.value.kind == ZIO_VALUE_INT64 &&
            result.value.as.int64 == 42,
        "eval: status %d", (int)status);
  zio_result_free(&result);
  printf("eval (+ 20 22) = 42\n");

  /* 13. `host/exit` is installed only by the CLI script launcher. An
   * embedded session has no exit binding, so the attempt is a typed error
   * and the host process survives. */
  reset_call_result(&result);
  status = zio_session_eval(session, "(host/exit 3)", &result);
  CHECK(status != ZIO_OK, "host/exit must not terminate the embedded host");
  CHECK(result.error_message != NULL, "host/exit error message");
  printf("host/exit refused: class %s\n",
         result.error_class ? result.error_class : "(null)");
  zio_result_free(&result);
  reset_call_result(&result);
  status = zio_session_call(session, "embed.demo", "add", add_again, 2, &result);
  CHECK(status == ZIO_OK && result.value.as.int64 == 3,
        "session must stay usable after host/exit");
  zio_result_free(&result);

  /* 14. Close twice: the second close is a no-op, not a use-after-free. */
  zio_session_close(session);
  zio_session_close(session);
  zio_session_close(second);
  zio_session_close(second);
  zio_session_close(NULL);
  printf("closed twice\n");

  free(artifact);
  if (failures != 0) {
    fprintf(stderr, "%d check(s) failed\n", failures);
    return 1;
  }
  printf("PASS\n");
  return 0;
}
