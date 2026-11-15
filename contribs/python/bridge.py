#!/usr/bin/env python3
"""Zio Python sidecar bridge: NDJSON requests on stdin, NDJSON replies on stdout.

Framing contract (same shape the trusted tensor backend speaks):

  request   {"id": <int>, "operation": {...}}
  reply     {"id": <int>, "ok": true,  "result": <json>}
  reply     {"id": <int>, "ok": false, "error": {"class": <str>, "message": <str>}}

Every frame is one line of UTF-8 JSON, at most ``--max-frame-bytes`` bytes
(default 1 MiB). Values cross the boundary strictly as JSON-serializable
data: no pickle, no exec of deserialized payloads, no object references —
a result that cannot round-trip through ``json`` is refused by name, never
stringified into a lossy surrogate.

Operations:

  eval      {"op": "eval", "expression": <str>}
            Evaluate a Python expression. Namespace persists across evals
            in one session (a REPL, not a sandbox: the launcher granted
            this interpreter, so it holds the interpreter's full power).
  call      {"op": "call", "module": <str>, "function": <str>, "args": [...]}
            Import ``module`` and invoke ``function(*args)``.
  shutdown  {"op": "shutdown"}
            Reply ``{"ok": true, "result": null}`` and exit 0.

Error classes (a closed vocabulary the Rust side validates):

  invalid-input    the request itself is malformed (unknown op, missing
                   module/function, syntax error, args not a list)
  python-error     an exception escaped the expression or the call; the
                   message carries ``TypeName: detail``
  unserializable   the result (or an argument) has no JSON counterpart
  nonfinite        a NaN/Infinity crossed the boundary
  resource-limit   a frame exceeded the byte cap
  protocol-error   stdin spoke something that is not the framing contract

Spawned as ``python -I -u bridge.py`` by the zio-py crate: ``-I`` keeps the
repo's own modules and user startup files out of the interpreter, ``-u``
keeps stdout unbuffered so replies never sit in a pipe buffer.
"""

import importlib
import io
import json
import sys

DEFAULT_MAX_FRAME_BYTES = 1 << 20
MAX_ERROR_CHARS = 8192
_CHUNK = 1 << 16

# The error classes the Rust side accepts. Anything else in an error reply
# would be a protocol violation, so the bridge only ever names these.
CLASSES = (
    "invalid-input",
    "python-error",
    "unserializable",
    "nonfinite",
    "resource-limit",
    "protocol-error",
)


def emit(frame):
    """Write one NDJSON frame; refuse to emit a frame beyond the byte cap."""
    line = json.dumps(frame, allow_nan=False)
    if len(line.encode("utf-8")) > MAX_FRAME_BYTES:
        raise FrameTooLarge()
    sys.stdout.write(line)
    sys.stdout.write("\n")
    sys.stdout.flush()


class FrameTooLarge(Exception):
    pass


class Reader:
    """Bounded line reader over a raw byte stream.

    ``readline()`` would accumulate an unbounded line before the cap
    could be checked, and a buffered ``read(n)`` would block until the
    full chunk arrived — so this reads through a raw ``FileIO`` (one
    ``os.read`` per call, returning whatever the pipe holds) and
    assembles lines from fixed-size chunks, refusing once the pending
    bytes pass the cap. Memory stays O(cap) and a short request never
    waits for bytes that are never coming.
    """

    def __init__(self, stream, cap):
        self._stream = stream
        self._cap = cap
        self._pending = b""

    def read_line(self):
        """Return the next line without its newline, ``None`` at EOF."""
        while True:
            index = self._pending.find(b"\n")
            if index >= 0:
                line = self._pending[:index]
                self._pending = self._pending[index + 1 :]
                return line
            if len(self._pending) > self._cap:
                # Drop the over-long line; the next iteration reframes on
                # whatever follows the newline still inside _pending.
                index = self._pending.find(b"\n", self._cap)
                if index < 0:
                    self._pending = b""
                    return b""
                self._pending = self._pending[index + 1 :]
                return b""
            chunk = self._stream.read(_CHUNK)
            if not chunk:
                residue, self._pending = self._pending, b""
                return residue or None
            self._pending += chunk


