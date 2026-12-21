//! `zio test` & `zio check` — native test runner (ADR-016) and static
//! check driver with ADR-013 structured diagnostics (`--json`, error codes,
//! source spans, and repair hints).
//!
//! `zio test` discovers `*_test.zio` / `*-test.zio` files (or explicit file
//! paths), executes files concurrently across worker threads (`--jobs N`)
//! while preserving deterministic sorted output, pre-registers the embedded
//! `zio/test` module, supports `--filter`, `--fail-fast`, `--json`, and
//! per-case / total `duration_ms` timing.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::value::Value;

const ZIO_TEST_SOURCE: &str = include_str!("../../../libs/zio/test.zio");

pub const TEST_USAGE: &str = "\
Usage: zio test [PATHS...] [--filter SUBSTR] [--jobs N] [--fail-fast] [--json] [--root DIR]...

  PATHS...         test files or directories to scan for *_test.zio / *-test.zio
                   (defaults to current directory '.')
  --filter SUBSTR  run only tests whose name contains SUBSTR
  -j, --jobs N     number of parallel file worker threads (default: available CPU cores)
  --fail-fast      stop starting new test files after the first failure
  --json           emit machine-readable JSON report to stdout
  --root DIR       add an extra module search root (repeatable)
  -h, --help       show this help message
";

pub const CHECK_USAGE: &str = "\
Usage: zio check [--json] [--root DIR]... FILE...

  FILE...          one or more .zio source files to parse, compile, and typecheck
  --json           emit ADR-013 structured JSON diagnostics to stdout
  --root DIR       add an extra module search root (repeatable)
  -h, --help       show this help message
";

struct TestArgs {
    paths: Vec<PathBuf>,
    filter: Option<String>,
    jobs: Option<usize>,
    fail_fast: bool,
    json: bool,
    extra_roots: Vec<PathBuf>,
}

struct CaseOutcome {
    file: String,
    name: String,
    passed: bool,
    duration_ms: u128,
    error: Option<String>,
    error_code: Option<String>,
    category: Option<String>,
    line: Option<usize>,
    col: Option<usize>,
    hint: Option<String>,
}

impl CaseOutcome {
    fn from_eval_error(file: String, name: &str, err: &EvalError, duration_ms: u128) -> Self {
        let span = err.span_context().span;
        CaseOutcome {
            file,
            name: name.to_string(),
            passed: false,
            duration_ms,
            error: Some(err.to_string()),
            error_code: Some(err.diagnostic_code().to_string()),
            category: Some(err.diagnostic_category().to_string()),
            line: span.map(|s| s.line),
            col: span.map(|s| s.col),
            hint: err.diagnostic_hint(),
        }
    }
}

fn parse_test_args(argv: &[String]) -> Result<Option<TestArgs>, String> {
    let mut paths = Vec::new();
    let mut filter = None;
    let mut jobs = None;
    let mut fail_fast = false;
    let mut json = false;
    let mut extra_roots = Vec::new();

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" => {
                print!("{TEST_USAGE}");
                return Ok(None);
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--fail-fast" => {
                fail_fast = true;
                i += 1;
            }
            "-j" | "--jobs" => {
                let Some(val) = argv.get(i + 1) else {
                    return Err("--jobs requires a positive integer".to_string());
                };
                let parsed: usize = val
                    .parse()
                    .map_err(|_| format!("--jobs expects a positive integer, got: {val}"))?;
                if parsed == 0 {
                    return Err("--jobs must be at least 1".to_string());
                }
                jobs = Some(parsed);
                i += 2;
            }
            "--filter" => {
                let Some(val) = argv.get(i + 1) else {
                    return Err("--filter requires a substring argument".to_string());
                };
                filter = Some(val.clone());
                i += 2;
            }
            "--root" => {
                let Some(val) = argv.get(i + 1) else {
                    return Err("--root requires a directory path".to_string());
                };
                extra_roots.push(PathBuf::from(val));
                i += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option for `zio test`: {flag}"));
            }
            path => {
                paths.push(PathBuf::from(path));
                i += 1;
            }
        }
    }

    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    Ok(Some(TestArgs {
        paths,
        filter,
        jobs,
        fail_fast,
        json,
        extra_roots,
    }))
}

