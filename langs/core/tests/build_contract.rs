//! The build provenance contract: one stamp shape, carried by every
//! artifact, never fabricated.
//!
//! These contracts pin the two properties that make the stamp worth
//! having: an artifact states which build produced it, and a field the
//! build cannot know says so instead of inventing a value.

use zio_core::build::{BuildInfo, UNKNOWN, epoch_to_iso8601, is_commit_hash};
use zio_core::bundle::Bundle;

fn sample() -> BuildInfo {
    BuildInfo {
        version: "0.6.0".to_string(),
        commit: "a".repeat(40),
        git_ref: "feat/zioge-live-exploration".to_string(),
        build_time: "2026-11-17T07:30:00Z".to_string(),
        target: "macos-arm64".to_string(),
        profile: "debug".to_string(),
    }
}

#[test]
fn the_stamp_carries_version_ref_and_time() {
    let info = sample();
    assert_eq!(info.version, "0.6.0");
    assert_eq!(info.git_ref, "feat/zioge-live-exploration");
    assert_eq!(info.build_time, "2026-11-17T07:30:00Z");
    assert!(info.has_commit());
    assert!(info.has_ref());
    assert!(info.has_build_time());
}

#[test]
fn an_unstamped_build_says_dev_instead_of_guessing() {
    // The compile-time stamp of a build without pipeline stamps. Every
    // field it cannot know must read as the placeholder — never a
    // fabricated hash or timestamp.
    let info = BuildInfo::compiled();
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.commit, UNKNOWN);
    assert_eq!(info.git_ref, UNKNOWN);
    assert_eq!(info.build_time, UNKNOWN);
    assert!(!info.has_commit());
    assert!(!info.has_ref());
    assert!(!info.has_build_time());
    // The target and the profile are facts about the compiler, not about
    // the pipeline, so they are always present.
    assert!(!info.target.is_empty());
    assert!(info.profile == "debug" || info.profile == "release");
}

#[test]
fn the_json_shape_matches_the_cli_version_document() {
    // One reader parses every artifact's provenance with the same keys.
    let raw = sample().to_json();
    for field in [
        "\"name\": \"zio\"",
        "\"version\": \"0.6.0\"",
        "\"commit\":",
        "\"ref\": \"feat/zioge-live-exploration\"",
        "\"build_time\": \"2026-11-17T07:30:00Z\"",
        "\"target\": \"macos-arm64\"",
        "\"profile\": \"debug\"",
    ] {
        assert!(raw.contains(field), "stamp JSON missing {field}:\n{raw}");
    }
}

#[test]
fn the_json_document_is_parseable() {
    let raw = sample().to_json();
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("stamp JSON parses");
    assert_eq!(parsed["name"], "zio");
    assert_eq!(parsed["version"], "0.6.0");
    assert_eq!(parsed["ref"], "feat/zioge-live-exploration");
    assert_eq!(parsed["build_time"], "2026-11-17T07:30:00Z");
}

#[test]
fn a_bundle_payload_carries_the_stamp() {
    // The artifact states which build produced it: a bundle payload
    // without provenance cannot be traced back to a source ref.
    let bundle = Bundle {
        format: "zio-bundle".to_string(),
        version: 2,
        entry: zio_core::bundle::EntrySpec::Source {
            name: "main.zio".to_string(),
            text: "(+ 1 2)".to_string(),
        },
        modules: Default::default(),
        packages: None,
        build: Some(sample()),
    };
    let decoded = Bundle::decode(&bundle.encode().expect("encode")).expect("decode");
    let build = decoded.build.expect("the stamp survives the round trip");
    assert_eq!(build, sample());
    assert_eq!(build.build_time, "2026-11-17T07:30:00Z");
    assert_eq!(build.git_ref, "feat/zioge-live-exploration");
}

#[test]
fn a_payload_written_before_the_stamp_still_decodes() {
    // An older artifact is not a corrupt one: the field is optional, and
    // a payload without it runs exactly as before.
    let json = r#"{"format":"zio-bundle","version":2,"entry":{"kind":"source","name":"main.zio","text":"(+ 1 2)"},"modules":{}}"#;
    let decoded = Bundle::decode(json).expect("an unstamped payload still decodes");
    assert!(decoded.build.is_none());
    assert_eq!(
        decoded.entry,
        zio_core::bundle::EntrySpec::Source {
            name: "main.zio".to_string(),
            text: "(+ 1 2)".to_string(),
        }
    );
}

#[test]
fn a_pre_switch_payload_version_is_refused() {
    // ADR-096/097/098: version 1 payloads belong to the old reader; the
    // post-switch runtime refuses them with the rebuild instruction
    // instead of misreading old literals under the new shapes.
    let json = r#"{"format":"zio-bundle","version":1,"entry":{"kind":"source","name":"main.zio","text":"(+ 1 2)"},"modules":{}}"#;
    let error = Bundle::decode(json).expect_err("version 1 must be refused");
    let text = error.to_string();
    assert!(
        text.contains("predates") && text.contains("version 2"),
        "the refusal must name the rebuild: {text}"
    );
}

#[test]
fn epochs_convert_to_utc_iso8601() {
    // Cross-checked against `date -u -r` and Python's datetime.
    assert_eq!(epoch_to_iso8601(0).as_deref(), Some("1970-01-01T00:00:00Z"));
    assert_eq!(
        epoch_to_iso8601(1_794_900_600).as_deref(),
        Some("2026-11-17T07:30:00Z")
    );
    assert_eq!(
        epoch_to_iso8601(1_709_208_000).as_deref(),
        Some("2024-02-29T12:00:00Z")
    );
    assert_eq!(
        epoch_to_iso8601(-1).as_deref(),
        Some("1969-12-31T23:59:59Z")
    );
}

#[test]
fn commit_hashes_are_recognised_by_shape_only() {
    assert!(is_commit_hash(&"f".repeat(40)));
    assert!(is_commit_hash(&"0".repeat(64)));
    assert!(!is_commit_hash(&"f".repeat(39)));
    assert!(!is_commit_hash(UNKNOWN));
    assert!(!is_commit_hash("main"));
}
