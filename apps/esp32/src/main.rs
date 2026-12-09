//! Zio ESP32-C3 firmware: boot the language core on the device and
//! evaluate one deterministic program.
//!
//! The app is the *only* place the embedded core meets the outside
//! world. It owns the three things the core cannot own for itself:
//!
//! - the boot marker, so a log reader can tell "the firmware started"
//!   from "the firmware produced a result";
//! - the evaluation budgets (fuel, depth), because the firmware runs
//!   code it did not write — the same discipline the host CLI applies;
//! - the stdout path. `zio-core`'s `StdIoHost` writes through `std::io`
//!   to file descriptor 1; `esp-idf-sys` binds the C standard streams
//!   back to the POSIX descriptors at startup (`restore_posix_stdio_fds`
//!   runs from the `app_main` glue), so the UART console receives the
//!   evaluator's own output without a host-only adapter.
//!
//! The program under evaluation is fixed and deterministic:
//! `(println (+ 1 2))` must print `3`.

use zio_core::builtins;
use zio_core::context::EvalContext;
use zio_core::env::Env;
use zio_core::gc::Gc;

/// The one program this firmware evaluates. Deterministic on purpose:
/// the acceptance criterion is the literal output `3`.
const PROGRAM: &str = "(println (+ 1 2))";

/// Fuel ceiling for the evaluated program. The program is a single
/// `println` of a `+` — a few hundred nodes. The ceiling is generous
/// but finite, so a defect in the embedded compiler cannot spin the
/// device forever.
const STEP_CEILING: u64 = 200_000;

/// Recursion-depth ceiling. ESP32-C3 has no PSRAM and the ESP-IDF
/// newlib has no `mmap`, so the evaluator takes the explicit-depth
/// path (ADR-076 decision 2) instead of growing the stack onto fresh
/// segments. A finite ceiling is what keeps a runaway program from
/// exhausting the 400 KiB of on-chip SRAM.
const DEPTH_CEILING: u64 = 2_000;

/// The evaluator gets its own FreeRTOS task with a larger stack than
/// the ESP-IDF main task. The main task's default stack is too small
/// for the AST evaluator's deepest frame; the worker isolates that
/// cost and leaves the main task alive for the serial console.
const EVAL_STACK_BYTES: usize = 32 * 1024;

fn main() {
    // ESP-IDF's Rust runtime patches must be linked into the final
    // image. `esp-idf-sys`'s `app_main` shim calls this before the Rust
    // `main`; keeping the call here also makes the dependency explicit.
    esp_idf_svc::sys::link_patches();

    // The boot marker goes out before anything else: if the log shows
    // the marker but no result, the failure is in the evaluator; if the
    // marker is missing, the failure is before the core ran at all.
    println!("ZIO-ESP32 boot");

    let worker = std::thread::Builder::new()
        .stack_size(EVAL_STACK_BYTES)
        .spawn(run_program)
        .expect("ZIO-ESP32: evaluator task");
    if worker.join().is_err() {
        eprintln!("ZIO-ESP32 evaluator task panicked");
    }

    // `app_main` must not return into the C runtime on this ESP-IDF
    // build (the Rust `main` exit path trips a FreeRTOS queue assertion).
    // The firmware is a fixed demo: it keeps the task alive after the
    // one-shot evaluation instead of exiting the process.
    loop {
        unsafe {
            esp_idf_svc::sys::vTaskDelay(60_000);
        }
    }
}

fn run_program() {
    // The compact embedded context: core builtins + the default stdout
    // face. It deliberately does NOT build the full CLI context —
    // `language_context` loads the stdlib and the self-hosted compiler,
    // whose token/reader buffers do not fit in the ESP32-C3's ~200 KiB
    // general heap. This is the ADR-076 decision-2 minimal profile:
    // evaluate a fixed program with the AST core, no module filesystem,
    // no self-build.
    let env = Gc::new(Env::new(None));
    builtins::setup_env(&env);
    let ctx = EvalContext::new(env);

    // Budgets: the firmware is a host for code it did not write, so it
    // arms the same fuel and depth ceilings the CLI arms.
    ctx.set_step_ceiling(STEP_CEILING);
    ctx.set_depth_ceiling(DEPTH_CEILING);

    let parsed = match zio_core::reader::read(PROGRAM) {
        Ok(sexp) => sexp,
        Err(err) => {
            eprintln!("ZIO-ESP32 parse failed: {err}");
            return;
        }
    };
    match zio_core::eval::eval_in_context(&parsed, &ctx) {
        Ok(value) => {
            // The evaluated value is the result of the last form. The
            // program prints `3` and returns nil; both facts are
            // reported so the log carries the answer and the value.
            println!("ZIO-ESP32 result: {value}");
            println!("ZIO-ESP32 ok");
        }
        Err(err) => {
            eprintln!("ZIO-ESP32 eval failed: {err}");
        }
    }
}
