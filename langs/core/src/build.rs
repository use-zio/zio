//! Build provenance: the identity an artifact carries about the build that
//! produced it.
//!
//! One stamp shape serves every artifact this workspace ships — the CLI
//! binary, the bundle payloads (native / browser / WASI), the WASM engine
//! and the site. Each artifact answers the same three questions: which
//! version, which source ref, and when it was built.
//!
//! Two rules hold across every producer:
//!
//! * **Never fabricate.** A field the build cannot know stays the `dev`
//!   placeholder. An artifact that claims a commit it cannot prove is
//!   worse than one that admits it has no stamp.
//! * **One shape, two fill strategies.** The compile-time stamp
//!   ([`BuildInfo::compiled`]) is what a pipeline injects through
//!   `ZIO_BUILD_*`; the build-time stamp ([`BuildInfo::resolve`]) fills
//!   the gaps from the working tree at the moment the artifact is
//!   assembled. Both produce the same struct, so a consumer never has to
//!   know which one it is looking at.

use serde::{Deserialize, Serialize};

/// The placeholder for a field no build could determine. It is a value,
/// not an absence: consumers can print it without special-casing, and it
/// can never be mistaken for a real commit hash or timestamp.
pub const UNKNOWN: &str = "dev";

/// Provenance carried by a built artifact.
///
/// Field names match the CLI's `zio version --json` output so one
/// consumer can read every artifact with the same keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    /// Workspace version of the producing crate.
    pub version: String,
    /// Full commit hash, or [`UNKNOWN`].
    pub commit: String,
    /// Branch or tag the build came from, or [`UNKNOWN`].
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// ISO-8601 UTC build timestamp, or [`UNKNOWN`].
    pub build_time: String,
    /// Target triple the artifact was built for.
    pub target: String,
    /// Cargo profile (`debug` / `release`).
    pub profile: String,
}

impl BuildInfo {
    /// The compile-time stamp: exactly what the pipeline injected, with
    /// no inference. A build without pipeline stamps reports [`UNKNOWN`]
    /// for every field it cannot see.
    pub fn compiled() -> Self {
        BuildInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            commit: stamped!("ZIO_BUILD_COMMIT"),
            git_ref: stamped!("ZIO_BUILD_REF"),
            build_time: stamped!("ZIO_BUILD_TIME"),
            target: match option_env!("ZIO_BUILD_TARGET") {
                Some(value) if !value.trim().is_empty() => value.trim().to_string(),
                _ => format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            },
            profile: if cfg!(debug_assertions) {
                "debug".to_string()
            } else {
                "release".to_string()
            },
        }
    }

    /// Whether this stamp carries a real commit hash.
    pub fn has_commit(&self) -> bool {
        is_commit_hash(&self.commit)
    }

    /// Whether this stamp carries a real build timestamp.
    pub fn has_build_time(&self) -> bool {
        self.build_time != UNKNOWN
    }

    /// Whether this stamp carries a real source ref.
    pub fn has_ref(&self) -> bool {
        self.git_ref != UNKNOWN
    }

    /// The JSON form every consumer parses.
    ///
    /// The shape is the CLI's `zio version --json` document: the same
    /// keys, the same `name` field, the same layout — one reader parses
    /// every artifact's provenance the same way.
    pub fn to_json(&self) -> String {
        let field = |key: &str, value: &str| format!("\"{key}\": \"{}\"", escape_json(value));
        let body = [
            field("name", "zio"),
            field("version", &self.version),
            field("commit", &self.commit),
            field("ref", &self.git_ref),
            field("build_time", &self.build_time),
            field("target", &self.target),
            field("profile", &self.profile),
        ]
        .join(",\n  ");
        format!("{{\n  {body}\n}}")
    }

    /// The commit shortened for a one-line display. Commit hashes are
    /// hex, so the byte-slice window is char-safe, but `get` keeps it
    /// honest.
    pub fn commit_short(&self) -> &str {
        self.commit.get(..8).unwrap_or(&self.commit)
    }
}

impl std::fmt::Display for BuildInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "zio {} (ref {}, commit {}, built {}, target {}, profile {})",
            self.version,
            self.git_ref,
            self.commit_short(),
            self.build_time,
            self.target,
            self.profile
        )
    }
}

/// Escape a value for the hand-written JSON writer above.
fn escape_json(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out
}

/// A compile-time stamp value, or [`UNKNOWN`] when the pipeline did not
/// inject one. An injected value that is empty counts as absent.
///
/// The macro form is required: `option_env!` only accepts a literal, so
/// the variable names cannot be passed as data.
macro_rules! stamped {
    ($name:literal) => {
        match option_env!($name) {
            Some(value) if !value.trim().is_empty() => value.trim().to_string(),
            _ => UNKNOWN.to_string(),
        }
    };
}
use stamped;

/// Whether a string is a full commit hash (git SHA-1 or SHA-256).
pub fn is_commit_hash(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64)
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Format a Unix timestamp as ISO-8601 UTC (`2026-11-17T07:30:00Z`).
///
/// Hand-rolled rather than pulled from a date library: the language core
/// keeps its dependency set small, and this has to stay WASM-safe (no
/// clock, no timezone database). The conversion is proleptic Gregorian,
/// which is what a build timestamp means in practice.
///
/// Returns `None` for a timestamp outside the representable range rather
/// than wrapping into a wrong date.
pub fn epoch_to_iso8601(epoch_seconds: i64) -> Option<String> {
    let days = epoch_seconds.div_euclid(86_400);
    let seconds_of_day = epoch_seconds.rem_euclid(86_400);
    if !(0..86_400).contains(&seconds_of_day) {
        return None;
    }
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

/// Days since the Unix epoch to a civil (year, month, day).
///
/// Howard Hinnant's `civil_from_days`: the era-based conversion that needs
/// no lookup tables and works for the whole proleptic Gregorian range.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = (z - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_zero_is_the_unix_epoch() {
        assert_eq!(epoch_to_iso8601(0).as_deref(), Some("1970-01-01T00:00:00Z"));
    }

    #[test]
    fn known_timestamps_round_trip() {
        // Verified against `date -u -r` and Python's datetime: the epoch
        // for 2026-11-17T07:30:00Z is 1_794_900_600.
        assert_eq!(
            epoch_to_iso8601(1_794_900_600).as_deref(),
            Some("2026-11-17T07:30:00Z")
        );
        assert_eq!(
            epoch_to_iso8601(1_764_399_000).as_deref(),
            Some("2025-11-29T06:50:00Z")
        );
    }

    #[test]
    fn leap_day_is_handled() {
        // 2024-02-29T12:00:00Z
        assert_eq!(
            epoch_to_iso8601(1_709_208_000).as_deref(),
            Some("2024-02-29T12:00:00Z")
        );
    }

    #[test]
    fn negative_timestamps_stay_west_of_the_epoch() {
        assert_eq!(
            epoch_to_iso8601(-1).as_deref(),
            Some("1969-12-31T23:59:59Z")
        );
    }

    #[test]
    fn commit_hashes_are_recognised_by_shape() {
        assert!(is_commit_hash(&"a".repeat(40)));
        assert!(is_commit_hash(&"0".repeat(64)));
        assert!(!is_commit_hash(&"a".repeat(39)));
        assert!(!is_commit_hash("dev"));
        assert!(!is_commit_hash(&"z".repeat(40)));
    }
}
