//! Image lifecycle contracts (P4, ADR-045 决定 8 / ADR-046 决定 6/7).
//! Every behavior runs the real CLI in a temporary directory against
//! real resources — a real tar.gz archive, a real SQLite database file,
//! real environment variables — no stand-ins for the commands under
//! test.
//!
//! Pinned surfaces:
//!
//! - `zio image check` — per-resource ready/failed list with categories,
//!   read-only (external data byte-identical), zero residue (archive
//!   staging removed), secret plaintext and env values never in output.
//! - `zio image prepare` — operation plan first, non-destructive actions
//!   execute (archive staged, SQLite seed created), destructive actions
//!   listed and refused without `--authorize-destructive` (file bytes
//!   unchanged), idempotent re-run (already satisfied, zero diff).
//! - `zio image run` — pre-validation is the check's read-only path and
//!   never prepares (missing SQLite file fails closed without being
//!   created), restore hooks run in depends+order with a step budget,
//!   hook failure cleans up created staging and leaves existing
//!   persistent data untouched.
//! - Same image, two binding sets; env bindings injected under the
//!   contract name; archive resources mounted at the contract mount
//!   point.
//! - Product switch (P4-b): `.zioge` is the default save product,
//!   legacy `.zio-image` writes remain only as the conversion boundary,
//!   `zio image run`/`inspect` refuse legacy with a `zio image convert`
//!   pointer, and `zio build` consumes `.zioge` containers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn fresh(tag: &str) -> Sandbox {
        let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("zio-lifecycle-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create sandbox");
        Sandbox { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Run the real CLI. `envs` are set on top of a scrubbed environment:
    /// the launcher grants exactly the named environment variables, so a
    /// test that forgets a grant sees the capability refusal, not a leak.
    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        self.run_tracked(args, envs).0
    }

    /// Run the real CLI and also report the child's pid, so residue
    /// assertions can scope temp-dir staging to exactly this invocation.
    fn run_tracked(&self, args: &[&str], envs: &[(&str, &str)]) -> (Output, u32) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
        command.args(args).current_dir(&self.root);
        command.env_remove("ZIO_PATH");
        command.env_remove("ZIO_HOME");
        // Deep stdlib evaluation in a test thread default would overflow;
        // the CLI gets the same headroom CI gives it.
        command.env("RUST_MIN_STACK", "134217728");
        for (name, value) in envs {
            command.env(name, value);
        }
        // Unlike Command::output(), spawn() does not pipe by default:
        // an unpiped child would inherit the test runner's streams and
        // the contract would compare against nothing.
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        let child = command.spawn().expect("run zio");
        let pid = child.id();
        let output = child.wait_with_output().expect("zio exits");
        (output, pid)
    }

    fn run_ok(&self, args: &[&str], envs: &[(&str, &str)]) -> String {
        let output = self.run(args, envs);
        assert!(
            output.status.success(),
            "command {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// Combined text of a failing run: the refusal must be findable
    /// wherever the command prints it.
    fn run_err(&self, args: &[&str], envs: &[(&str, &str)]) -> String {
        let output = self.run(args, envs);
        assert!(
            !output.status.success(),
            "command {:?} unexpectedly succeeded: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).expect("read file for digest");
    format!("{:x}", Sha256::digest(&bytes))
}

/// Count archive staging directories left in the temp dir by one exact
/// CLI invocation: staging names carry the creating process's pid
/// (`zio-archive-<resource>-<pid>-<n>`), so a before/after comparison
/// around that invocation is race-free by construction — concurrent
/// tests cannot be mistaken for this run's residue.
fn archive_staging_count_for(pid: u32) -> usize {
    let marker = format!("-{pid}-");
    fs::read_dir(std::env::temp_dir())
        .expect("temp dir")
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("zio-archive-") && name.contains(&marker) && entry.path().is_dir()
        })
        .count()
}

/// A real tar.gz archive fixture with one payload file; returns the
/// archive's SHA-256 (what the contract `:sha256` records).
fn make_archive(path: &Path, payload_name: &str, payload: &str) -> String {
    let tar_path = path.with_extension("tar");
    {
        let file = fs::File::create(&tar_path).expect("create tar");
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, payload_name, payload.as_bytes())
            .expect("append payload");
        builder.finish().expect("finish tar");
    }
    let tar_bytes = fs::read(&tar_path).expect("read tar");
    let mut encoder = GzEncoder::new(
        fs::File::create(path).expect("create archive"),
        Compression::default(),
    );
    std::io::Write::write_all(&mut encoder, &tar_bytes).expect("gzip");
    drop(encoder);
    let _ = fs::remove_file(&tar_path);
    sha256_file(path)
}

