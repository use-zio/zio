//! M1.8 exit gate: the acceptance projects, run from RELEASE archives
//! unpacked outside the checkout.
//!
//! The trees the projects consume are staged by `tools/package.sh
//! <component> --profile release`, packed with `tar -czf` and unpacked
//! again with `tar -xzf`: the projects must run from the bytes an
//! archive carries, and the assembly must be the release one (R7 — a
//! debug tree is not a release artifact).
//!
//! Everything the projects consume comes from the unpacked trees: the
//! acceptance scripts ride the core archive's `share/zio/examples`
//! tree, and the C host program and module source come from the SDK
//! archive's own examples. The projects run with a cleared environment
//! (no `ZIO_PATH`, no `ZIO_HOME`, no ambient registry) and from an
//! unrelated working directory, so nothing can be found in the
//! checkout by accident.
//!
//! - `cli-tool`: multi-module app, streaming file count, an authorized
//!   subprocess through the jail, and an atomic write whose refused
//!   commit keeps the old target and leaves no temporary.
//! - `service`: HTTP echo, a slow streamed client that does not block a
//!   second request, https against a fixture CA, and a cancelled parked
//!   read that closes exactly once.
//! - `interop`: a real C library (zlib) behind a supervised child, and
//!   the same portable `.zioc` loaded through the versioned C host ABI.
//!
//! Each project's `run.sh` asserts its own markers; this test only proves
//! the three run green from the unpacked release trees in one pass.

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below the workspace root")
        .to_path_buf()
}

