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

Binary values have no JSON counterpart, so they cross through one reserved
envelope: ``{"__zio_bytes__": "<standard base64>"}``. A zio Buffer arrives
as that object inside an argument and is unwrapped to ``bytes`` before the
call; a ``bytes``/``bytearray`` result is wrapped the same way. The key is
reserved in both directions — an argument map that uses it is an envelope
(refused when the payload is not a base64 string), and a result map that
uses it is refused — so a map can never be misread as bytes. The walk is
bounded by ``MAX_ENVELOPE_DEPTH`` and a payload may not exceed the frame cap.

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
repo's own modules, ``PYTHONPATH`` and user startup files out of the
interpreter, ``-u`` keeps stdout unbuffered so replies never sit in a pipe
buffer.

Package mode (``--site-dir DIR``, repeatable) is the launcher's pinned-package
mode: the crate spawns ``python -I -S`` so the interpreter's own
site-packages are gone, and each ``--site-dir`` root is then the only place a
third-party package can come from. Roots are accepted only as existing
absolute directories and are appended in command-line order — the position
site-packages would have occupied, so the standard library still wins over a
package of the same name. In package mode the ``eval`` op is refused by name:
a pinned package is invoked through ``call`` on a fixed module and export,
never by evaluating a string. This is reproducibility for a trusted package,
not a sandbox — the interpreter keeps the host's privileges.

