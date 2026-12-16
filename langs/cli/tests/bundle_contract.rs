//! Bundle contracts: the built application runs away from any checkout
//! with a stripped environment, an image entry keeps its restored state,
//! and a damaged payload is refused with a named error instead of
//! running half a program.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zio-bundle-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Run an app with no zio/rustc on PATH and no ambient variables.
fn run_isolated(app: &Path, cwd: &Path) -> std::process::Output {
    Command::new(app)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .output()
        .expect("app runs")
}

#[test]
fn bundled_source_app_runs_without_a_checkout() {
    let work = scratch("source");
    let app = work.join("app");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .current_dir(workspace_root())
        .args([
            "build",
            "examples/toolchain/app.zio",
            "--target",
            "native",
            "-o",
        ])
        .arg(&app)
        .output()
        .expect("build runs");
    assert!(
        build.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = run_isolated(&app, &work);
    assert!(
        run.status.success(),
        "bundled app failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("49\n"), "static output missing: {stdout}");
    assert!(
        stdout.contains("50"),
        "dynamic eval output missing: {stdout}"
    );
}

#[test]
fn bundled_image_app_keeps_restored_state() {
    let work = scratch("image");
    let image = work.join("session.zioge");
    let app = work.join("img-app");
    let save = Command::new(env!("CARGO_BIN_EXE_zio"))
        .current_dir(workspace_root())
        .args([
            "image",
            "save",
            "examples/toolchain/image-session.zio",
            "-o",
        ])
        .arg(&image)
        .output()
        .expect("save runs");
    assert!(
        save.status.success(),
        "image save failed: {}",
        String::from_utf8_lossy(&save.stderr)
    );

    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .args(["build"])
        .arg(&image)
        .args(["--target", "native", "-o"])
        .arg(&app)
        .args(["--entry", "(call (get root-0 :bump))"])
        .output()
        .expect("build runs");
    assert!(
        build.status.success(),
        "image bundle build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = run_isolated(&app, &work);
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "1");
}

#[test]
fn damaged_payload_is_refused() {
    let work = scratch("corrupt");
    let app = work.join("app");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .current_dir(workspace_root())
        .args([
            "build",
            "examples/toolchain/app.zio",
            "--target",
            "native",
            "-o",
        ])
        .arg(&app)
        .output()
        .expect("build runs");
    assert!(build.status.success());

    // Flip one byte inside the payload region (footer is the last 36
    // bytes): the checksum must catch it before anything runs.
    let mut bytes = std::fs::read(&app).expect("app bytes");
    let len = bytes.len();
    let target = len - 36 - 8;
    bytes[target] ^= 0xff;
    std::fs::write(&app, &bytes).expect("write corrupted app");

    let run = run_isolated(&app, &work);
    assert!(!run.status.success(), "corrupt payload ran");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("checksum mismatch"),
        "corruption was not named: {stderr}"
    );
    assert!(
        !String::from_utf8_lossy(&run.stdout).contains("49"),
        "corrupt payload produced output"
    );
}

#[test]
fn browser_bundle_runs_through_the_wasm_engine() {
    let work = scratch("browser");
    let html = work.join("app.html");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .current_dir(workspace_root())
        .args([
            "build",
            "examples/toolchain/app.zio",
            "--target",
            "browser",
            "-o",
        ])
        .arg(&html)
        .output()
        .expect("build runs");
    assert!(
        build.status.success(),
        "browser build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let text = std::fs::read_to_string(&html).expect("html bytes");
    assert!(text.contains("PAYLOAD_B64"), "payload is embedded");
    assert!(text.contains("run_bundle"), "the wasm entry is the runner");

    // The browser automation host is not always reachable from a test
    // machine, so the contract runs the real engine the page loads:
    // the web-target glue plus the module bytes, then the same session
    // call the page makes.
    let wasm_dir = workspace_root().join("apps/site/public/wasm");
    if !wasm_dir.join("zio.js").is_file() || !wasm_dir.join("zio.wasm").is_file() {
        eprintln!(
            "skipping browser bundle contract: wasm engine not built (run just build-wasm)"
        );
        return;
    }
    let harness = Command::new("node")
        .current_dir(workspace_root())
        .arg("langs/cli/tests/browser-harness.mjs")
        .arg(wasm_dir.join("zio.js"))
        .arg(wasm_dir.join("zio.wasm"))
        .arg(&html)
        .output()
        .expect("node harness runs");
    let stdout = String::from_utf8_lossy(&harness.stdout);
    assert!(
        harness.status.success(),
        "browser bundle failed in the wasm engine:\n{stdout}\n{}",
        String::from_utf8_lossy(&harness.stderr)
    );
    assert!(
        stdout.contains("PASS browser bundle"),
        "unexpected harness output: {stdout}"
    );
}

/// WASI contracts need both the wasm32-wasip1 target and a real
/// runner; they skip with a reason when either is missing rather than
/// claiming unrun behavior.
fn wasi_ready() -> bool {
    let wasmtime = Command::new("wasmtime").arg("--version").output();
    if wasmtime.map(|o| !o.status.success()).unwrap_or(true) {
        eprintln!("skipping WASI contracts: no wasmtime on PATH");
        return false;
    }
    true
}

fn build_wasi(source: &Path, app: &Path, entry: Option<&str>) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
    command.current_dir(workspace_root()).args(["build"]);
    command.arg(source).args(["--target", "wasm-wasi", "-o"]);
    command.arg(app);
    if let Some(entry) = entry {
        command.args(["--entry", entry]);
    }
    command.output().expect("build runs")
}

#[test]
fn wasi_app_runs_on_a_real_runtime() {
    if !wasi_ready() {
        return;
    }
    let work = scratch("wasi-source");
    let app = work.join("app.wasm");
    let build = build_wasi(
        &workspace_root().join("examples/toolchain/app.zio"),
        &app,
        None,
    );
    assert!(
        build.status.success(),
        "wasi build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new("wasmtime")
        .current_dir(&work)
        .arg("run")
        .arg(&app)
        .output()
        .expect("wasmtime runs");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "wasmtime failed: {stdout}");
    assert!(stdout.contains("49\n"), "static output missing: {stdout}");
    assert!(stdout.contains("50"), "dynamic eval missing: {stdout}");
}

#[test]
fn wasi_image_entry_keeps_restored_state() {
    if !wasi_ready() {
        return;
    }
    let work = scratch("wasi-image");
    let image = work.join("session.zioge");
    let save = Command::new(env!("CARGO_BIN_EXE_zio"))
        .current_dir(workspace_root())
        .args([
            "image",
            "save",
            "examples/toolchain/image-session.zio",
            "-o",
        ])
        .arg(&image)
        .output()
        .expect("save runs");
    assert!(save.status.success());
    let app = work.join("img.wasm");
    let build = build_wasi(&image, &app, Some("(call (get root-0 :bump))"));
    assert!(
        build.status.success(),
        "wasi image build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new("wasmtime")
        .current_dir(&work)
        .arg("run")
        .arg(&app)
        .output()
        .expect("wasmtime runs");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "1");
}

#[test]
fn wasi_file_access_needs_preopen_and_grant() {
    if !wasi_ready() {
        return;
    }
    let work = scratch("wasi-grant");
    let granted = work.join("granted");
    std::fs::create_dir_all(&granted).expect("granted dir");
    std::fs::write(granted.join("resource.txt"), "granted payload").expect("resource");
    let source = work.join("reads-file.zio");
    let resource = granted.join("resource.txt");
    std::fs::write(
        &source,
        format!("(println (slurp {:?}))\n", resource.display().to_string()),
    )
    .expect("source");
    let app = work.join("file.wasm");
    let build = build_wasi(&source, &app, None);
    assert!(
        build.status.success(),
        "wasi build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let bare = Command::new("wasmtime")
        .current_dir(&work)
        .args(["run", "--dir"])
        .arg(&granted)
        .arg(&app)
        .output()
        .expect("wasmtime runs");
    let stderr = String::from_utf8_lossy(&bare.stderr);
    assert!(
        stderr.contains("outside every granted root"),
        "a preopen without a grant was not refused: {stderr}"
    );

    let granted_run = Command::new("wasmtime")
        .current_dir(&work)
        .args(["run", "--dir"])
        .arg(&granted)
        .arg(&app)
        .arg("--grant")
        .arg(&granted)
        .output()
        .expect("wasmtime runs");
    assert!(granted_run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&granted_run.stdout).trim(),
        "granted payload"
    );
}

fn build_wasi_template() -> PathBuf {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .current_dir(workspace_root())
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "zio-wasi",
            "--target",
            "wasm32-wasip1",
        ])
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "building the WASI runtime template failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    workspace_root().join("target/wasm32-wasip1/release/zio-wasi.wasm")
}

