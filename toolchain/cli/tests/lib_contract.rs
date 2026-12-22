use std::path::PathBuf;
use std::process::Command;

/// Contract tests for the built-in extension libraries in libs. Each
/// contract file loads its library, exercises every public function, and
/// prints PASS/FAIL markers. This is the guardrail that would have caught
/// the libraries shipping with broken functions (undefined symbols,
/// parallel `let` misuse) — see the 2026-09 architecture review. The loom
/// packages have their own repository (use-zio/loom) and their contracts
/// moved with them; learn was removed outright.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

fn run_contract(file: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--lib-dir")
        .arg(workspace_root().join("libs"))
        .arg(workspace_root().join("toolchain/cli/tests/libs").join(file))
        .output()
        .unwrap_or_else(|e| panic!("run lib contract {file}: {e}"));
    assert!(
        output.status.success(),
        "contract {file} exited with failure:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        !stdout.contains("FAIL"),
        "contract {file} reported failures:\n{stdout}"
    );
    stdout
}

fn assert_markers(stdout: &str, file: &str, markers: &[&str]) {
    for marker in markers {
        // `println` writes a string as itself; the quoting variant is
        // `prn`. An escaped "PASS" in this output would mean a string
        // was printed through the wrong path.
        let line = format!("PASS {marker}");
        assert!(
            stdout.contains(&line),
            "contract {file} missing PASS marker {marker:?}:\n{stdout}"
        );
    }
}

#[test]
fn persistent_library_contract() {
    let out = run_contract("persistent.zio");
    assert_markers(
        &out,
        "persistent.zio",
        &[
            "conj-vector",
            "conj-list",
            "conj-map",
            "conj-set",
            "pop-vector",
            "pop-empty-vector",
            "pop-list",
            "pop-empty-list",
            "peek-vector",
            "peek-empty-vector",
            "peek-list",
            "peek-empty-list",
            "merge",
            "merge-override",
            "set-count",
            "contains-yes",
            "contains-no",
            "contains-map-nil-value",
            "disj-removes",
            "disj-keeps",
            "disj-absent-idempotent",
            "disj-map",
        ],
    );
}

#[test]
fn datalog_library_contract() {
    let out = run_contract("datalog.zio");
    assert_markers(
        &out,
        "datalog.zio",
        &["transact-count", "transact-datom", "q-stub-values"],
    );
}

#[test]
fn protocol_library_contract() {
    let out = run_contract("protocol.zio");
    assert_markers(
        &out,
        "protocol.zio",
        &[
            "dispatch-dog",
            "dispatch-cat",
            "multi-arg",
            "satisfies-dog",
            "satisfies-cat",
            "satisfies-integer",
        ],
    );
}

#[test]
fn entity_library_contract() {
    let out = run_contract("entity.zio");
    assert_markers(
        &out,
        "entity.zio",
        &[
            "entity-type",
            "entity-slot",
            "entity-slot-age",
            "entity-id-lookup",
            "entity-id-non-nil",
            "entity-id-names-class",
        ],
    );
}

#[test]
fn pipeline_library_contract() {
    let out = run_contract("pipeline.zio");
    assert_markers(
        &out,
        "pipeline.zio",
        &[
            "filter-map",
            "aggregate-count",
            "extended-stages",
            "emit-stage",
            "expansion-shape",
            "unknown-stage-detected",
            "unsupported-aggregate-detected",
        ],
    );
}

/// W14: three indexes over one fact base, and the refusals that keep
/// them honest — a different AST is not merged, different probe sets are
/// not compared, and a licence violation is an error not a missing row.
#[test]
fn vector_library_contract() {
    let out = run_contract("vector.zio");
    assert_markers(
        &out,
        "vector.zio",
        &[
            "space-ok",
            "space-mismatch-refused",
            "space-mismatch-mentions-version",
            "space-empty-index-ok",
            "encoder-ok",
            "encoder-mismatch-refused",
            "cosine-identical",
            "cosine-orthogonal",
            "cosine-zero-vector",
            "threshold-passes",
            "threshold-fails",
            "nearest-returns-pair",
            "nearest-picks-collinear",
            "nearest-empty-index-nil",
            "query-space-refused",
            "query-space-refusal-not-a-record",
            "query-encoder-refused",
            "migration-sets-space",
            "migration-sets-encoder",
            "migration-records-origin",
            "migration-rewrites-vector",
            "migration-leaves-original",
            "invalidate-empties",
        ],
    );
}