/// A real SQLite fixture database, exactly what the full contract
/// declares: meta version 3, users(id, name, initialized) with two data
/// rows and the initialized marker.
fn seed_database(path: &Path) {
    use rusqlite::Connection;
    let connection = Connection::open(path).expect("open fixture db");
    connection
        .execute_batch(
            "CREATE TABLE meta (version TEXT);
             INSERT INTO meta VALUES ('3');
             CREATE TABLE users (id TEXT, name TEXT, initialized TEXT);
             INSERT INTO users VALUES ('u1', 'ada', 'yes');
             INSERT INTO users VALUES ('u2', 'grace', 'yes');",
        )
        .expect("seed schema");
    connection.close().expect("close fixture db");
}

// ── Fixture containers ───────────────────────────────────────────

/// Hook declaration the container builder turns into manifest `:hooks`
/// plus a `hooks/` entry.
struct HookSpec {
    path: &'static str,
    source: &'static str,
    order: i64,
    depends: &'static [&'static str],
}

/// Build a `.zioge` container through the real save path, with optional
/// external-contract entries and recovery hooks. Deep evaluation runs on
/// a dedicated big-stack thread (same headroom the CI grants the CLI).
fn build_container(
    work: &Path,
    stem: &str,
    program: &str,
    roots: &[&str],
    external: &[String],
    hooks: &[HookSpec],
) -> PathBuf {
    let work = work.to_path_buf();
    let stem = stem.to_string();
    let program = program.to_string();
    let roots: Vec<String> = roots.iter().map(|s| s.to_string()).collect();
    let external: Vec<String> = external.to_vec();
    let hooks: Vec<(String, String, i64, Vec<String>)> = hooks
        .iter()
        .map(|hook| {
            (
                hook.path.to_string(),
                hook.source.to_string(),
                hook.order,
                hook.depends.iter().map(|s| s.to_string()).collect(),
            )
        })
        .collect();
    let handle = std::thread::Builder::new()
        .stack_size(134_217_728)
        .spawn(move || {
            use zio_core::bootstrap::{self, ModuleRoots};
            use zio_core::image::ImageLimits;
            use zio_core::image::zioge::{HookEntry, ImageKind, SaveSpec, parse_zdata, save_zioge};

            let ctx = bootstrap::language_context(ModuleRoots::empty())
                .expect("fixture language context");
            bootstrap::eval_source(&ctx, "fixture.zio", &program).expect("fixture program");
            let root_values: Vec<(String, zio_core::value::Value)> = roots
                .iter()
                .map(|name| {
                    (
                        name.clone(),
                        ctx.env
                            .get_owned(name)
                            .unwrap_or_else(|| panic!("root {name} missing")),
                    )
                })
                .collect();
            let external_data = external
                .iter()
                .map(|text| parse_zdata(text, "fixture contract").expect("contract data"))
                .collect::<Vec<_>>();
            let mut extra = Vec::new();
            let mut hook_entries = Vec::new();
            for (path, source, order, depends) in &hooks {
                extra.push(zio_core::archive::ArchiveEntry::new(
                    path.clone(),
                    source.clone().into_bytes(),
                ));
                hook_entries.push(HookEntry {
                    path: path.clone(),
                    sha256: format!("{:x}", Sha256::digest(source.as_bytes())),
                    order: *order,
                    depends: depends.clone(),
                });
            }
            let spec = SaveSpec {
                kind: Some(ImageKind::Env),
                entry: None,
                features: Vec::new(),
                target: None,
                provenance: None,
                external: external_data,
                hooks: hook_entries,
                extra_entries: extra,
                strip_doc: false,
            };
            let bytes = save_zioge(&ctx, &root_values, &ImageLimits::default(), &spec)
                .expect("fixture save");
            let out = work.join(format!("{stem}.zioge"));
            fs::write(&out, &bytes).expect("write fixture container");
            out
        })
        .expect("spawn fixture thread");
    handle.join().expect("fixture thread")
}

// ── Contract entry texts ─────────────────────────────────────────

fn env_contract() -> String {
    r#"{:id "app-env" :kind "env" :required true
  :name "APP_MODE" :type "string" :default "dev" :scope "run"}"#
        .to_string()
}

fn env_integer_contract() -> String {
    r#"{:id "app-env" :kind "env" :required true
  :name "APP_MODE" :type "integer" :default "0" :scope "run"}"#
        .to_string()
}

fn archive_contract(sha: &str) -> String {
    format!(
        r#"{{:id "assets" :kind "archive" :required true
  :sha256 "{sha}" :max-bytes 1048576 :formats ["tar.gz"] :mount-point "/res" :read-only true}}"#
    )
}