fn is_test_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with("_test.zio") || name.ends_with("-test.zio")
}

fn collect_test_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for path in paths {
        if !path.exists() {
            return Err(format!("test path does not exist: {}", path.display()));
        }
        if path.is_file() {
            out.push(path.clone());
        } else if path.is_dir() {
            walk_dir(path, &mut out)?;
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn walk_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory {}: {e}", dir.display()))?;
    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?;
        children.push(entry.path());
    }
    children.sort();
    for child in children {
        let name = child.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        if child.is_dir() {
            walk_dir(&child, out)?;
        } else if child.is_file() && is_test_file(&child) {
            out.push(child);
        }
    }
    Ok(())
}

fn build_roots_for(file: &Path, extra_roots: &[PathBuf]) -> Result<ModuleRoots, String> {
    let mut roots = extra_roots.to_vec();
    if let Some(parent) = file.parent() {
        if !parent.as_os_str().is_empty() {
            roots.push(parent.to_path_buf());
        }
    }
    roots.push(PathBuf::from("."));
    let libs = PathBuf::from("libs");
    if libs.is_dir() {
        roots.push(libs);
    }
    if let Some(paths) = std::env::var_os("ZIO_PATH") {
        roots.extend(std::env::split_paths(&paths));
    }
    ModuleRoots::new(roots).map_err(|e| format!("failed to initialize module roots: {e}"))
}

fn map_get<'a>(map: &'a im::HashMap<Value, Value>, key: &str) -> Option<&'a Value> {
    map.get(&Value::Keyword(key.into()))
}

fn format_error_value(err: &Value) -> String {
    if let Value::Map(map) = err {
        if let Some(Value::String(msg)) = map_get(map, "message") {
            return msg.to_string();
        }
    }
    if let Value::Object(obj) = err {
        if let Some(inst) = obj
            .inner()
            .as_any()
            .downcast_ref::<zio_core::value::ZosInstance>()
        {
            if let Ok(Value::String(msg)) = zio_core::zos::class::read_instance_slot(inst, "message")
            {
                return msg.to_string();
            }
        }
    }
    err.to_string()
}