Package mode also pins *where* the entry module comes from. The declared
module and every dotted parent of it must resolve to a file below one of the
named roots, checked against the real import spec before the module is
executed: a declaration naming ``os`` (or any other already-imported
standard-library module) is refused instead of quietly calling ambient code,
and a dotted parent that is not a regular package below a root is refused
too. The standard library stays importable for a package's own imports —
only the *entry* and its parents are pinned to the vendored bytes.
"""

import base64
import binascii
import importlib
import importlib.machinery
import importlib.util
import io
import json
import math
import os
import sys

DEFAULT_MAX_FRAME_BYTES = 1 << 20
MAX_ERROR_CHARS = 8192
_CHUNK = 1 << 16

# The reserved binary envelope (see the module docstring). The key is the
# protocol's, never the program's, and the depth is the same fixed 64 the
# Rust side enforces.
BYTES_KEY = "__zio_bytes__"
MAX_ENVELOPE_DEPTH = 64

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


def unwrap(value, depth=0):
    """Replace binary envelopes in an argument tree with ``bytes``."""
    if depth > MAX_ENVELOPE_DEPTH:
        raise InputError("argument nests deeper than {}".format(MAX_ENVELOPE_DEPTH))
    if isinstance(value, dict):
        if BYTES_KEY in value:
            if len(value) != 1:
                raise InputError("a binary envelope must be the object's only key")
            payload = value[BYTES_KEY]
            if not isinstance(payload, str):
                raise InputError("a binary envelope payload must be a base64 string")
            if len(payload) > MAX_FRAME_BYTES:
                raise InputError("a binary envelope payload exceeds the frame cap")
            try:
                return base64.b64decode(payload, validate=True)
            except (binascii.Error, ValueError) as error:
                raise InputError(
                    "a binary envelope payload is not base64: {}".format(error)
                ) from error
        return {key: unwrap(item, depth + 1) for key, item in value.items()}
    if isinstance(value, list):
        return [unwrap(item, depth + 1) for item in value]
    return value


def wrap(value, depth=0):
    """Make a result crossable: bytes become envelopes, non-finite floats
    and integers outside ``i64`` are refused before serialization."""
    if depth > MAX_ENVELOPE_DEPTH:
        raise WireError(
            "resource-limit", "result nests deeper than {}".format(MAX_ENVELOPE_DEPTH)
        )
    if isinstance(value, (bytes, bytearray)):
        return {BYTES_KEY: base64.b64encode(value).decode("ascii")}
    # ``bool`` is an ``int`` subclass and never a ``float``, so True stays a
    # JSON boolean and is never coerced to 1.
    if isinstance(value, float):
        if not math.isfinite(value):
            raise WireError("nonfinite", "non-finite float has no JSON counterpart")
        return value
    if isinstance(value, int) and not isinstance(value, bool):
        if not -(2**63) <= value < 2**63:
            raise WireError(
                "unserializable", "integer outside the signed 64-bit range"
            )
        return value
    if isinstance(value, dict):
        if BYTES_KEY in value:
            raise WireError(
                "unserializable", "reserved key {} in a result map".format(BYTES_KEY)
            )
        return {key: wrap(item, depth + 1) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [wrap(item, depth + 1) for item in value]
    return value


class Bridge:
    def __init__(self, package_mode=False, roots=None):
        # One namespace across evals: an earlier eval's imports and
        # assignments are visible to later ones, like a REPL session.
        self.namespace = {"__builtins__": __builtins__}
        # Package mode is call-only: the launcher pinned a module, so the
        # eval-string route does not exist on this path at all.
        self.package_mode = package_mode
        # The launcher's import roots: the only place the entry module and
        # its dotted parents may come from.
        self.roots = list(roots or [])

    def _below_root(self, origin):
        """Whether a module origin lies below one of the named roots."""
        if not origin:
            return False
        try:
            path = os.path.realpath(origin)
        except (TypeError, ValueError):
            return False
        for root in self.roots:
            root = os.path.realpath(root)
            if path == root or path.startswith(root + os.sep):
                return True
        return False

    def _spec_below_roots(self, spec, name):
        """Whether a resolved spec lives entirely below the named roots.

        A regular module has one origin; a package has an origin plus its
        search locations; a namespace package has only search locations.
        Every location must be below a root, so a package cannot mix a
        vendored directory with an ambient one.
        """
        locations = []
        if spec.origin:
            locations.append(spec.origin)
        for entry in (spec.submodule_search_locations or []):
            locations.append(entry)
        if not locations:
            raise InputError(
                "module {} has no file below the configured import roots".format(name)
            )
        for location in locations:
            if not self._below_root(location):
                raise InputError(
                    "module {} does not resolve below the configured import roots".format(
                        name
                    )
                )

    def _require_below_roots(self, name):
        """Refuse a module that would not resolve to the vendored bytes.

        The check runs against the real import spec, before the module is
        executed, so an already-imported standard-library module (``os``,
        ``json``, ...) and a dotted parent that is not a regular package
        below a root are both refused by name instead of quietly resolving
        to ambient code.
        """
        parts = name.split(".")
        # Every dotted parent must be a package below a root: a namespace
        # package or a directory outside the roots is refused.
        for index in range(1, len(parts)):
            parent = ".".join(parts[:index])
            try:
                spec = importlib.util.find_spec(parent)
            except (ImportError, AttributeError, TypeError, ValueError) as error:
                raise InputError(
                    "module {} is not importable below the configured import roots: "
                    "{}".format(parent, error)
                ) from error
            if spec is None:
                raise InputError(
                    "module {} is not importable below the configured import roots".format(
                        parent
                    )
                )
            self._spec_below_roots(spec, parent)
        try:
            spec = importlib.util.find_spec(name)
        except (ImportError, AttributeError, TypeError, ValueError) as error:
            raise InputError(
                "module {} is not importable below the configured import roots: {}".format(
                    name, error
                )
            ) from error
        if spec is None:
            raise InputError(
                "module {} is not importable below the configured import roots".format(name)
            )
        self._spec_below_roots(spec, name)
        return spec

    def _import_pinned(self, name):
        """Import the entry module, refusing an ambient resolution."""
        self._require_below_roots(name)
        module = importlib.import_module(name)
        # The module object may come from the cache (``sys.modules``) even
        # when its spec looked right, so the imported object is checked too.
        origin = getattr(module, "__file__", None)
        if origin is not None and not self._below_root(origin):
            raise InputError(
                "module {} does not resolve below the configured import roots".format(name)
            )
        for entry in getattr(module, "__path__", []) or []:
            if not self._below_root(entry):
                raise InputError(
                    "module {} does not resolve below the configured import roots".format(name)
                )
        return module

    def eval(self, operation):
        if self.package_mode:
            raise InputError(
                "eval is not available when the launcher configured import roots"
            )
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
        # A Buffer arrives as the reserved envelope; the callee sees bytes.
        args = [unwrap(arg) for arg in args]
        try:
            if self.package_mode:
                # The entry module must resolve below the launcher's roots:
                # an ambient standard-library module (or a dotted parent
                # outside the roots) is refused, never executed.
                module = self._import_pinned(module_name)
            else:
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


class WireError(Exception):
    """A result that cannot cross the boundary, with its protocol class."""

    def __init__(self, error_class, message):
        super().__init__(message)
        self.error_class = error_class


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


def serve(reader, package_mode=False, roots=None):
    bridge = Bridge(package_mode, roots)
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
            emit(reply(request_id, wrap(result)))
        except WireError as error:
            emit(failure(request_id, error.error_class, error))
        except RecursionError as error:
            emit(failure(request_id, "resource-limit", error))
        except TypeError as error:
            emit(failure(request_id, "unserializable", error))
        except ValueError as error:
            # json with allow_nan=False refuses NaN/Infinity with ValueError.
            emit(failure(request_id, "nonfinite", error))


MAX_FRAME_BYTES = DEFAULT_MAX_FRAME_BYTES


def main(argv):
    global MAX_FRAME_BYTES
    args = list(argv)
    site_dirs = []
    while "--site-dir" in args:
        index = args.index("--site-dir")
        try:
            site_dirs.append(args[index + 1])
        except IndexError:
            sys.stderr.write("bridge.py: --site-dir needs a directory\n")
            return 2
        del args[index : index + 2]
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
    # Package mode: these roots are the whole third-party import surface.
    # `-I -S` already removed every other source (PYTHONPATH, the user
    # site, the interpreter's site-packages, the script directory), so
    # sys.path gains exactly these entries and nothing else.
    roots = []
    for raw in site_dirs:
        path = os.path.realpath(raw)
        if not os.path.isabs(raw) or not os.path.isdir(path):
            sys.stderr.write(
                "bridge.py: --site-dir is not an absolute directory: {}\n".format(raw)
            )
            return 2
        roots.append(path)
    sys.path.extend(roots)
    # Raw FileIO on fd 0: every read is one os.read that returns whatever
    # the pipe holds. A buffered read would block until the full chunk
    # arrived, deadlocking the session on every short request.
    reader = Reader(io.open(0, "rb", buffering=0), MAX_FRAME_BYTES)
    return serve(reader, package_mode=bool(roots), roots=roots)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
