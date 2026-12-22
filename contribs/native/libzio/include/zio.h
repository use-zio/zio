/*
 * zio.h — versioned C embedding SDK for the Zio language runtime (ADR-094).
 *
 * A host opens a thread-affine session with an explicit grant set, loads a
 * portable `.zioc` artifact, and calls the exports the artifact declares.
 * Source evaluation is a separate entry point on the same session.
 *
 * ABI policy (ADR-094 §2):
 *   - ZIO_EMBED_ABI_MAJOR changes on a breaking layout, calling-convention,
 *     symbol or semantic change; the runtime refuses a caller whose major
 *     differs.
 *   - ZIO_EMBED_ABI_MINOR only grows: compatible extensions add entries or
 *     append fields to the end of a sized struct. Callers negotiate the
 *     available fields with `struct_size` and must zero-initialise reserved
 *     fields; fields past `struct_size` are treated as zero by the library.
 *   - The ABI is same-target: pointer and size_t width, endianness and the
 *     C calling convention are the host's; there is no cross-architecture
 *     marshalling.
 *   - No Rust type crosses this boundary: fixed-width scalars, pointer+len
 *     pairs and opaque ids only.
 *
 * Ownership:
 *   - Inputs (`zioc`, `module`, `export_name`, `source`, `args`) are borrowed
 *     for the duration of the call and are never retained.
 *   - Result buffers (`zio_call_result.value`, its error strings and every
 *     field of `zio_load_result`) are allocated by the library with malloc
 *     and are released ONLY by `zio_result_free` / `zio_load_result_free`.
 *     Those calls are safe to repeat and on a zeroed struct; free a result
 *     before reusing its struct.
 *   - A `ZIO_VALUE_CALLBACK` `out` value is owned by the callback: the
 *     library copies its buffers before returning and never frees them.
 */

#ifndef ZIO_EMBED_H
#define ZIO_EMBED_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ZIO_EMBED_ABI_MAJOR 0u
#define ZIO_EMBED_ABI_MINOR 1u

/* Packed ABI version: major in the high 16 bits, minor in the low 16. */
#define ZIO_EMBED_ABI_VERSION \
  (((uint32_t)ZIO_EMBED_ABI_MAJOR << 16) | (uint32_t)ZIO_EMBED_ABI_MINOR)

/* The runtime's ABI version. Compare against ZIO_EMBED_ABI_VERSION. */
uint32_t zio_embed_abi_version(void);

/*
 * Session capability bits. They are the runtime's CapabilitySet bits
 * (ADR-091), one per `Capability` variant in declaration order. A session
 * starts with no grants; the harness never adds a bit itself. A bit this
 * runtime does not know is refused at open rather than silently dropped.
 *
 * ZIO_CAP_EXIT arms the CLI script launcher's `(host/exit n)`. An embedded
 * session never installs that binding, so the bit arms nothing here: an
 * exit attempt surfaces as a typed error and never terminates the host.
 */
#define ZIO_CAP_FILE_READ (UINT64_C(1) << 0)
#define ZIO_CAP_FILE_WRITE (UINT64_C(1) << 1)
#define ZIO_CAP_NETWORK (UINT64_C(1) << 2)
#define ZIO_CAP_PROCESS_SPAWN (UINT64_C(1) << 3)
#define ZIO_CAP_JS_ENGINE (UINT64_C(1) << 4)
#define ZIO_CAP_CONTINUATION_ESCAPE (UINT64_C(1) << 5)
#define ZIO_CAP_ARGV (UINT64_C(1) << 6)
#define ZIO_CAP_EXIT (UINT64_C(1) << 7)

typedef enum zio_status {
  ZIO_OK = 0,
  /* A pointer, size or value kind the entry point cannot honour. */
  ZIO_ERR_INVALID_ARGUMENT = 1,
  /* The caller's ABI major/minor is not one this runtime serves. */
  ZIO_ERR_ABI_MISMATCH = 2,
  ZIO_ERR_OUT_OF_MEMORY = 3,
  /* The session is thread-affine; this call came from another thread. */
  ZIO_ERR_THREAD = 4,
  /* The session was closed (or never existed). */
  ZIO_ERR_SESSION_CLOSED = 5,
  /* The module is not loaded in this session. */
  ZIO_ERR_NOT_LOADED = 6,
  /* The loaded module does not declare the requested export. */
  ZIO_ERR_EXPORT_NOT_FOUND = 7,
  /* The value kind does not cross the ABI (function, future, channel, …). */
  ZIO_ERR_UNSUPPORTED_VALUE = 8,
  /* The handle belongs to another session, or was released. */
  ZIO_ERR_STALE_HANDLE = 9,
  /* fuel, wall clock, depth or a cancellation stopped the operation. */
  ZIO_ERR_BUDGET = 10,
  ZIO_ERR_CAPABILITY_DENIED = 11,
  ZIO_ERR_LOAD_FAILED = 12,
  ZIO_ERR_CALL_FAILED = 13,
  /* A re-entrant call from a host callback: the session is busy. */
  ZIO_ERR_BUSY = 14,
  /* A Rust panic was caught at the ABI boundary; the process is intact. */
  ZIO_ERR_PANIC = 15,
  ZIO_ERR_INTERNAL = 16,
} zio_status;

