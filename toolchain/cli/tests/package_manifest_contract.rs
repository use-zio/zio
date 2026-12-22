//! The real CLI validates package.zio outside the source checkout.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Project(PathBuf);

impl Project {
    fn new(case: &str) -> Self {
        let path = std::env::temp_dir().join(format!("zio-manifest-{}-{case}", std::process::id()));
        fs::create_dir(&path).expect("create fixture directory");
        Self(path)
    }

    fn check(&self, source: &str, path: Option<&str>) -> Output {
        // "." asks the CLI to read the package directory, not a file
        // named "."; the manifest still lands at package.zio.
        let file = match path {
            None | Some(".") => "package.zio",
            Some(path) => path,
        };
        fs::write(self.0.join(file), source).expect("write manifest");
        Command::new(env!("CARGO_BIN_EXE_zio"))
            .args(["pkg", "check"])
            .args(path)
            .env_remove("ZIO_PATH")
            .current_dir(&self.0)
            .output()
            .expect("run package manifest check")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn accepts_package_declarations_outside_checkout() {
    let project = Project::new("valid");
    let output = project.check(
        r#"(package zio/rill
  (version "0.8.0")
  (runtime ">=0.8 <0.9")
  (module rill.cli (source "src/cli.zio") (export main))
  (dependency numa "^0.8")
  (dependency #js@scope/name "^1")
  (dependency #py/numpy "^1.26")
  (package/js @scope/other "^2")
  (script test "scripts/test.zio")
  (target script (entry rill.cli/main) (io host) (capability filesystem)))"#,
        Some("manifest.zio"),
    );
    assert!(
        output.status.success(),
        "manifest rejected: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("zio/rill"));
}

#[test]
fn checks_target_profiles_and_capabilities_without_building() {
    let project = Project::new("targets");
    let output = project.check(
        "(package zio/rill\n  (target script (io host) (capability process))\n  (target web (io browser) (feature dom) (feature fetch))\n  (target firmware (io firmware) (capability filesystem) (feature no-threads)))",
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    for (declaration, diagnostic) in [
        (
            "(target web (io browser) (capability process))",
            "no child processes",
        ),
        (
            "(target firmware (io firmware) (capability network))",
            "network` does not hold",
        ),
        ("(target web (io host))", "does not match io profile"),
        (
            "(target web (io browser) (capability fetch))",
            "(feature fetch)",
        ),
        ("(target unknown (io host))", "unknown target `unknown`"),
        (
            "(target web (io browser) (io host))",
            "duplicate io declaration",
        ),
        ("(target web)", "requires an io declaration"),
    ] {
        let output = project.check(&format!("(package zio/rill\n  {declaration})"), None);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "accepted {declaration}");
        assert!(
            error.contains("package.zio:2:") && error.contains(diagnostic),
            "{error}"
        );
    }
}

#[test]
fn check_and_pack_reject_the_second_singleton_at_its_source_location() {
    let project = Project::new("duplicates");
    for (first, second, diagnostic) in [
        (
            "(edition 1)",
            "(edition 2)",
            "duplicate edition declaration",
        ),
        (
            "(version \"1.0.0\")",
            "(version \"1.0.1\")",
            "duplicate version declaration",
        ),
        (
            "(target web (io browser))",
            "(target web (io browser))",
            "duplicate target `web`",
        ),
    ] {
        let source = format!("(package zio/rill\n  {first}\n  {second})");
        let check = project.check(&source, None);
        let pack = Command::new(env!("CARGO_BIN_EXE_zio"))
            .args(["pkg", "pack", ".", "-o", "out.tar.gz"])
            .current_dir(&project.0)
            .output()
            .unwrap();
        for output in [check, pack] {
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "accepted {source}");
            assert!(
                error.contains("package.zio:3:4") && error.contains(diagnostic),
                "{error}"
            );
        }
        assert!(!project.0.join("out.tar.gz").exists());
    }
}

#[test]
fn rejects_unknown_and_executable_forms_with_source_locations() {
    let project = Project::new("invalid");
    let output = project.check("(package zio/rill\n  (mystery []))", None);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        error.contains("package.zio:2:4") && error.contains("mystery"),
        "{error}"
    );

    let output = project.check(
        "(package zio/rill\n  (dependency (spit \"side-effect\" \"ran\") \"^1\"))",
        None,
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("package.zio:2:"), "{error}");
    assert!(!project.0.join("side-effect").exists());
}

#[test]
fn check_accepts_the_package_directory() {
    let project = Project::new("directory");
    let output = project.check(
        "(package zio/rill\n  (version \"0.8.0\")\n  (module rill.cli (source \"cli.zio\")))",
        Some("."),
    );
    assert!(
        output.status.success(),
        "directory form rejected: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("package ok: zio/rill"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
