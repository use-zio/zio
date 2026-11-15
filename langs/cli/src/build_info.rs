//! Build provenance: which version this binary is, where its bytes came
//! from, and when they were produced. The release pipeline exports the
//! ZIO_BUILD_* variables while compiling; a local build without them
//! reports `dev` for those fields — a placeholder that claims nothing,
//! so `zio version` never states provenance it does not have.

use std::fmt;

pub struct BuildInfo {
    pub version: String,
    pub commit: String,
    pub git_ref: String,
    pub build_time: String,
    pub target: String,
    pub profile: String,
}

impl BuildInfo {
    pub fn current() -> Self {
        BuildInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            commit: option_env!("ZIO_BUILD_COMMIT").unwrap_or("dev").to_string(),
            git_ref: option_env!("ZIO_BUILD_REF").unwrap_or("dev").to_string(),
            build_time: option_env!("ZIO_BUILD_TIME").unwrap_or("dev").to_string(),
            // A release stamps the exact triple; a local build falls back
            // to what the compiler knows about the host.
            target: option_env!("ZIO_BUILD_TARGET")
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
                }),
            profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
            .to_string(),
        }
    }

    /// The commit shortened for a one-line display. Commit hashes are hex,
    /// so the byte-slice window is char-safe, but `get` keeps it honest.
    pub fn commit_short(&self) -> &str {
        self.commit.get(..8).unwrap_or(&self.commit)
    }
}

impl fmt::Display for BuildInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

impl BuildInfo {
    /// One JSON object for tooling. The values come from the release
    /// pipeline (a tag, a commit hash, an ISO timestamp) but they are
    /// still quoted strings, so quote and escape them like any other.
    pub fn to_json(&self) -> String {
        let field = |key: &str, value: &str| {
            format!("\"{key}\": \"{}\"", escape_json(value))
        };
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
}

fn escape_json(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}