typedef enum zio_value_kind {
  ZIO_VALUE_NIL = 0,
  ZIO_VALUE_BOOL = 1,
  ZIO_VALUE_INT64 = 2,
  ZIO_VALUE_DOUBLE = 3,
  /* UTF-8 text; `ptr` may be NULL only when `len` is 0. */
  ZIO_VALUE_UTF8 = 4,
  ZIO_VALUE_BYTES = 5,
  /* Exact integer: sign (-1, 0, 1) plus a big-endian magnitude with no
   * leading zero bytes (`magnitude` is NULL when the value is zero). */
  ZIO_VALUE_BIGINT = 6,
  /* Opaque value bound to the session that minted it and a generation. */
  ZIO_VALUE_HANDLE = 7,
  /* Synchronous host callback. See zio_callback_fn. */
  ZIO_VALUE_CALLBACK = 8,
} zio_value_kind;

typedef struct zio_value zio_value;

/*
 * Synchronous host callback, invoked on the VM thread that entered
 * zio_session_call (or zio_session_eval). `args` is borrowed for the call.
 * The value written to `out` is copied by the library before returning and
 * remains the callback's to free. A re-entrant zio_session_call on the same
 * session from inside the callback returns ZIO_ERR_BUSY with error class
 * "module-session-busy" (the operation's budgets are never reset).
 */
typedef zio_status (*zio_callback_fn)(void *user, const zio_value *args,
                                      size_t argc, zio_value *out);

typedef struct zio_utf8 {
  const char *ptr;
  size_t len;
} zio_utf8;

typedef struct zio_bytes {
  const uint8_t *ptr;
  size_t len;
} zio_bytes;

typedef struct zio_bigint {
  int32_t sign; /* -1, 0 or 1 */
  const uint8_t *magnitude;
  size_t len;
} zio_bigint;

typedef struct zio_handle {
  uint64_t session;
  uint64_t generation;
} zio_handle;

typedef struct zio_callback {
  zio_callback_fn fn;
  void *user;
} zio_callback;

/* Tagged union. `kind` is one of the zio_value_kind values. */
struct zio_value {
  uint32_t kind;
  union {
    bool boolean;
    int64_t int64;
    double double_;
    zio_utf8 utf8;
    zio_bytes bytes;
    zio_bigint bigint;
    zio_handle handle;
    zio_callback callback;
  } as;
};

/*
 * Session configuration. `struct_size` is sizeof(zio_session_options) as
 * the caller's header sees it; the library reads only the fields that fit
 * and treats the rest as zero. `_reserved` must be zero.
 *
 * Budgets: 0 means "the harness default" for every field (unbounded fuel,
 * wall clock and output; the harness depth ceiling). They are re-armed per
 * operation, so one exhausted call does not shrink the next one.
 */
typedef struct zio_session_options {
  uint32_t struct_size;
  uint32_t abi_major;
  uint32_t abi_minor;
  uint32_t _reserved;
  uint64_t capabilities;
  uint64_t fuel;
  uint64_t max_duration_ms;
  uint64_t max_depth;
  uint64_t max_output_bytes;
} zio_session_options;

/*
 * Result structs are size-negotiated like the options: zero-initialise the
 * struct and set `struct_size = sizeof(struct)` before the call. The
 * library writes only fields that fit within `struct_size`; a capacity
 * smaller than the ABI-0.1 prefix (status + value for zio_call_result,
 * status for zio_load_result) is refused with ZIO_ERR_INVALID_ARGUMENT and
 * never writes past the declared size.
 */
typedef struct zio_call_result {
  uint32_t struct_size;
  zio_status status;
  zio_value value;
  /* malloc'd; NULL on success. Free with zio_result_free. */
  char *error_class;
  char *error_message;
  char *error_source;
  uint64_t fuel_spent;
} zio_call_result;

typedef struct zio_load_result {
  uint32_t struct_size;
  zio_status status;
  /* malloc'd dotted module name; NULL on failure. */
  char *module;
  /* malloc'd array of malloc'd export names; NULL when export_count is 0. */
  char **exports;
  size_t export_count;
  char *error_class;
  char *error_message;
  char *error_source;
  uint64_t fuel_spent;
} zio_load_result;

/*
 * An opaque session handle. It is a library-owned token: never NULL for a
 * live session, never dereferenced by the caller. Because it carries no
 * address, zio_session_close is idempotent — closing an already closed
 * session is a no-op, not a use-after-free.
 */
typedef struct zio_session zio_session;

/* Open a session. `options` may be NULL for a zero-grant, default-budget
 * session. On failure *out_session stays NULL. */
zio_status zio_session_open(const zio_session_options *options,
                            zio_session **out_session);

/* Release the session's Zio roots and host resources. Idempotent; must be
 * called on the thread that opened the session (another thread is a no-op
 * and the state is released when the owning thread exits). */
void zio_session_close(zio_session *session);

/* Load one portable `.zioc` artifact and commit the module it declares.
 * A failed load commits nothing: previously loaded modules stay callable. */
zio_status zio_session_load(zio_session *session, const uint8_t *zioc,
                            size_t len, const char *module,
                            zio_load_result *out_result);

/* Call a declared export of a module this session loaded. */
zio_status zio_session_call(zio_session *session, const char *module,
                            const char *export_name, const zio_value *args,
                            size_t argc, zio_call_result *out_result);

/* Evaluate source text in a fresh context under this session's grants and
 * budgets. Loaded modules are not visible to it (ADR-094 §1: source
 * evaluation is an independent interface). */
zio_status zio_session_eval(zio_session *session, const char *source,
                            zio_call_result *out_result);

/* Release the value buffers and error strings of a call result. Repeating
 * it (or calling it on a zeroed struct) is a no-op. */
void zio_result_free(zio_call_result *result);

/* Release every buffer of a load result. Same idempotence as above. */
void zio_load_result_free(zio_load_result *result);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* ZIO_EMBED_H */