fn test_leb_u32(bytes: &[u8], pos: &mut usize) -> u32 {
    let mut value = 0u32;
    let mut shift = 0;
    loop {
        let byte = bytes[*pos];
        *pos += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

fn test_sleb_i32(bytes: &[u8], pos: &mut usize) -> i32 {
    let mut value = 0i32;
    let mut shift = 0;
    loop {
        let byte = bytes[*pos];
        *pos += 1;
        value |= i32::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            if shift < 32 && byte & 0x40 != 0 {
                value |= -1 << shift;
            }
            return value;
        }
    }
}

/// Parse a built .wasm and return the injected payload segment, checking
/// that every section is well formed, the memory covers the payload, and
/// the payload slot points at the segment.
fn wasi_injected_payload(wasm: &[u8]) -> &[u8] {
    const SLOT: &[u8] = b"ZIOPAYLD";
    assert!(
        wasm.len() >= 8 && &wasm[..8] == b"\0asm\x01\0\0\0",
        "not a wasm module"
    );
    let mut sections = Vec::new();
    let mut pos = 8;
    while pos < wasm.len() {
        let id = wasm[pos];
        pos += 1;
        let size = test_leb_u32(wasm, &mut pos) as usize;
        let end = pos + size;
        assert!(end <= wasm.len(), "section {id} out of bounds");
        sections.push((id, &wasm[pos..end]));
        pos = end;
    }
    let memory = sections
        .iter()
        .find(|(id, _)| *id == 5)
        .map(|(_, content)| *content)
        .expect("memory section");
    let mut mem = 0;
    assert_eq!(test_leb_u32(memory, &mut mem), 1);
    let flags = test_leb_u32(memory, &mut mem);
    let min_pages = test_leb_u32(memory, &mut mem);
    if flags & 1 != 0 {
        let _ = test_leb_u32(memory, &mut mem);
    }
    assert_eq!(mem, memory.len(), "trailing memory section bytes");
    let data = sections
        .iter()
        .find(|(id, _)| *id == 11)
        .map(|(_, content)| *content)
        .expect("data section");
    let mut cursor = 0;
    let count = test_leb_u32(data, &mut cursor);
    let mut segments = Vec::new();
    for _ in 0..count {
        let flags = test_leb_u32(data, &mut cursor);
        assert_eq!(flags, 0, "unexpected data segment flags");
        assert_eq!(data[cursor], 0x41);
        cursor += 1;
        let offset = i64::from(test_sleb_i32(data, &mut cursor));
        assert_eq!(data[cursor], 0x0b);
        cursor += 1;
        let len = test_leb_u32(data, &mut cursor) as usize;
        let end = cursor + len;
        assert!(end <= data.len(), "data segment out of bounds");
        segments.push((offset, &data[cursor..end]));
        cursor = end;
    }
    assert_eq!(cursor, data.len(), "trailing data section bytes");
    let (offset, len, checksum) = segments
        .iter()
        .find_map(|(_, bytes)| {
            let at = bytes
                .windows(SLOT.len())
                .position(|window| window == SLOT)?;
            let meta = &bytes[at + 8..at + 24];
            let offset = i32::from_le_bytes(meta[..4].try_into().unwrap()) as i64;
            let len = u32::from_le_bytes(meta[4..8].try_into().unwrap()) as usize;
            let checksum = u64::from_le_bytes(meta[8..16].try_into().unwrap());
            Some((offset, len, checksum))
        })
        .expect("payload slot was not patched");
    assert!(
        u64::from(min_pages) * 65536 >= (offset + len as i64) as u64,
        "runtime memory does not cover the injected payload"
    );
    let injected = segments
        .iter()
        .find(|(segment_offset, bytes)| *segment_offset == offset && bytes.len() == len)
        .map(|(_, bytes)| *bytes)
        .expect("injected payload data segment");
    assert_eq!(
        zio_core::bundle::fnv1a(injected),
        checksum,
        "payload slot checksum does not match the injected segment"
    );
    injected
}

/// Run a WASI app with whichever runner is available: wasmtime when
/// installed (the release contract runner), otherwise Node's
/// `node:wasi` preview1 support. Returns None when neither exists.
fn run_wasi(app: &Path, cwd: &Path) -> Option<std::process::Output> {
    let has_wasmtime = Command::new("wasmtime")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if has_wasmtime {
        return Some(
            Command::new("wasmtime")
                .current_dir(cwd)
                .arg("run")
                .arg(app)
                .output()
                .expect("wasmtime runs"),
        );
    }
    let has_node = Command::new("node")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if has_node {
        const SCRIPT: &str = r#"import { WASI } from 'node:wasi';
import { readFile } from 'node:fs/promises';
const app = process.argv[1];
const wasi = new WASI({ version: 'preview1', args: ['app'] });
const module = await WebAssembly.compile(await readFile(app));
const instance = await WebAssembly.instantiate(module, { wasi_snapshot_preview1: wasi.wasiImport });
wasi.start(instance);
"#;
        return Some(
            Command::new("node")
                .current_dir(cwd)
                .args(["--input-type=module", "-e", SCRIPT])
                .arg(app)
                .output()
                .expect("node runs"),
        );
    }
    None
}

#[test]
fn installed_wasi_build_needs_no_checkout_or_cargo() {
    let work = scratch("wasi-installed");
    let tree = work.join("tree");
    let bin_dir = tree.join("bin");
    let resource_dir = tree.join("share/zio/wasi");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    std::fs::create_dir_all(&resource_dir).expect("resource dir");
    let exe_name = if cfg!(windows) { "zio.exe" } else { "zio" };
    let installed = bin_dir.join(exe_name);
    std::fs::copy(env!("CARGO_BIN_EXE_zio"), &installed).expect("copy zio");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&installed).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&installed, permissions).expect("chmod zio");
    }
    let template = build_wasi_template();
    std::fs::copy(&template, resource_dir.join("zio-wasi-template.wasm"))
        .expect("copy wasi template");

    let source = work.join("hello.zio");
    std::fs::write(&source, "(println (inc 41))\n").expect("write source");
    let app = work.join("app.wasm");
    let empty_bin = work.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).expect("empty bin");
    let build = Command::new(&installed)
        .current_dir(&work)
        .env_clear()
        .env("PATH", &empty_bin)
        .env("CARGO", work.join("no-cargo"))
        .args(["build"])
        .arg(&source)
        .args(["--target", "wasm-wasi", "-o"])
        .arg(&app)
        .output()
        .expect("installed zio runs");
    assert!(
        build.status.success(),
        "installed wasi build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let wasm = std::fs::read(&app).expect("built wasm");
    let payload = wasi_injected_payload(&wasm);
    let payload_text = std::str::from_utf8(payload).expect("payload is UTF-8");
    assert!(
        payload_text.contains("(println (inc 41))"),
        "injected payload lost the source: {payload_text}"
    );
    let root = workspace_root();
    let root_text = root.to_string_lossy();
    assert!(
        !wasm
            .windows(root_text.len())
            .any(|window| window == root_text.as_bytes()),
        "built wasm leaked the checkout path"
    );

    match run_wasi(&app, &work) {
        Some(run) => {
            assert!(
                run.status.success(),
                "wasi runner failed: {}",
                String::from_utf8_lossy(&run.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&run.stdout).trim(),
                "42",
                "unexpected wasi output"
            );
        }
        None => eprintln!("skipping wasi execution: neither wasmtime nor node on PATH"),
    }
}

