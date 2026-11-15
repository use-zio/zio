//! Python sidecar bridge for Zio (skeleton; implementation lands with the
//! `py/` natives slice). The sidecar follows the trusted-tensor pattern:
//! the launcher owns the interpreter path, the bridge speaks NDJSON over
//! stdio, and values cross the boundary as JSON-serializable data.