fn run_file(file: &Path, filter: Option<&str>, extra_roots: &[PathBuf]) -> Vec<CaseOutcome> {
    let started = Instant::now();
    let file_label = file.display().to_string();
    let source = match fs::read_to_string(file) {
        Ok(src) => src,
        Err(e) => {
            return vec![CaseOutcome {
                file: file_label,
                name: "<load>".to_string(),
                passed: false,
                duration_ms: started.elapsed().as_millis(),
                error: Some(format!("failed to read file: {e}")),
                error_code: Some("ZIO-E012".to_string()),
                category: Some("load-error".to_string()),
                line: None,
                col: None,
                hint: None,
            }];
        }
    };

    let roots = match build_roots_for(file, extra_roots) {
        Ok(r) => r,
        Err(e) => {
            return vec![CaseOutcome {
                file: file_label,
                name: "<init>".to_string(),
                passed: false,
                duration_ms: started.elapsed().as_millis(),
                error: Some(e),
                error_code: Some("ZIO-E012".to_string()),
                category: Some("load-error".to_string()),
                line: None,
                col: None,
                hint: None,
            }];
        }
    };

    let ctx = match language_context(roots) {
        Ok(c) => c,
        Err(e) => {
            return vec![CaseOutcome::from_eval_error(
                file_label,
                "<init>",
                &e,
                started.elapsed().as_millis(),
            )];
        }
    };

    // Pre-register the embedded `zio/test` module so `(require [zio/test ...])`
    // works in any project without needing `--root libs`.
    if let Err(e) = bytecode::run_source(&ctx, "zio/test.zio", ZIO_TEST_SOURCE) {
        return vec![CaseOutcome::from_eval_error(
            file_label,
            "<zio/test>",
            &e,
            started.elapsed().as_millis(),
        )];
    }

    // Evaluate the test file itself.
    if let Err(e) = bytecode::run_source(&ctx, &file_label, &source) {
        return vec![CaseOutcome::from_eval_error(
            file_label,
            "<top-level>",
            &e,
            started.elapsed().as_millis(),
        )];
    }

    // Check if the file registered any `deftest` cases.
    let registered_count = match bytecode::run_source(
        &ctx,
        "<zio-test-count>",
        "(count (zio/test/registered-tests))",
    ) {
        Ok(Value::Integer(n)) => n,
        _ => 0,
    };

    if registered_count == 0 {
        if let Some(sub) = filter {
            if !file_label.contains(sub) {
                return Vec::new();
            }
        }
        return vec![CaseOutcome {
            file: file_label,
            name: "<top-level>".to_string(),
            passed: true,
            duration_ms: started.elapsed().as_millis(),
            error: None,
            error_code: None,
            category: None,
            line: None,
            col: None,
            hint: None,
        }];
    }

    let runner_expr = match filter {
        Some(sub) => format!("(zio/test/run-registered-tests {})", json_string(sub)),
        None => "(zio/test/run-registered-tests nil)".to_string(),
    };

    let suite_start = Instant::now();
    let summary = match bytecode::run_source(&ctx, "<zio-test-run>", &runner_expr) {
        Ok(v) => v,
        Err(e) => {
            return vec![CaseOutcome::from_eval_error(
                file_label,
                "<runner>",
                &e,
                started.elapsed().as_millis(),
            )];
        }
    };
    let suite_ms = suite_start.elapsed().as_millis();

    let Value::Map(map) = summary else {
        return vec![CaseOutcome {
            file: file_label,
            name: "<runner>".to_string(),
            passed: false,
            duration_ms: started.elapsed().as_millis(),
            error: Some("unexpected return shape from zio/test/run-registered-tests".to_string()),
            error_code: Some("ZIO-E999".to_string()),
            category: Some("runtime-error".to_string()),
            line: None,
            col: None,
            hint: None,
        }];
    };

    let mut outcomes = Vec::new();
    if let Some(Value::Vector(results)) = map_get(&map, "results") {
        let per_case_ms = if results.is_empty() {
            0
        } else {
            suite_ms / (results.len() as u128)
        };
        for item in results.iter() {
            if let Value::Map(rmap) = item {
                let name = map_get(rmap, "name")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "<unnamed>".to_string());
                let passed = matches!(
                    map_get(rmap, "status"),
                    Some(Value::Keyword(k)) if k.as_str() == "pass"
                );
                let error = if passed {
                    None
                } else {
                    Some(
                        map_get(rmap, "error")
                            .map(format_error_value)
                            .unwrap_or_else(|| "test failed".to_string()),
                    )
                };
                outcomes.push(CaseOutcome {
                    file: file_label.clone(),
                    name,
                    passed,
                    duration_ms: per_case_ms,
                    error,
                    error_code: if passed {
                        None
                    } else {
                        Some("ZIO-E014".to_string())
                    },
                    category: if passed {
                        None
                    } else {
                        Some("test-failure".to_string())
                    },
                    line: None,
                    col: None,
                    hint: None,
                });
            }
        }
    }
    outcomes
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn print_json(
    outcomes: &[CaseOutcome],
    total: usize,
    passed: usize,
    failed: usize,
    duration_ms: u128,
) {
    let mut buf = String::new();
    buf.push_str(&format!(
        "{{\"total\":{total},\"passed\":{passed},\"failed\":{failed},\"duration_ms\":{duration_ms},\"results\":["
    ));
    for (idx, item) in outcomes.iter().enumerate() {
        if idx > 0 {
            buf.push(',');
        }
        let status = if item.passed { "pass" } else { "fail" };
        buf.push_str(&format!(
            "{{\"file\":{},\"name\":{},\"status\":\"{}\",\"duration_ms\":{}",
            json_string(&item.file),
            json_string(&item.name),
            status,
            item.duration_ms
        ));
        if let Some(code) = &item.error_code {
            buf.push_str(&format!(",\"code\":{}", json_string(code)));
        }
        if let Some(cat) = &item.category {
            buf.push_str(&format!(",\"category\":{}", json_string(cat)));
        }
        if let Some(err) = &item.error {
            buf.push_str(&format!(",\"error\":{}", json_string(err)));
        }
        if let (Some(line), Some(col)) = (item.line, item.col) {
            buf.push_str(&format!(",\"span\":{{\"line\":{line},\"col\":{col}}}"));
        }
        if let Some(hint) = &item.hint {
            buf.push_str(&format!(",\"hint\":{}", json_string(hint)));
        }
        buf.push('}');
    }
    buf.push_str("]}");
    println!("{buf}");
}