fn secret_contract() -> String {
    r#"{:id "api-key" :kind "secret" :required true :purpose "upstream auth" :rotation "90d"}"#
        .to_string()
}

/// The full SQLite contract: schema version, one table with declared
/// columns and a marker dataset — everything prepare can seed and check
/// can verify read-only.
fn sqlite_full_contract() -> String {
    r#"{:id "store" :kind "database" :required true :driver "sqlite" :permissions ["read"]
  :schema {:version {:table "meta" :column "version" :expected "3"}
           :tables ["users"]
           :columns {"users" ["id" "name" "initialized"]}}
  :datasets [{:name "users" :marker {:column "initialized" :value "yes"}}]}"#
        .to_string()
}

/// SQLite contract that additionally requires an `email` column: against
/// the seeded fixture (which lacks it) this is schema migration on a
/// non-empty table — the destructive-authorization case.
fn sqlite_email_contract() -> String {
    r#"{:id "store" :kind "database" :required true :driver "sqlite" :permissions ["read"]
  :schema {:version {:table "meta" :column "version" :expected "3"}
           :tables ["users"]
           :columns {"users" ["id" "name" "initialized" "email"]}}}"#
        .to_string()
}

/// Bindings document naming all four standard contract ids.
fn write_bindings(work: &Path, name: &str, db_file: &str) -> PathBuf {
    let path = work.join(format!("bindings-{name}.zio"));
    let text = format!(
        r#"{{:schema 1
 :bindings {{"app-env" {{:provider "env" :ref "P4_APP_MODE"}}
            "assets"  {{:provider "file" :ref "{archive}"}}
            "api-key" {{:provider "env" :ref "P4_API_KEY" :secret true}}
            "store"   {{:provider "sqlite" :ref "{db}"}}}}}}
"#,
        archive = work.join("assets.tar.gz").display(),
        db = work.join(db_file).display(),
    );
    fs::write(&path, text).expect("write bindings");
    path
}

/// The standard fixture: env + archive + secret + the full sqlite
/// contract, no hooks, one root. Returns (image, bindings, archive sha).
fn standard_image(work: &Path, stem: &str, sqlite: String) -> (PathBuf, PathBuf, String) {
    let sha = make_archive(
        &work.join("assets.tar.gz"),
        "data.txt",
        "asset payload for p4",
    );
    let image = build_container(
        work,
        stem,
        "(def status :ready)",
        &["status"],
        &[
            env_contract(),
            archive_contract(&sha),
            secret_contract(),
            sqlite,
        ],
        &[],
    );
    let bindings = write_bindings(work, stem, "store.sqlite");
    (image, bindings, sha)
}

fn check_command(image: &Path, bindings: &Path) -> Vec<String> {
    vec![
        "image".into(),
        "check".into(),
        image.display().to_string(),
        "--bindings".into(),
        bindings.display().to_string(),
        "--env".into(),
        "P4_APP_MODE".into(),
        "--env".into(),
        "P4_API_KEY".into(),
        "--grant-dir".into(),
    ]
}

/// The two environment grants every standard-fixture lifecycle command
/// needs, with values the output must never contain.
const ENV_GRANTS: &[(&str, &str)] = &[
    ("P4_APP_MODE", "production-cluster-7"),
    ("P4_API_KEY", "sk-super-secret-value"),
];

// ── check ────────────────────────────────────────────────────────

#[test]
fn check_reports_ready_for_every_resource_and_masks_secrets() {
    let work = Sandbox::fresh("check-ready");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    let db = work.path("store.sqlite");
    seed_database(&db);
    let db_digest_before = sha256_file(&db);

    let mut args = check_command(&image, &bindings);
    args.push(work.root.display().to_string());
    let stdout = work.run_ok(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );

    // Per-resource list with logical ids and kinds.
    assert!(stdout.contains("ready app-env kind=env"), "{stdout}");
    assert!(stdout.contains("ready assets kind=archive"), "{stdout}");
    assert!(stdout.contains("ready api-key kind=secret"), "{stdout}");
    assert!(stdout.contains("ready store kind=database"), "{stdout}");

    // Secrets stay masked: neither the env value nor the secret value
    // appears anywhere in the output.
    assert!(!stdout.contains("production-cluster-7"), "{stdout}");
    assert!(!stdout.contains("sk-super-secret-value"), "{stdout}");

    // check is read-only: the external database is byte-identical.
    assert_eq!(
        db_digest_before,
        sha256_file(&db),
        "check must not modify the bound database"
    );
}

