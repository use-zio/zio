//! Zio ESP32-C3 firmware: boot the language core on the device and
//! execute one deterministic precompiled program on the VM.
//!
//! Every platform runs the SAME VM. This firmware does not read source,
//! macro-expand or interpret: `build.rs` compiles the shared fixture
//! (`fixture.zio`) on the host with the full compiler and writes
//! canonical wire JSON to `OUT_DIR`; the firmware embeds that JSON and
//! runs it through `deserialize_module` + `execute_module` — the same
//! bytecode path the host CLI and the WASM engine use.
//!
//! The app is the *only* place the embedded core meets the outside
//! world. It owns the three things the core cannot own for itself:
//!
//! - the boot marker, so a log reader can tell "the firmware started"
//!   from "the firmware produced a result";
//! - the execution budgets (fuel, depth), because the firmware runs
//!   bytecode it did not write — the same discipline the host CLI
//!   applies;
//! - the stdout path. `zio-core`'s `StdIoHost` writes through `std::io`
//!   to file descriptor 1; `esp-idf-sys` binds the C standard streams
//!   back to the POSIX descriptors at startup (`restore_posix_stdio_fds`
//!   runs from the `app_main` glue), so the UART console receives the
//!   VM's own output without a host-only adapter. The context carries
//!   stdout authority only — no ambient file/process/network grants.
//!
//! The shared fixture (`fixture.zio`, next to `build.rs`) exercises a
//! host-time macro expansion, a run-time effect with `resume`, and
//! plain arithmetic. The acceptance criterion is the literal output
//! `3`, two `:macro-ok` lines, `42`, then the nil result and ok marker.
//!
//! Runtime source evaluation and the compiler remain a *profile*
//! capability, not a platform dialect: the compact device context does
//! not assemble them (see `run_program`), but the bytecode it executes
//! is identical to what the full host profile executes.

use zio_core::io::{IoHost, StdIoHost};

use zio_core::builtins;
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::env::Env;
use zio_core::gc::Gc;

/// The canonical wire JSON of the shared fixture, compiled on the host
/// by `build.rs` (see its `compile_fixture_module`).
const MODULE_WIRE: &str = include_str!(concat!(env!("OUT_DIR"), "/esp_app_module.json"));

/// The firmware's whole I/O authority: console stdout, nothing else.
/// `print`/`println` delegate to `StdIoHost` (fd 1 → UART via the
/// esp-idf-svc stdio glue); every non-console face — stdin reads,
/// path resolution, file read/write/exists — is refused by name, and
/// the remaining `IoHost` methods deny through their default
/// implementations. Without this wrapper the default context would
/// silently carry an unrestricted `StdIoHost`.
struct StdoutOnlyIoHost;

impl IoHost for StdoutOnlyIoHost {
    fn print(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        StdIoHost.print(msg)
    }
    fn println(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        StdIoHost.println(msg)
    }
    fn read_line(&self) -> Result<String, zio_core::error::EvalError> {
        Err(zio_core::error::EvalError::custom(
            "firmware grants console stdout only: stdin reads are refused",
        ))
    }
    fn current_dir(&self) -> Result<String, zio_core::error::EvalError> {
        Err(zio_core::error::EvalError::custom(
            "firmware grants console stdout only: path resolution is refused",
        ))
    }
    fn read_file(&self, _path: &str) -> Result<String, zio_core::error::EvalError> {
        Err(zio_core::error::EvalError::custom(
            "firmware grants console stdout only: file reads are refused",
        ))
    }
    fn write_file(&self, _path: &str, _data: &str) -> Result<(), zio_core::error::EvalError> {
        Err(zio_core::error::EvalError::custom(
            "firmware grants console stdout only: file writes are refused",
        ))
    }
    fn file_exists(&self, _path: &str) -> Result<bool, zio_core::error::EvalError> {
        Err(zio_core::error::EvalError::custom(
            "firmware grants console stdout only: file inspection is refused",
        ))
    }
}