/// Entry point for `zio test`. Returns process exit code (`0` pass, `1` fail, `2` usage).
pub fn run_test(argv: &[String]) -> i32 {
    let wall_start = Instant::now();
    let parsed = match parse_test_args(argv) {
        Ok(Some(args)) => args,
        Ok(None) => return 0,
        Err(msg) => {
            eprintln!("Error: {msg}\n{TEST_USAGE}");
            return 2;
        }
    };

    let files = match collect_test_files(&parsed.paths) {
        Ok(f) => f,
        Err(msg) => {
            eprintln!("Error: {msg}");
            return 2;
        }
    };

    let default_jobs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let workers = parsed.jobs.unwrap_or(default_jobs).min(files.len().max(1));

    // Pre-allocate one slot per file so parallel execution still yields
    // deterministic sorted output order.
    let mut per_file: Vec<Option<Vec<CaseOutcome>>> = (0..files.len()).map(|_| None).collect();
    if workers <= 1 || files.len() <= 1 {
        for (idx, file) in files.iter().enumerate() {
            let outcomes = run_file(file, parsed.filter.as_deref(), &parsed.extra_roots);
            let any_failed = outcomes.iter().any(|o| !o.passed);
            per_file[idx] = Some(outcomes);
            if parsed.fail_fast && any_failed {
                break;
            }
        }
    } else {
        let next_idx = AtomicUsize::new(0);
        let aborted = AtomicBool::new(false);
        let slots: Vec<std::sync::Mutex<Option<Vec<CaseOutcome>>>> =
            (0..files.len()).map(|_| std::sync::Mutex::new(None)).collect();

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let files_ref = &files;
                let filter_ref = parsed.filter.as_deref();
                let roots_ref = &parsed.extra_roots;
                let next_ref = &next_idx;
                let abort_ref = &aborted;
                let slots_ref = &slots;
                let fail_fast = parsed.fail_fast;
                scope.spawn(move || {
                    loop {
                        if fail_fast && abort_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                        if idx >= files_ref.len() {
                            break;
                        }
                        let outcomes = run_file(&files_ref[idx], filter_ref, roots_ref);
                        if fail_fast && outcomes.iter().any(|o| !o.passed) {
                            abort_ref.store(true, Ordering::Relaxed);
                        }
                        if let Ok(mut guard) = slots_ref[idx].lock() {
                            *guard = Some(outcomes);
                        }
                    }
                });
            }
        });

        for (idx, slot) in slots.into_iter().enumerate() {
            per_file[idx] = slot.into_inner().ok().flatten();
        }
    }

    let mut all_outcomes = Vec::new();
    for outcomes in per_file.into_iter().flatten() {
        all_outcomes.extend(outcomes);
    }

    let total = all_outcomes.len();
    let passed = all_outcomes.iter().filter(|o| o.passed).count();
    let failed = total - passed;
    let total_ms = wall_start.elapsed().as_millis();

    if parsed.json {
        print_json(&all_outcomes, total, passed, failed, total_ms);
    } else {
        for item in &all_outcomes {
            if item.passed {
                println!("PASS {} :: {}", item.file, item.name);
            } else {
                match &item.error_code {
                    Some(code) => println!("FAIL [{code}] {} :: {}", item.file, item.name),
                    None => println!("FAIL {} :: {}", item.file, item.name),
                }
                if let Some(err) = &item.error {
                    println!("  {err}");
                }
                if let Some(hint) = &item.hint {
                    println!("  hint: {hint}");
                }
            }
        }
        let verdict = if failed == 0 { "ok" } else { "FAILED" };
        println!(
            "test result: {verdict}. {passed} passed; {failed} failed; {total} total ({total_ms}ms)"
        );
    }

    if failed == 0 { 0 } else { 1 }
}