#[test]
fn check_without_grants_reports_capability_denial_with_logical_id() {
    let work = Sandbox::fresh("check-denied");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    seed_database(&work.path("store.sqlite"));

    // The env variables are set in the process environment but never
    // granted by the launcher: the refusal is capability-denied, not a
    // silent read and not a missing-resource confusion.
    let mut args = check_command(&image, &bindings);
    args.pop(); // no --grant-dir value: no read roots granted
    let text = work.run_err(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(text.contains("capability-denied"), "{text}");
    assert!(text.contains("app-env"), "{text}");
    assert!(!text.contains("production-cluster-7"), "{text}");
}

#[test]
fn check_missing_required_resource_fails_with_category_and_zero_residue() {
    let work = Sandbox::fresh("check-missing");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    let db = work.path("store.sqlite");
    seed_database(&db);
    let db_digest_before = sha256_file(&db);

    // P4_APP_MODE granted but never set: missing-required-resource.
    let grants: &[(&str, &str)] = &[("P4_API_KEY", "sk-super-secret-value")];
    let mut args = check_command(&image, &bindings);
    args.push(work.root.display().to_string());
    let (output, pid) =
        work.run_tracked(&args.iter().map(String::as_str).collect::<Vec<_>>(), grants);
    assert!(
        !output.status.success(),
        "check unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("missing-required-resource"), "{text}");
    assert!(text.contains("app-env"), "{text}");
    assert!(text.contains("P4_APP_MODE"), "{text}");
    assert!(!text.contains("sk-super-secret-value"), "{text}");

    // The bound database is untouched and no archive staging survives
    // the check (staging is created for verification and cleaned).
    assert_eq!(
        db_digest_before,
        sha256_file(&db),
        "check left the db changed"
    );
    assert_eq!(
        archive_staging_count_for(pid),
        0,
        "archive staging survived check"
    );
}

#[test]
fn check_env_type_mismatch_is_typed() {
    let work = Sandbox::fresh("check-type");
    let sha = make_archive(
        &work.path("assets.tar.gz"),
        "data.txt",
        "asset payload for p4",
    );
    let image = build_container(
        &work.root,
        "app-int",
        "(def status :ready)",
        &["status"],
        &[env_integer_contract(), archive_contract(&sha)],
        &[],
    );
    let bindings = work.path("bindings-int.zio");
    fs::write(
        &bindings,
        format!(
            r#"{{:schema 1
 :bindings {{"app-env" {{:provider "env" :ref "P4_APP_MODE"}}
            "assets"  {{:provider "file" :ref "{archive}"}}}}}}
"#,
            archive = work.path("assets.tar.gz").display(),
        ),
    )
    .expect("write bindings");
    // APP_MODE is declared integer; "not-a-number" is a typed
    // invalid-input with the logical id, not a silent coercion.
    let grants: &[(&str, &str)] = &[("P4_APP_MODE", "not-a-number")];
    let mut args = check_command(&image, &bindings);
    args.push(work.root.display().to_string());
    // The helper grants P4_API_KEY too; drop it (no secret contract here).
    if let Some(pos) = args.iter().position(|arg| arg == "P4_API_KEY") {
        args.remove(pos);
        args.remove(pos - 1); // its --env flag
    }
    let text = work.run_err(&args.iter().map(String::as_str).collect::<Vec<_>>(), grants);
    assert!(text.contains("invalid-input"), "{text}");
    assert!(text.contains("app-env"), "{text}");
    assert!(text.contains("integer"), "{text}");
}

#[test]
fn same_image_passes_check_against_two_binding_sets() {
    let work = Sandbox::fresh("check-two-envs");
    let (image, _bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    for name in ["store-a.sqlite", "store-b.sqlite"] {
        seed_database(&work.path(name));
    }
    for name in ["store-a.sqlite", "store-b.sqlite"] {
        let bindings = write_bindings(&work.root, name, name);
        let mut args = check_command(&image, &bindings);
        args.push(work.root.display().to_string());
        work.run_ok(
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            ENV_GRANTS,
        );
    }
}

// ── prepare ──────────────────────────────────────────────────────

fn prepare_command(work: &Sandbox, image: &Path, bindings: &Path, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "image".to_string(),
        "prepare".to_string(),
        image.display().to_string(),
        "--bindings".to_string(),
        bindings.display().to_string(),
        "--env".to_string(),
        "P4_APP_MODE".to_string(),
        "--env".to_string(),
        "P4_API_KEY".to_string(),
        "--grant-dir".to_string(),
        work.root.display().to_string(),
        "--prepare-root".to_string(),
        work.path("prepare").display().to_string(),
    ];
    for item in extra {
        args.push(item.to_string());
    }
    args
}

