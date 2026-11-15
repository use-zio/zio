// The release pipeline stamps provenance into the binary through these
// environment variables; the CLI reads them with `option_env!` in
// build_info.rs. Declaring them here is what makes a changed stamp
// retrigger the build — without it, an edited stamp could silently keep
// the stale value from a previous compilation.
fn main() {
    for key in [
        "ZIO_BUILD_COMMIT",
        "ZIO_BUILD_REF",
        "ZIO_BUILD_TIME",
        "ZIO_BUILD_TARGET",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
}
