//! Port + with-open contract across the three execution faces (AST, Zio
//! metacircular, explicit VM), over the BufferIoHost memory substrate.
//! Specs: docs/superpowers/specs/2026-11-03-port-handles.md and
//! 2026-11-03-i03-scope-with-open.md.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilityEnforcingIoHost, CapabilitySet};
use zio_core::io::{BufferIoHost, ByteFileHost, IoHost};
use zio_core::value::Value;

const SOURCE: &str = "port-contract.zio";

#[derive(Clone, Copy, Debug)]
enum Engine {
    Ast,
    Meta,
    Vm,
}

const ENGINES: [Engine; 3] = [Engine::Ast, Engine::Meta, Engine::Vm];

/// A bootstrapped context over a memory byte substrate; the same table
/// backs `read-bytes`/`write-bytes`, so ports and offset endpoints
/// observe one storage.
fn context_with_bytes() -> (EvalContext, Arc<BufferIoHost>) {
    let memory = Arc::new(BufferIoHost::new());
    let ctx = bootstrap::language_context_with_io_and_bytes(
        ModuleRoots::empty(),
        memory.clone(),
        Some(memory.clone()),
    )
    .expect("language context with bytes");
    (ctx, memory)
}

fn execute(engine: Engine, ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    match engine {
        Engine::Ast => bootstrap::eval_source(ctx, SOURCE, source),
        Engine::Meta => zio_core::interpreter::eval_source(ctx, SOURCE, source),
        Engine::Vm => {
            let module = zio_core::bytecode::compile_source(ctx, SOURCE, source)?;
            zio_core::bytecode::execute_module(ctx, &module)
        }
    }
}

#[test]
fn port_read_write_roundtrip_across_faces() {
    for engine in ENGINES {
        let (ctx, _) = context_with_bytes();
        let value = execute(
            engine,
            &ctx,
            r#"(do
                 (def w (port-open-write "data.bin"))
                 (def written [(port-write w (bytes "hello "))
                               (port-write w (bytes "world"))])
                 (port-close w)
                 (def r (port-open-read "data.bin"))
                 (def head (port-read r 5))
                 (def pos (port-position r))
                 (def tail (buffer->string (port-read r 64)))
                 (def at_eof (port-read r 8))
                 (port-close r)
                 [written (buffer->string head) pos tail (buffer-length at_eof)])"#,
        )
        .unwrap_or_else(|e| panic!("{engine:?}: {e}"));
        let rendered = format!("{value}");
        assert!(
            rendered.contains("[6 5]") && rendered.contains("hello") && rendered.contains("world"),
            "{engine:?}: {rendered}"
        );
        assert!(
            rendered.contains('5') && rendered.contains('0'),
            "{engine:?}: {rendered}"
        );
    }
}

#[test]
fn append_and_double_close_across_faces() {
    for engine in ENGINES {
        let (ctx, _) = context_with_bytes();
        let value = execute(
            engine,
            &ctx,
            r#"(do
                 (def w (port-open-write "log.bin"))
                 (port-write w (bytes "ab"))
                 (port-close w)
                 (def a (port-open-append "log.bin"))
                 (def pos (port-position a))
                 (port-write a (bytes "cd"))
                 (port-close a)
                 (def second-close (port-close a))
                 (def stale
                   (try (port-read a 1) (catch error *error*)))
                 [pos second-close (buffer->string (read-bytes "log.bin" 0 8)) stale])"#,
        )
        .unwrap_or_else(|e| panic!("{engine:?}: {e}"));
        let rendered = format!("{value}");
        assert!(
            rendered.contains('2')
                && rendered.contains(":already-closed")
                && rendered.contains("abcd")
                && rendered.contains("closed port"),
            "{engine:?}: {rendered}"
        );
    }
}