#[test]
fn prepare_prints_plan_and_executes_non_destructive_actions() {
    let work = Sandbox::fresh("prepare-execute");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    let db = work.path("store.sqlite");
    assert!(!db.exists(), "fixture requires an unprepared database");

    let args = prepare_command(&work, &image, &bindings, &[]);
    let stdout = work.run_ok(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );

    // The plan names every action with its category before executing.
    assert!(stdout.contains("plan store database: create"), "{stdout}");
    assert!(stdout.contains("plan assets archive: expand"), "{stdout}");
    assert!(stdout.contains("[create]"), "{stdout}");
    assert!(stdout.contains("[expand]"), "{stdout}");
    assert!(stdout.contains("prepare root:"), "{stdout}");

    // The SQLite seed exists with the declared schema and marker row.
    {
        use rusqlite::Connection;
        let connection = Connection::open(&db).expect("open prepared db");
        let version: String = connection
            .query_row("SELECT version FROM meta LIMIT 1", [], |row| row.get(0))
            .expect("version row");
        assert_eq!(version, "3", "seeded schema version");
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
            .expect("count");
        assert_eq!(rows, 1, "prepare inserts only the declared marker row");
        let markers: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM users WHERE initialized = 'yes'",
                [],
                |row| row.get(0),
            )
            .expect("marker count");
        assert_eq!(markers, 1, "marker dataset initialized by prepare");
        connection.close().expect("close");
    }

    // The archive is staged under the declared prepare root.
    let staging = work.path("prepare").join("assets");
    assert!(staging.is_dir(), "archive staging missing: {stdout}");
    assert_eq!(
        fs::read_to_string(staging.join("data.txt")).expect("staged payload"),
        "asset payload for p4"
    );
}

#[test]
fn prepare_refuses_marker_columns_outside_the_declared_schema() {
    let work = Sandbox::fresh("prepare-marker");
    // The marker column "flags" is not among the declared columns: the
    // seeded table could not hold its own marker, which is a plan-time
    // shape rejection, never a mid-execute backend surprise.
    let contract =
        r#"{:id "store" :kind "database" :required true :driver "sqlite" :permissions ["read"]
  :schema {:version {:table "meta" :column "version" :expected "3"}
           :tables ["users"]
           :columns {"users" ["id"]}}
  :datasets [{:name "users" :marker {:column "flags" :value "on"}}]}"#
            .to_string();
    let sha = make_archive(
        &work.path("assets.tar.gz"),
        "data.txt",
        "asset payload for p4",
    );
    let image = build_container(
        &work.root,
        "marker",
        "(def status :ready)",
        &["status"],
        &[archive_contract(&sha), contract],
        &[],
    );
    let bindings = work.path("bindings-marker.zio");
    fs::write(
        &bindings,
        format!(
            r#"{{:schema 1
 :bindings {{"assets" {{:provider "file" :ref "{archive}"}}
            "store"   {{:provider "sqlite" :ref "{db}"}}}}}}
"#,
            archive = work.path("assets.tar.gz").display(),
            db = work.path("store.sqlite").display(),
        ),
    )
    .expect("write bindings");
    let args = prepare_command(&work, &image, &bindings, &[]);
    let text = work.run_err(&args.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
    assert!(text.contains("invalid-input"), "{text}");
    assert!(text.contains("marker column"), "{text}");
    assert!(
        !work.path("store.sqlite").exists(),
        "a refused prepare must not leave a database"
    );
}