#[test]
fn wasi_payload_survives_heap_allocations() {
    let work = scratch("wasi-large-payload");
    let fill = "x".repeat(16_000);
    let source = work.join("large.zio");
    std::fs::write(
        &source,
        format!(
            ";; {fill}\n(def xs (map (fn (i) i) (range 20000)))\n(println (length xs))\n(println 42)\n"
        ),
    )
    .expect("write source");
    let app = work.join("large.wasm");
    let build = build_wasi(&source, &app, None);
    assert!(
        build.status.success(),
        "large wasi build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let wasm = std::fs::read(&app).expect("built wasm");
    let payload = wasi_injected_payload(&wasm);
    assert!(
        payload.len() > 16_000,
        "payload too small: {}",
        payload.len()
    );
    match run_wasi(&app, &work) {
        Some(run) => {
            assert!(
                run.status.success(),
                "large wasi run failed: {}",
                String::from_utf8_lossy(&run.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&run.stdout).trim(),
                "20000\n42",
                "unexpected large wasi output"
            );
        }
        None => eprintln!("skipping wasi execution: neither wasmtime nor node on PATH"),
    }
}

#[test]
fn browser_only_dependencies_cannot_become_wasi_apps() {
    let work = scratch("wasi-refuse");
    let source = work.join("js-app.zio");
    std::fs::write(&source, "(println (js/eval \"1+1\"))\n").expect("write source");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .args(["build"])
        .arg(&source)
        .args(["--target", "wasm-wasi", "-o"])
        .arg(work.join("app.wasm"))
        .output()
        .expect("build runs");
    assert!(!build.status.success(), "a browser-only app was accepted");
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(
        stderr.contains("browser-only"),
        "the refusal did not name the dependency: {stderr}"
    );
    assert!(
        !work.join("app.wasm").exists(),
        "a refused build left an app"
    );
}

#[test]
fn missing_and_duplicate_modules_refuse_the_build() {
    let work = scratch("closure");
    let source = work.join("needs.zio");
    std::fs::write(&source, "(require [absent :refer [thing]])\n").expect("write source");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .args(["build"])
        .arg(&source)
        .args(["--target", "native", "-o"])
        .arg(work.join("app"))
        .output()
        .expect("build runs");
    assert!(!build.status.success(), "build accepted a missing module");
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(
        stderr.contains("does not declare"),
        "missing dependency was not named: {stderr}"
    );
    assert!(!work.join("app").exists(), "a refused build left an app");

    let module = work.join("module.zio");
    std::fs::write(
        &module,
        "(module demo/util (export [thing]))\n(defun thing () 42)\n",
    )
    .expect("write module");
    std::fs::write(&source, "(require [demo/util :refer [thing]])\n(thing)\n")
        .expect("write source with a declared dependency");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("build")
        .arg(&source)
        .args([
            "--module",
            &format!("demo/util={}", module.display()),
            "--module",
            &format!("demo/util={}", module.display()),
            "--target",
            "native",
            "-o",
        ])
        .arg(work.join("app"))
        .output()
        .expect("build runs");
    assert!(
        !build.status.success(),
        "build accepted two aliases of one module"
    );
    assert!(String::from_utf8_lossy(&build.stderr).contains("duplicate bundled module"));
    assert!(!work.join("app").exists(), "a refused build left an app");
}

/// The retired flat require spelling and a require carrying extra
/// arguments are refused by the build itself: the dependency scan
/// accepts exactly the one-spec shape the runtime installs, so a build
/// never produces an artifact the runtime would refuse. Neither
/// refusal leaves an app behind.
#[test]
fn a_flat_or_overloaded_require_refuses_the_build() {
    let work = scratch("require-shape");
    let source = work.join("app.zio");
    let app = work.join("app");

    // The flat spelling: the spec is the vector, never a bare name.
    std::fs::write(&source, "(require demo/util :as u)\n").expect("write flat require");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("build")
        .arg(&source)
        .args(["--target", "native", "-o"])
        .arg(&app)
        .output()
        .expect("build runs");
    assert!(
        !build.status.success(),
        "build accepted the flat require form"
    );
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(
        stderr.contains("the flat module-name form is retired"),
        "the flat require form was not named: {stderr}"
    );
    assert!(!app.exists(), "a refused build left an app");

    // One spec per require: extra arguments are refused by name.
    std::fs::write(&source, "(require [demo/util :as u] extra)\n")
        .expect("write overloaded require");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("build")
        .arg(&source)
        .args(["--target", "native", "-o"])
        .arg(&app)
        .output()
        .expect("build runs");
    assert!(
        !build.status.success(),
        "build accepted a require with extra arguments"
    );
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(
        stderr.contains("extra arguments are refused"),
        "the extra arguments were not named: {stderr}"
    );
    assert!(!app.exists(), "a refused build left an app");
}

#[test]
fn compiled_recovery_app_runs_without_a_checkout() {
    let work = scratch("compiled-recovery");
    let source = work.join("recovery.zio");
    let module = work.join("recovery.zioc");
    let app = work.join("app");
    std::fs::write(
        &source,
        "(restart-case (with-handlers ((oops (fn (c) (invoke-restart 'fallback 42)))) (unwind-protect (error! 'oops) (println \"cleanup\"))) (fallback [v] v))",
    )
    .expect("write source");
    let compile = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("compile")
        .arg(&source)
        .arg("-o")
        .arg(&module)
        .output()
        .expect("compiler runs");
    assert!(
        compile.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("build")
        .arg(&module)
        .args(["--target", "native", "-o"])
        .arg(&app)
        .output()
        .expect("bundle build runs");
    assert!(
        build.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    std::fs::remove_file(&source).expect("remove source");
    std::fs::remove_file(&module).expect("remove module");
    let run = run_isolated(&app, &work);
    assert!(
        run.status.success(),
        "compiled application failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "cleanup\n42\n");
    std::fs::remove_dir_all(work).expect("remove application");
}

/// Build provenance travels with the artifact: a bundle that cannot say
/// which build produced it cannot be traced back to a source ref, and a
/// stamped field the build could not determine must read as the `dev`
/// placeholder rather than a made-up value.
#[test]
fn a_built_app_carries_its_build_provenance() {
    let work = scratch("provenance");
    let app = work.join("app");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .current_dir(workspace_root())
        .args([
            "build",
            "examples/toolchain/app.zio",
            "--target",
            "native",
            "-o",
        ])
        .arg(&app)
        .output()
        .expect("build runs");
    assert!(
        build.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let bytes = std::fs::read(&app).expect("read the built app");
    let payload = zio_core::bundle::read_payload(&bytes)
        .expect("read the payload")
        .expect("the app carries a payload");
    let decoded = zio_core::bundle::Bundle::decode(&payload).expect("decode the payload");
    let stamp = decoded.build.expect("the payload carries its provenance");

    assert_eq!(
        stamp.version,
        env!("CARGO_PKG_VERSION"),
        "the stamp states the workspace version"
    );
    assert!(
        stamp.commit == "dev" || zio_core::build::is_commit_hash(&stamp.commit),
        "the commit is a hash or the placeholder, never something else: {}",
        stamp.commit
    );
    assert!(
        stamp.build_time == "dev" || is_iso8601(&stamp.build_time),
        "the build time is ISO-8601 or the placeholder: {}",
        stamp.build_time
    );
    assert!(!stamp.target.is_empty(), "the stamp states its target");
}

/// The reproducible-build convention: with `SOURCE_DATE_EPOCH` fixed,
/// two builds of the same tree agree on their build time.
#[test]
fn source_date_epoch_pins_the_built_payload() {
    let work = scratch("provenance-epoch");
    let mut stamps = Vec::new();
    for index in 0..2 {
        let app = work.join(format!("app{index}"));
        let build = Command::new(env!("CARGO_BIN_EXE_zio"))
            .current_dir(workspace_root())
            .env("SOURCE_DATE_EPOCH", "1794900600")
            .args([
                "build",
                "examples/toolchain/app.zio",
                "--target",
                "native",
                "-o",
            ])
            .arg(&app)
            .output()
            .expect("build runs");
        assert!(
            build.status.success(),
            "build failed: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let bytes = std::fs::read(&app).expect("read the built app");
        let payload = zio_core::bundle::read_payload(&bytes)
            .expect("read the payload")
            .expect("the app carries a payload");
        let decoded = zio_core::bundle::Bundle::decode(&payload).expect("decode the payload");
        stamps.push(
            decoded
                .build
                .expect("the payload carries its provenance")
                .build_time,
        );
    }
    assert_eq!(
        stamps[0], stamps[1],
        "a fixed epoch gives two builds the same build time"
    );
    assert_eq!(stamps[0], "2026-11-17T07:30:00Z");
}

/// Whether a timestamp is the ISO-8601 UTC shape this campaign uses.
fn is_iso8601(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'Z'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[11..13].iter().all(u8::is_ascii_digit)
        && bytes[14..16].iter().all(u8::is_ascii_digit)
        && bytes[17..19].iter().all(u8::is_ascii_digit)
}

/// A payload with one source entry and the named modules, encoded the
/// way `zio build` writes it.
fn module_payload(entry: &str, modules: &[(&str, &str)]) -> String {
    zio_core::bundle::Bundle {
        format: "zio-bundle".to_string(),
        version: zio_core::bundle::BUNDLE_VERSION,
        entry: zio_core::bundle::EntrySpec::Source {
            name: "app.zio".to_string(),
            text: entry.to_string(),
        },
        modules: modules
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect(),
        packages: None,
        build: None,
    }
    .encode()
    .expect("payload encodes")
}

/// `zio build --module` with headered module source units: each module
/// keeps its own identity and imports, so the entry's `require` and the
/// module's own `require` both resolve inside the payload.
#[test]
fn a_module_bundle_runs_with_its_own_imports() {
    let work = scratch("module-bundle");
    let mods = work.join("mods");
    std::fs::create_dir_all(&mods).expect("modules dir");
    std::fs::write(
        mods.join("util.zio"),
        "(module demo/util (export [twice]))\n(defun twice (x) (* 2 x))\n",
    )
    .expect("util module");
    std::fs::write(
        mods.join("app.zio"),
        "(module demo/app (require [demo/util :refer [twice]]) (export [run]))\n\
         (defun run () (twice 21))\n",
    )
    .expect("app module");
    let entry = work.join("main.zio");
    std::fs::write(
        &entry,
        "(require [demo/app :refer [run]])\n(println (run))\n",
    )
    .expect("entry");
    let app = work.join("app");
    let build = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("build")
        .arg(&entry)
        .args([
            "--module",
            &format!("demo/app={}", mods.join("app.zio").display()),
            "--module",
            &format!("demo/util={}", mods.join("util.zio").display()),
            "--target",
            "native",
            "-o",
        ])
        .arg(&app)
        .output()
        .expect("build runs");
    assert!(
        build.status.success(),
        "module bundle build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = run_isolated(&app, &work);
    assert!(
        run.status.success(),
        "module bundle failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "42\n");
}

/// The IO library delivered as its own module source unit: its
/// whole-file helper reaches the host's FS face with the authority the
/// runtime armed (`host_files`), not the module-name map.
#[test]
fn a_headered_io_library_writes_through_the_host_face() {
    use zio_core::io::IoHost;

    let host = std::sync::Arc::new(zio_core::io::BufferIoHost::new());
    let payload = module_payload(
        "(require [zio/io :refer [write-text]])\n(write-text \"out.txt\" \"hello\")\n",
        &[("zio.io", include_str!("../../../libs/zio/io.zio"))],
    );
    zio_core::bundle::run_payload_with(host.clone(), &payload, true).expect("bundle runs");
    assert_eq!(host.read_file("out.txt").expect("host read"), "hello");
}

/// A second module form is not a module source unit: the library's own
/// header is the only one, so wrapping the headered file in another
/// module form is refused before any body runs.
#[test]
fn a_wrapped_io_library_is_refused() {
    use zio_core::io::IoHost;

    let host = std::sync::Arc::new(zio_core::io::BufferIoHost::new());
    let wrapped = format!(
        "(module zio/io (edition 1)\n{}\n)",
        include_str!("../../../libs/zio/io.zio")
    );
    let payload = module_payload(
        "(require [zio/io :refer [write-text]])\n(write-text \"out.txt\" \"wrapped\")\n",
        &[("zio.io", &wrapped)],
    );
    let error = zio_core::bundle::run_payload_with(host.clone(), &payload, true)
        .expect_err("a wrapped module form must be refused");
    let text = format!("{error}");
    assert!(
        text.to_lowercase().contains("module"),
        "the refusal must name the module surface: {text}"
    );
    assert!(
        host.read_file("out.txt").is_err(),
        "no body may run before the refusal: {text}"
    );
}

/// The payload's module set is closed: a `require` of an undeclared
/// name is refused even when the host grants real files, so a granted
/// path can never add a module to a bundle.
#[test]
fn an_undeclared_module_is_refused_even_with_host_files() {
    use zio_core::io::IoHost;

    let host = std::sync::Arc::new(zio_core::io::BufferIoHost::new());
    host.write_file("demo/extra.zio", "(def x 1)\n")
        .expect("seed host file");
    let payload = module_payload(
        "(require [demo/app :refer [y]])\n(y)\n",
        &[(
            "demo.app",
            "(module demo/app (require [demo/extra :refer [x]]) (export [y]))\n(defun y () x)\n",
        )],
    );
    let error = zio_core::bundle::run_payload_with(host, &payload, true)
        .expect_err("an undeclared module must not load");
    assert!(
        error.to_string().contains("demo.extra"),
        "the refusal did not name the module: {error}"
    );
}

/// A bundled module's bindings stay in its own env: the entry cannot
/// call an export as a bare name without requiring it.
#[test]
fn a_bundled_module_does_not_define_names_in_the_entry_env() {
    let payload = module_payload(
        "(println (twice 21))\n",
        &[(
            "demo.util",
            "(module demo/util (export [twice]))\n(defun twice (x) (* 2 x))\n",
        )],
    );
    let host = std::sync::Arc::new(zio_core::io::BufferIoHost::new());
    let error = zio_core::bundle::run_payload_with(host, &payload, false)
        .expect_err("a bare module export must stay unbound");
    assert!(
        error.to_string().contains("twice"),
        "the refusal did not name the symbol: {error}"
    );
}