/// with-open closes in reverse order on the normal path and preserves
/// the body error on the failure path; a two-element binding closes with
/// port-close. Finalizer order is observed through print order.
#[test]
fn with_open_order_and_error_paths_across_faces() {
    for engine in ENGINES {
        let (ctx, io) = context_with_bytes();
        execute(
            engine,
            &ctx,
            r#"(do
                 (with-open
                   [a (port-open-write "a.bin") (fn [p] (port-close p) (println "close-a"))
                    b (port-open-write "b.bin") (fn [p] (port-close p) (println "close-b"))]
                   (port-write a (bytes "A"))
                   (port-write b (bytes "B")))
                 :done)
            "#,
        )
        .unwrap_or_else(|e| panic!("{engine:?}: {e}"));
        let output = io.get_output();
        let close_a = output.find("close-a").expect("close-a ran");
        let close_b = output.find("close-b").expect("close-b ran");
        assert!(close_b < close_a, "{engine:?}: reverse order, got {output}");

        // Error path: the body error is preserved and both closes ran.
        let error = execute(
            engine,
            &ctx,
            r#"(try
                 (with-open
                   [x (port-open-write "x.bin") (fn [p] (port-close p) (println "close-x"))
                    y (port-open-write "y.bin") (fn [p] (port-close p) (println "close-y"))]
                   (error "body-explosion")
                   :never)
                 (catch any *error*))"#,
        )
        .unwrap_or_else(|e| panic!("{engine:?}: {e}"));
        assert!(
            format!("{error}").contains("body-explosion"),
            "{engine:?}: {error}"
        );
        let output = io.get_output();
        assert!(
            output.contains("close-x") && output.contains("close-y"),
            "{output}"
        );
        let close_x = output.rfind("close-x").unwrap();
        let close_y = output.rfind("close-y").unwrap();
        assert!(close_y < close_x, "{engine:?}: reverse order on error path");
    }
}

/// Two-element bindings close with port-close automatically; the binding
/// is out of scope after the block.
#[test]
fn with_open_default_finalizer_across_faces() {
    for engine in ENGINES {
        let (ctx, _) = context_with_bytes();
        let value = execute(
            engine,
            &ctx,
            r#"(do
                 (def kept nil)
                 (with-open [p (port-open-write "d.bin")]
                   (port-write p (bytes "zz"))
                   (set! kept p))
                 [(port-closed? kept) (file-length "d.bin")])"#,
        )
        .unwrap_or_else(|e| panic!("{engine:?}: {e}"));
        let rendered = format!("{value}");
        assert!(
            rendered.contains("true") && rendered.contains('2'),
            "{engine:?}: {rendered}"
        );
    }
}

/// Without a byte substrate the port open refuses by name, never
/// pretending; missing capabilities deny like their offset counterparts.
#[test]
fn port_refusals_are_named() {
    // No substrate: bindings refuse.
    let (ctx, _) =
        bootstrap::language_context_with_io(ModuleRoots::empty(), Arc::new(BufferIoHost::new()))
            .map(|c| (c, ()))
            .unwrap();
    let error = bootstrap::eval_source(&ctx, SOURCE, "(port-open-read \"f\")").unwrap_err();
    assert!(
        error.to_string().contains("byte-level file access"),
        "{error}"
    );

    // Gated host without FileWrite: open-for-write denies by capability.
    let memory = Arc::new(BufferIoHost::new());
    let gated = Arc::new(
        CapabilityEnforcingIoHost::new(memory.clone(), CapabilitySet::with(Capability::FileRead))
            .with_byte_host(memory.clone()),
    );
    let io: Arc<dyn IoHost> = gated.clone();
    let byte_io: Arc<dyn ByteFileHost> = gated;
    let ctx =
        bootstrap::language_context_with_io_and_bytes(ModuleRoots::empty(), io, Some(byte_io))
            .unwrap();
    let error = bootstrap::eval_source(&ctx, SOURCE, "(port-open-write \"f\")").unwrap_err();
    assert!(
        error
            .to_string()
            .starts_with("capability denied: FileWrite"),
        "{error}"
    );
    let _ = PathBuf::new();
}