#[test]
fn prepare_rerun_is_idempotent_with_zero_diff() {
    let work = Sandbox::fresh("prepare-idempotent");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    let db = work.path("store.sqlite");
    let args = prepare_command(&work, &image, &bindings, &[]);
    work.run_ok(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    let db_digest = sha256_file(&db);
    let staging_digest = sha256_file(&work.path("prepare").join("assets").join("data.txt"));

    let second = work.run_ok(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(
        second.contains("already"),
        "re-run must report satisfied items, not re-execute: {second}"
    );
    assert!(
        !second.contains("[create]") && !second.contains("[expand]"),
        "re-run must not plan actions again: {second}"
    );
    assert_eq!(
        db_digest,
        sha256_file(&db),
        "idempotent prepare changed the database"
    );
    assert_eq!(
        staging_digest,
        sha256_file(&work.path("prepare").join("assets").join("data.txt")),
        "idempotent prepare changed the staged archive"
    );
}

#[test]
fn prepare_refuses_destructive_without_authorization_and_preserves_bytes() {
    let work = Sandbox::fresh("prepare-destructive");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_email_contract());
    let db = work.path("store.sqlite");
    // Existing database with real data but without the declared email
    // column: adding it is schema migration on a non-empty table.
    seed_database(&db);
    let digest_before = sha256_file(&db);

    let args = prepare_command(&work, &image, &bindings, &[]);
    let text = work.run_err(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(
        text.contains("alter table users add column"),
        "destructive action was not listed: {text}"
    );
    assert!(
        text.contains("--authorize-destructive"),
        "refusal did not name the authorization flag: {text}"
    );
    assert_eq!(
        digest_before,
        sha256_file(&db),
        "a refused prepare must not touch the database"
    );

    // With explicit authorization the migration executes and the
    // existing rows survive.
    let args = prepare_command(&work, &image, &bindings, &["--authorize-destructive"]);
    let stdout = work.run_ok(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(stdout.contains("alter table users add column"), "{stdout}");
    {
        use rusqlite::Connection;
        let connection = Connection::open(&db).expect("open migrated db");
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
            .expect("count");
        assert_eq!(rows, 2, "authorized migration lost existing rows");
        let emails: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('users') WHERE name = 'email'",
                [],
                |row| row.get(0),
            )
            .expect("column count");
        assert_eq!(emails, 1, "declared column was not added");
        connection.close().expect("close");
    }
}

// ── run ──────────────────────────────────────────────────────────

fn run_command(work: &Sandbox, image: &Path, bindings: &Path, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "image".to_string(),
        "run".to_string(),
        image.display().to_string(),
        "--bindings".to_string(),
        bindings.display().to_string(),
        "--env".to_string(),
        "P4_APP_MODE".to_string(),
        "--env".to_string(),
        "P4_API_KEY".to_string(),
        "--grant-dir".to_string(),
        work.root.display().to_string(),
    ];
    for item in extra {
        args.push(item.to_string());
    }
    args
}

#[test]
fn run_fails_closed_on_missing_resources_and_never_prepares() {
    let work = Sandbox::fresh("run-no-prepare");
    let (image, bindings, _sha) = standard_image(&work.root, "app", sqlite_full_contract());
    let db = work.path("store.sqlite");
    assert!(!db.exists());

    let args = run_command(&work, &image, &bindings, &["--eval", "status"]);
    let (output, pid) = work.run_tracked(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(
        !output.status.success(),
        "run unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("missing-required-resource"), "{text}");
    assert!(text.contains("store"), "{text}");
    // run must not create the database file it found missing, must not
    // stage the archive durably, and must not build a prepare tree.
    assert!(!db.exists(), "run created the missing database (prepared)");
    assert!(!work.path("prepare").exists(), "run built a prepare tree");
    assert_eq!(
        archive_staging_count_for(pid),
        0,
        "run left archive staging behind on failure"
    );
}

#[test]
fn run_executes_hooks_in_depends_order_before_the_entry() {
    let work = Sandbox::fresh("run-hooks");
    let sha = make_archive(
        &work.path("assets.tar.gz"),
        "data.txt",
        "asset payload for p4",
    );
    let image = build_container(
        &work.root,
        "hooked",
        "(def status :done)",
        &["status"],
        &[archive_contract(&sha)],
        &[
            HookSpec {
                path: "hooks/late.zio",
                source: "(println \"hook-late\")",
                order: 1,
                depends: &["hooks/first.zio"],
            },
            HookSpec {
                path: "hooks/first.zio",
                source: "(println \"hook-first\")",
                order: 9,
                depends: &[],
            },
        ],
    );
    let bindings = work.path("bindings-hooks.zio");
    fs::write(
        &bindings,
        format!(
            r#"{{:schema 1
 :bindings {{"assets" {{:provider "file" :ref "{archive}"}}}}}}
"#,
            archive = work.path("assets.tar.gz").display(),
        ),
    )
    .expect("write bindings");

    let args = run_command(&work, &image, &bindings, &["--eval", "status"]);
    let stdout = work.run_ok(&args.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
    let first = stdout.find("hook-first").expect("first hook ran");
    let late = stdout.find("hook-late").expect("late hook ran");
    let entry = stdout.find(":done").expect("entry value printed");
    assert!(
        first < late && late < entry,
        "hooks must run in depends order before the entry: {stdout}"
    );

    // The archive resource is mounted at the contract mount point.
    let args = run_command(
        &work,
        &image,
        &bindings,
        &["--eval", r#"(slurp "/res/data.txt")"#],
    );
    let stdout = work.run_ok(&args.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
    assert!(stdout.contains("asset payload for p4"), "{stdout}");
}

#[test]
fn run_injects_env_binding_under_the_contract_name() {
    let work = Sandbox::fresh("run-env-inject");
    let image = build_container(
        &work.root,
        "envy",
        "(def status :ready)",
        &["status"],
        &[env_contract()],
        &[],
    );
    let bindings = work.path("bindings-env.zio");
    fs::write(
        &bindings,
        r#"{:schema 1
 :bindings {"app-env" {:provider "env" :ref "P4_APP_MODE"}}}
"#,
    )
    .expect("write bindings");
    let args = run_command(&work, &image, &bindings, &["--eval", "APP_MODE"]);
    let stdout = work.run_ok(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(stdout.contains("production-cluster-7"), "{stdout}");
}

#[test]
fn hook_failure_cleans_staging_and_keeps_persistent_data() {
    let work = Sandbox::fresh("run-hook-fail");
    let sha = make_archive(
        &work.path("assets.tar.gz"),
        "data.txt",
        "asset payload for p4",
    );
    let image = build_container(
        &work.root,
        "hookfail",
        "(def status :done)",
        &["status"],
        &[archive_contract(&sha)],
        &[
            HookSpec {
                path: "hooks/ok.zio",
                source: "(println \"hook-ok\")",
                order: 1,
                depends: &[],
            },
            HookSpec {
                path: "hooks/boom.zio",
                source: "(println \"hook-boom-start\") (error! 'hook-explosion)",
                order: 2,
                depends: &["hooks/ok.zio"],
            },
        ],
    );
    let db = work.path("store.sqlite");
    seed_database(&db);
    let bindings = work.path("bindings-hookfail.zio");
    fs::write(
        &bindings,
        format!(
            r#"{{:schema 1
 :bindings {{"assets" {{:provider "file" :ref "{archive}"}}}}}}
"#,
            archive = work.path("assets.tar.gz").display(),
        ),
    )
    .expect("write bindings");
    let digest_before = sha256_file(&db);

    let args = run_command(&work, &image, &bindings, &["--eval", "status"]);
    let (output, pid) = work.run_tracked(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        ENV_GRANTS,
    );
    assert!(
        !output.status.success(),
        "run unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        text.contains("hooks/boom.zio"),
        "failure did not name the hook: {text}"
    );
    assert!(text.contains("hook-explosion"), "{text}");

    // Readiness failed: the entry never ran, the persistent database is
    // byte-identical, and the staging created for this run is gone.
    assert_eq!(
        digest_before,
        sha256_file(&db),
        "hook failure damaged the database"
    );
    assert_eq!(
        archive_staging_count_for(pid),
        0,
        "hook failure left archive staging behind"
    );
}

#[test]
fn run_env_image_without_entry_requires_eval() {
    let work = Sandbox::fresh("run-no-entry");
    let image = build_container(&work.root, "bare", "(def unused 1)", &[], &[], &[]);
    let text = work.run_err(&["image", "run", &image.display().to_string()], &[]);
    assert!(text.contains("no entry"), "{text}");
    assert!(text.contains("--eval"), "{text}");
    let stdout = work.run_ok(
        &["image", "run", &image.display().to_string(), "--eval", "41"],
        &[],
    );
    assert!(stdout.contains("41"), "{stdout}");
}

#[test]
fn run_hook_budget_is_enforced() {
    let work = Sandbox::fresh("run-hook-budget");
    let image = build_container(
        &work.root,
        "budget",
        "(def status :done)",
        &["status"],
        &[],
        &[HookSpec {
            path: "hooks/spin.zio",
            source: "(loop () (recur))",
            order: 1,
            depends: &[],
        }],
    );
    let text = work.run_err(
        &[
            "image",
            "run",
            &image.display().to_string(),
            "--eval",
            "status",
        ],
        &[],
    );
    assert!(
        text.contains("hooks/spin.zio"),
        "budget exhaustion did not name the hook: {text}"
    );
}

// ── product switch (P4-b) ────────────────────────────────────────

fn example(name: &str) -> String {
    workspace_root()
        .join("examples/toolchain")
        .join(name)
        .display()
        .to_string()
}

#[test]
fn save_produces_zioge_by_default_and_legacy_only_as_conversion_boundary() {
    let work = Sandbox::fresh("save-switch");
    let image = work.path("session.zioge");
    work.run_ok(
        &[
            "image",
            "save",
            &example("image-session.zio"),
            "-o",
            &image.display().to_string(),
        ],
        &[],
    );
    let bytes = fs::read(&image).expect("container bytes");
    assert!(
        bytes.starts_with(b"PK\x03\x04"),
        "default save must write a zioge container"
    );

    let stdout = work.run_ok(&["image", "inspect", &image.display().to_string()], &[]);
    assert!(stdout.contains("format: zioge v1"), "{stdout}");
    let run_out = work.run_ok(
        &[
            "image",
            "run",
            &image.display().to_string(),
            "--eval",
            "(do (call (get root-0 :bump)) (call (get root-0 :get)))",
        ],
        &[],
    );
    assert_eq!(run_out.trim(), "1", "{run_out}");

    // The legacy extension remains writable only as the conversion
    // boundary: save → convert → zioge. The *container* is legacy — the
    // bare JSON text — but the graph inside it keeps the current graph
    // version, so a converted product is a repack of a current graph and
    // never a reinterpretation of an older one.
    let legacy = work.path("session.zio-image");
    work.run_ok(
        &[
            "image",
            "save",
            &example("image-session.zio"),
            "-o",
            &legacy.display().to_string(),
        ],
        &[],
    );
    let legacy_bytes = fs::read(&legacy).expect("legacy bytes");
    assert!(
        legacy_bytes.starts_with(b"{"),
        "legacy write must stay the legacy JSON container"
    );
    let legacy_text = String::from_utf8(legacy_bytes.clone()).expect("legacy text");
    let legacy_graph = zio_core::image::wire::Image::parse(&legacy_text)
        .expect("the legacy container carries a current graph");
    assert_eq!(
        legacy_graph.header.format_version,
        zio_core::image::wire::FORMAT_VERSION,
        "the legacy container must not claim an old graph version"
    );
    let converted = work.path("converted.zioge");
    work.run_ok(
        &[
            "image",
            "convert",
            &legacy.display().to_string(),
            "-o",
            &converted.display().to_string(),
        ],
        &[],
    );
    let run_out = work.run_ok(
        &[
            "image",
            "run",
            &converted.display().to_string(),
            "--eval",
            "(do (call (get root-0 :bump)) (call (get root-0 :get)))",
        ],
        &[],
    );
    assert_eq!(run_out.trim(), "1", "{run_out}");
}

#[test]
fn legacy_images_are_refused_with_a_convert_pointer() {
    let work = Sandbox::fresh("legacy-refusal");
    let legacy = work.path("old.zio-image");
    work.run_ok(
        &[
            "image",
            "save",
            &example("image-session.zio"),
            "-o",
            &legacy.display().to_string(),
        ],
        &[],
    );
    let run_text = work.run_err(&["image", "run", &legacy.display().to_string()], &[]);
    assert!(run_text.contains("zio image convert"), "{run_text}");
    let inspect_text = work.run_err(&["image", "inspect", &legacy.display().to_string()], &[]);
    assert!(inspect_text.contains("zio image convert"), "{inspect_text}");
    let build_text = work.run_err(
        &[
            "build",
            &legacy.display().to_string(),
            "--target",
            "native",
            "-o",
            &work.path("app").display().to_string(),
            "--entry",
            "1",
        ],
        &[],
    );
    assert!(build_text.contains("zio image convert"), "{build_text}");
}

#[test]
fn a_pre_switch_graph_is_refused_by_the_conversion_boundary() {
    // A graph from before the ADR-096/097/098 switch is never repacked:
    // the boundary would be reading old semantics under the current
    // reader. It is refused by version, and the refusal names the
    // version — it is never silently rewritten to the current one.
    let work = Sandbox::fresh("pre-switch-graph");
    let legacy = work.path("old.zio-image");
    work.run_ok(
        &[
            "image",
            "save",
            &example("image-session.zio"),
            "-o",
            &legacy.display().to_string(),
        ],
        &[],
    );
    let text = fs::read_to_string(&legacy).expect("legacy text");
    let mut graph = zio_core::image::wire::Image::parse(&text).expect("current graph");
    graph.header.format_version = zio_core::image::wire::LEGACY_FORMAT_VERSION;
    fs::write(&legacy, graph.canonical().expect("canonical")).expect("write v1 graph");

    let text = work.run_err(
        &[
            "image",
            "convert",
            &legacy.display().to_string(),
            "-o",
            &work.path("converted.zioge").display().to_string(),
        ],
        &[],
    );
    assert!(
        text.contains("format version 1") && text.contains("not readable"),
        "a pre-switch graph must be refused by version: {text}"
    );
}

#[test]
fn build_consumes_zioge_containers_for_native_apps() {
    let work = Sandbox::fresh("build-zioge");
    let image = work.path("session.zioge");
    work.run_ok(
        &[
            "image",
            "save",
            &example("image-session.zio"),
            "-o",
            &image.display().to_string(),
        ],
        &[],
    );
    let app = work.path("img-app");
    work.run_ok(
        &[
            "build",
            &image.display().to_string(),
            "--target",
            "native",
            "-o",
            &app.display().to_string(),
            "--entry",
            "(call (get root-0 :bump))",
        ],
        &[],
    );
    let run = Command::new(&app)
        .current_dir(&work.root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_MIN_STACK", "134217728")
        .output()
        .expect("bundled app runs");
    assert!(
        run.status.success(),
        "bundled app failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "1");
}
