//! `zio version` reports the build provenance of the binary that ran it.
//! A test binary carries no release stamps, so every pipeline-provided
//! field must be the honest `dev` placeholder — never a fabricated
//! commit or timestamp. The release workflow's verify job asserts the
//! stamped side of the same contract.

use std::process::Command;

fn version_cli(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
        .args(args)
        .output()
        .expect("run zio-cli");
    assert!(output.status.success(), "version command must exit 0");
    String::from_utf8(output.stdout).expect("stdout is UTF-8")
}

#[test]
fn version_line_starts_with_name_and_workspace_version() {
    let line = version_cli(&["--version"]);
    assert!(
        line.starts_with(&format!("zio {} ", env!("CARGO_PKG_VERSION"))),
        "unexpected --version output: {line}"
    );
}

#[test]
fn json_carries_every_provenance_field() {
    let raw = version_cli(&["version", "--json"]);
    for field in [
        "\"name\": \"zio\"",
        &format!("\"version\": \"{}\"", env!("CARGO_PKG_VERSION")),
        // The test build has no pipeline stamps: the placeholders are the
        // contract, not an accident to paper over later.
        "\"commit\": \"dev\"",
        "\"ref\": \"dev\"",
        "\"build_time\": \"dev\"",
        "\"target\":",
        "\"profile\":",
    ] {
        assert!(
            raw.contains(field),
            "version --json missing {field}:\n{raw}"
        );
    }
}

#[test]
fn human_output_mentions_ref_and_commit() {
    let line = version_cli(&["version"]);
    assert!(line.contains("ref dev"), "human line missing ref: {line}");
    assert!(
        line.contains("commit dev"),
        "human line missing commit: {line}"
    );
}