/// Fuel ceiling for the executed module. The fixture is a few dozen VM
/// instructions. The ceiling is generous but finite, so a defect cannot
/// spin the device forever.
const STEP_CEILING: u64 = 200_000;

/// Recursion-depth ceiling. ESP32-C3 has no PSRAM and the ESP-IDF
/// newlib has no `mmap`, so the VM takes the explicit-depth path
/// (ADR-076 decision 2) instead of growing the stack onto fresh
/// segments. A finite ceiling is what keeps a runaway program from
/// exhausting the 400 KiB of on-chip SRAM.
const DEPTH_CEILING: u64 = 2_000;

/// The VM gets its own FreeRTOS task with a larger stack than the
/// ESP-IDF main task. 32 KiB is the *currently configured* worker stack
/// (an earlier round measured the default 3,584-byte main-task stack as
/// insufficient for the then-used AST evaluator); it is a configuration
/// value, not a measured VM minimum. The worker isolates stack cost and
/// leaves the main task alive for the serial console.
const EVAL_STACK_BYTES: usize = 32 * 1024;

fn main() {
    // ESP-IDF's Rust runtime patches must be linked into the final
    // image. `esp-idf-sys`'s `app_main` shim calls this before the Rust
    // `main`; keeping the call here also makes the dependency explicit.
    esp_idf_svc::sys::link_patches();

    // The boot marker goes out before anything else: if the log shows
    // the marker but no result, the failure is in the VM run; if the
    // marker is missing, the failure is before the core ran at all.
    println!("ZIO-ESP32 boot");

    let worker = std::thread::Builder::new()
        .stack_size(EVAL_STACK_BYTES)
        .spawn(run_program)
        .expect("ZIO-ESP32: VM task");
    if worker.join().is_err() {
        eprintln!("ZIO-ESP32 VM task panicked");
    }

    // `app_main` must not return into the C runtime on this ESP-IDF
    // build (the Rust `main` exit path trips a FreeRTOS queue assertion).
    // The firmware is a fixed demo: it keeps the task alive after the
    // one-shot execution instead of exiting the process.
    loop {
        unsafe {
            esp_idf_svc::sys::vTaskDelay(60_000);
        }
    }
}

fn run_program() {
    // The compact embedded context: core builtins + the firmware's
    // stdout-only IoHost (see `StdoutOnlyIoHost` — `EvalContext::new`
    // would install an unrestricted `StdIoHost`). It deliberately does
    // NOT build the full CLI context — `language_context` loads the
    // stdlib and the self-hosted compiler, whose token/reader buffers
    // do not fit in the ESP32-C3's ~200 KiB general heap. That is a
    // profile choice, not a second VM: the module executed below is
    // ordinary bytecode, and its `global-call` instructions resolve
    // `println`/`+` against these builtins exactly as they would in
    // the full host profile.
    let env = Gc::new(Env::new(None));
    builtins::setup_env(&env);
    let ctx = EvalContext::with_io(env, std::sync::Arc::new(StdoutOnlyIoHost));

    // Budgets: the firmware is a host for code it did not write, so it
    // arms the same fuel and depth ceilings the CLI arms.
    ctx.set_step_ceiling(STEP_CEILING);
    ctx.set_depth_ceiling(DEPTH_CEILING);

    let module = match bytecode::deserialize_module(MODULE_WIRE) {
        Ok(module) => module,
        Err(err) => {
            eprintln!("ZIO-ESP32 wire deserialize failed: {err}");
            return;
        }
    };
    match bytecode::execute_module(&ctx, &module) {
        Ok(value) => {
            // The executed value is the result of the module's last
            // form. The fixture prints its lines and returns nil; both
            // facts are reported so the log carries the output, the
            // value and the ok marker.
            println!("ZIO-ESP32 result: {value}");
            println!("ZIO-ESP32 ok");
        }
        Err(err) => {
            eprintln!("ZIO-ESP32 VM execution failed: {err}");
        }
    }
}