class Bridge:
    def __init__(self):
        # One namespace across evals: an earlier eval's imports and
        # assignments are visible to later ones, like a REPL session.
        self.namespace = {"__builtins__": __builtins__}

    def eval(self, operation):
        expression = operation.get("expression")
        if not isinstance(expression, str):
            raise InputError("eval requires a string expression")
        try:
            return eval(expression, self.namespace)  # noqa: S307 - the granted capability
        except SyntaxError as error:
            raise InputError("invalid Python expression: {}".format(error)) from error
        except (RecursionError, MemoryError):
            raise  # classified as resource-limit at the serve loop
        except Exception as error:
            raise PythonError(error) from error

    def call(self, operation):
        module_name = operation.get("module")
        function_name = operation.get("function")
        args = operation.get("args")
        if not isinstance(module_name, str) or not module_name:
            raise InputError("call requires a module name")
        if not isinstance(function_name, str) or not function_name:
            raise InputError("call requires a function name")
        if not isinstance(args, list):
            raise InputError("call args must be a JSON array")
        try:
            module = importlib.import_module(module_name)
        except ImportError as error:
            raise InputError("module not importable: {}".format(error)) from error
        try:
            function = getattr(module, function_name)
        except AttributeError as error:
            raise InputError(
                "module {} has no attribute {}".format(module_name, function_name)
            ) from error
        try:
            return function(*args)
        except (RecursionError, MemoryError):
            raise  # classified as resource-limit at the serve loop
        except Exception as error:
            raise PythonError(error) from error

    def dispatch(self, operation):
        op = operation.get("op")
        if op == "eval":
            return self.eval(operation)
        if op == "call":
            return self.call(operation)
        if op == "shutdown":
            return SHUTDOWN
        raise InputError("unknown op: {!r}".format(op))


SHUTDOWN = object()


class InputError(Exception):
    pass


class PythonError(Exception):
    def __init__(self, cause):
        super().__init__(
            "{}: {}".format(type(cause).__name__, cause)[:MAX_ERROR_CHARS]
        )
        self.cause = cause


def reply(request_id, payload):
    return {"id": request_id, "ok": True, "result": payload}


def failure(request_id, error_class, message):
    return {
        "id": request_id,
        "ok": False,
        "error": {"class": error_class, "message": str(message)[:MAX_ERROR_CHARS]},
    }


def serve(reader):
    bridge = Bridge()
    while True:
        line = reader.read_line()
        if line is None:
            return 0  # EOF: the host closed stdin; exit without a reply.
        if len(line) > MAX_FRAME_BYTES:
            emit(failure(0, "resource-limit", "request frame exceeds byte limit"))
            continue
        try:
            request = json.loads(line.decode("utf-8"))
        except (ValueError, UnicodeDecodeError) as error:
            # The line was well-delimited, so the stream can resync on the
            # next line; the host will surface the mismatched reply.
            emit(
                failure(
                    0,
                    "protocol-error",
                    "malformed JSON request: {}".format(error),
                )
            )
            continue
        request_id = request.get("id") if isinstance(request, dict) else None
        if not isinstance(request_id, int) or isinstance(request_id, bool):
            emit(failure(0, "protocol-error", "request id must be an integer"))
            continue
        operation = request.get("operation")
        if not isinstance(operation, dict):
            emit(
                failure(
                    request_id,
                    "invalid-input",
                    "request operation must be an object",
                )
            )
            continue
        try:
            result = bridge.dispatch(operation)
        except FrameTooLarge:
            emit(
                failure(
                    request_id,
                    "resource-limit",
                    "reply frame exceeds byte limit",
                )
            )
            continue
        except (InputError, PythonError) as error:
            error_class = (
                "invalid-input" if isinstance(error, InputError) else "python-error"
            )
            emit(failure(request_id, error_class, error))
            continue
        except RecursionError as error:
            emit(failure(request_id, "resource-limit", error))
            continue
        except MemoryError as error:
            emit(failure(request_id, "resource-limit", error))
            continue
        except BaseException as error:  # noqa: BLE001 - last-ditch envelope
            emit(failure(request_id, "protocol-error", "bridge fault: {}".format(error)))
            continue
        if result is SHUTDOWN:
            emit(reply(request_id, None))
            return 0
        try:
            emit(reply(request_id, result))
        except TypeError as error:
            emit(failure(request_id, "unserializable", error))
        except ValueError as error:
            # json with allow_nan=False refuses NaN/Infinity with ValueError.
            emit(failure(request_id, "nonfinite", error))


MAX_FRAME_BYTES = DEFAULT_MAX_FRAME_BYTES


def main(argv):
    global MAX_FRAME_BYTES
    args = list(argv)
    if "--max-frame-bytes" in args:
        index = args.index("--max-frame-bytes")
        try:
            MAX_FRAME_BYTES = int(args[index + 1])
        except (IndexError, ValueError):
            sys.stderr.write("bridge.py: --max-frame-bytes needs an integer\n")
            return 2
        del args[index : index + 2]
    if args:
        sys.stderr.write("bridge.py: unknown arguments: {}\n".format(args))
        return 2
    if MAX_FRAME_BYTES < 256:
        sys.stderr.write("bridge.py: --max-frame-bytes must be at least 256\n")
        return 2
    # Raw FileIO on fd 0: every read is one os.read that returns whatever
    # the pipe holds. A buffered read would block until the full chunk
    # arrived, deadlocking the session on every short request.
    reader = Reader(io.open(0, "rb", buffering=0), MAX_FRAME_BYTES)
    return serve(reader)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