/// The scratch root for one run: outside the checkout, named after the
/// process, and removed when the test ends — a failed assertion must
/// not leave a staged tree behind.
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch_root() -> Scratch {
    let dir = std::env::temp_dir().join(format!("zio-accept-release-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("acceptance scratch dir");
    Scratch(dir)
}
/// One field of a staged tree's manifest.
///
/// The manifest is flat JSON with one field per line, and the gate pairs
/// four of those fields between two trees; reading them from their own
/// lines keeps the test free of a JSON dependency it would otherwise
/// carry for four strings.
fn manifest_field(manifest: &str, field: &str) -> String {
    let needle = format!("\"{field}\":");
    manifest
        .lines()
        .find_map(|line| {
            let start = line.find(&needle)? + needle.len();
            let rest = line[start..].trim_start().strip_prefix('"')?;
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .unwrap_or_else(|| panic!("the manifest has no {field}:\n{manifest}"))
}

/// Refuse an archive member that escapes the destination.
///
/// The gate unpacks an archive, so a member named `../x` or `/etc/x`
/// must not write outside the scratch directory.
fn assert_archive_members_are_contained(archive: &Path) {
    let output = Command::new("tar")
        .arg("-tzf")
        .arg(archive)
        .output()
        .expect("run tar -tzf");
    assert!(
        output.status.success(),
        "tar -tzf {} failed",
        archive.display()
    );
    let listing = String::from_utf8_lossy(&output.stdout);
    for member in listing.lines() {
        let member = member.trim_end_matches('/');
        assert!(
            !member.starts_with('/') && !member.split('/').any(|part| part == ".."),
            "the archive member {member} escapes the unpack directory"
        );
    }
}

/// Stage one component as a release tree, pack it, and unpack it again.
///
/// The returned directory IS the tree the projects consume: the
/// archive's bytes, unpacked outside the checkout's staging area.
fn release_tree(root: &Path, component: &str, base: &Path) -> PathBuf {
    let staged = base.join(format!("{component}-staged"));
    let archive = base.join(format!("{component}.tar.gz"));
    let unpack = base.join(format!("{component}-unpacked"));
    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&unpack);
    std::fs::create_dir_all(&unpack).expect("unpack dir");

    let status = Command::new("bash")
        .current_dir(root)
        .arg(root.join("tools/package.sh"))
        .arg(component)
        .args(["-o"])
        .arg(&staged)
        .args(["--profile", "release"])
        .status()
        .expect("run tools/package.sh");
    assert!(
        status.success(),
        "tools/package.sh {component} --profile release failed"
    );

    let status = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&staged)
        .arg(".")
        .status()
        .expect("run tar -czf");
    assert!(status.success(), "tar -czf {} failed", archive.display());

    assert_archive_members_are_contained(&archive);

    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&unpack)
        .arg("--no-same-owner")
        .status()
        .expect("run tar -xzf");
    assert!(status.success(), "tar -xzf {} failed", archive.display());
    unpack
}

/// The staged tree records the profile it was assembled with: the
/// evidence this gate produces is a release artifact, so the claim is
/// read from the manifest instead of assumed from the flag.
fn assert_release_manifest(tree: &Path) -> String {
    let path = tree.join("manifest.json");
    let manifest = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    assert_eq!(
        manifest_field(&manifest, "profile"),
        "release",
        "the acceptance tree is not a release assembly:\n{manifest}"
    );
    manifest
}

/// The language tree and the SDK tree must be the same release.
///
/// Version, commit, target and profile are paired: two trees that
/// disagree on any of them are two different builds, and a gate that
/// accepted them would prove nothing about one release.
fn assert_same_release(core: &str, c_embed: &str) {
    for field in ["version", "commit", "target", "profile"] {
        assert_eq!(
            manifest_field(core, field),
            manifest_field(c_embed, field),
            "the core tree and the SDK tree disagree on {field}"
        );
    }
}

#[test]
fn the_acceptance_projects_run_from_release_archives() {
    let root = workspace_root();
    let base = scratch_root();
    let core = release_tree(&root, "core", &base);
    let c_embed = release_tree(&root, "c-embed", &base);
    let core_manifest = assert_release_manifest(&core);
    let c_embed_manifest = assert_release_manifest(&c_embed);
    assert_same_release(&core_manifest, &c_embed_manifest);

    // The acceptance scripts travel with the core archive: the projects
    // consume the archive's own copy, not the checkout's.
    let scripts = core.join("share/zio/examples/acceptance");
    assert!(
        scripts.join("cli-tool/run.sh").is_file(),
        "the core archive carries no acceptance scripts at {}",
        scripts.display()
    );
    // The TLS material is test-only input the checkout owns; it is
    // staged beside the service script so the unpacked tree is
    // self-sufficient.
    let fixtures = root.join("contribs/native/host/tests/fixtures/tls");
    let staged_fixtures = scripts.join("service/tls");
    std::fs::create_dir_all(&staged_fixtures).expect("stage TLS fixtures");
    for name in ["ca-cert.pem", "leaf-cert.pem", "leaf-key.pem"] {
        std::fs::copy(fixtures.join(name), staged_fixtures.join(name))
            .unwrap_or_else(|error| panic!("stage {name}: {error}"));
    }

    // A caller may ask for the cli-tool's native artifact: it names a
    // FILE that does not exist yet. The project builds its executable
    // into the delivery directory, and the runner copies it to the
    // FILE the caller named. The delivery directory lives inside the
    // scratch, so a run nobody claims leaves nothing behind.
    let artifact = std::env::var_os("ZIO_ACCEPT_ARTIFACT").map(PathBuf::from);
    let delivery = base.join("delivery");

    let projects = [
        ("cli-tool", "cli-tool/run.sh", vec![delivery.clone()]),
        ("service", "service/run.sh", Vec::new()),
        ("interop", "interop/run.sh", vec![c_embed.clone()]),
    ];
    for (name, script, extra) in projects {
        let mut command = Command::new("bash");
        command.arg(scripts.join(script)).arg(&core);
        for argument in &extra {
            command.arg(argument);
        }
        // A cleared environment and an unrelated working directory: the
        // projects must find what they need in the unpacked tree or
        // create it themselves — never in the checkout, never in an
        // ambient cache.
        command.env_clear();
        command.env("PATH", "/usr/bin:/bin");
        command.env("HOME", &base.0);
        command.current_dir(&base.0);
        let output = command.output().expect("run acceptance project");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{name} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains("PASS"),
            "{name} did not report PASS\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    if let Some(artifact) = &artifact {
        let count = delivery.join("count");
        assert!(
            count.is_file(),
            "cli-tool did not build its executable at {}",
            count.display()
        );
        std::fs::copy(&count, artifact).unwrap_or_else(|error| {
            panic!(
                "copy {} to {}: {error}",
                count.display(),
                artifact.display()
            )
        });
        assert!(
            artifact.is_file(),
            "cli-tool did not deliver its artifact to {}",
            artifact.display()
        );
    }
}