/// Entry point for `zio check [--json] [--root DIR]... FILE...` (ADR-013).
/// Parses, compiles, and runs the declaration/typecheck pass without executing
/// module top-level effects, reporting structured diagnostics.
pub fn run_check(argv: &[String]) -> i32 {
    let mut files = Vec::new();
    let mut json = false;
    let mut extra_roots = Vec::new();

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" => {
                print!("{CHECK_USAGE}");
                return 0;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--root" => {
                let Some(val) = argv.get(i + 1) else {
                    eprintln!("Error: --root requires a directory path\n{CHECK_USAGE}");
                    return 2;
                };
                extra_roots.push(PathBuf::from(val));
                i += 2;
            }
            flag if flag.starts_with('-') => {
                eprintln!("Error: unknown option for `zio check`: {flag}\n{CHECK_USAGE}");
                return 2;
            }
            path => {
                files.push(PathBuf::from(path));
                i += 1;
            }
        }
    }

    if files.is_empty() {
        eprintln!("Error: `zio check` requires at least one file\n{CHECK_USAGE}");
        return 2;
    }

    let mut diagnostics_json: Vec<String> = Vec::new();
    let mut had_error = false;

    for file in &files {
        let label = file.display().to_string();
        let source = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                had_error = true;
                let err = EvalError::load_error(format!("failed to read {label}: {e}"));
                if json {
                    diagnostics_json.push(err.to_diagnostic_json(Some(&label)));
                } else {
                    eprintln!("error[{}]: {err}", err.diagnostic_code());
                }
                continue;
            }
        };

        let roots = match build_roots_for(file, &extra_roots) {
            Ok(r) => r,
            Err(msg) => {
                had_error = true;
                let err = EvalError::load_error(msg);
                if json {
                    diagnostics_json.push(err.to_diagnostic_json(Some(&label)));
                } else {
                    eprintln!("error[{}]: {err}", err.diagnostic_code());
                }
                continue;
            }
        };

        let ctx = match language_context(roots) {
            Ok(c) => c,
            Err(err) => {
                had_error = true;
                if json {
                    diagnostics_json.push(err.to_diagnostic_json(Some(&label)));
                } else {
                    eprintln!("error[{}]: {err}", err.diagnostic_code());
                }
                continue;
            }
        };

        if let Err(err) = bytecode::compile_source(&ctx, &label, &source) {
            had_error = true;
            if json {
                diagnostics_json.push(err.to_diagnostic_json(Some(&label)));
            } else {
                eprintln!("error[{}] ({label}): {err}", err.diagnostic_code());
                if let Some(hint) = err.diagnostic_hint() {
                    eprintln!("  hint: {hint}");
                }
            }
        }
    }

    if json {
        println!(
            "{{\"ok\":{},\"checked\":{},\"diagnostics\":[{}]}}",
            if had_error { "false" } else { "true" },
            files.len(),
            diagnostics_json.join(",")
        );
    } else if !had_error {
        println!("check ok: {} file(s) verified", files.len());
    }

    if had_error { 1 } else { 0 }
}
