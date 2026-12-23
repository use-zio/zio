//! ADR-090 §2.1 模块默认装配: the host's default `js` tag handler. A
//! bare `#!<js (params)> body <!js>#` assembles through the same managed realm
//! and content-addressed compile bridge `js/block-compile` uses —
//! compile-time warm and diagnostics under the grant, typed refusal
//! without or after revoking it, and body-span anchoring back into the
//! Zio source. The lexical `with-syntax` lane outranks the default, and
//! relocation stays the separate host-vouched digest channel.

use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode::run_source;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::value::Value;

use zio_js::block::TrustedBlockArtifact;

fn registered_context() -> (Rc<EvalContext>, zio_js::interop::BlockHost) {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    let host = zio_js::interop::register(Rc::clone(&ctx));
    (ctx, host)
}

fn granted_host() -> (Rc<EvalContext>, zio_js::interop::BlockHost) {
    let (ctx, host) = registered_context();
    ctx.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    (ctx, host)
}

#[test]
fn a_bare_js_block_assembles_through_the_host_default_and_calls() {
    let (ctx, _) = granted_host();
    // The ADR-090 §2 acceptance shape: explicit parameter head, called
    // as a function value.
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(do (def add-len #!<js (s n)> return s.length + n; <!js>#) \
         (call add-len \"zio\" 4))",
    )
    .expect("the default assembly compiles and runs");
    assert_eq!(value, Value::Integer(7));

    // No parameter head at all.
    let value = run_source(ctx.as_ref(), "test.zio", "(call #!<js> return 42; <!js>#)")
        .expect("the parameterless shape assembles too");
    assert_eq!(value, Value::Integer(42));

    // The :end suffix lets the body contain the ordinary closing marker `<!js>#`.
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(call #!<js:end (a b)> return `${a}<!js>#${b}`; <!js:end># \"x\" \"y\")",
    )
    .expect("the upgraded-delimiter shape assembles");
    assert_eq!(value, Value::String("x<!js>#y".into()));
}

#[test]
fn an_unauthorized_block_refuses_at_compile_time_and_warms_nothing() {
    let (ctx, _) = registered_context();
    // No grant: the default handler refuses before anything compiles —
    // typed, at the block's own compile time.
    let source = "(def add-len #!<js (s n)> return s.length + n; <!js>#)";
    let error = run_source(ctx.as_ref(), "test.zio", source)
        .err()
        .expect("denied");
    assert!(
        matches!(&error, EvalError::CapabilityDenied { capability, .. } if capability.as_str() == "JsEngine"),
        "{error}"
    );
    // Nothing warmed: once the launcher grants the bit, the very same
    // source assembles and runs — the refusal left no cached callable.
    ctx.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(do (def add-len #!<js (s n)> return s.length + n; <!js>#) \
         (call add-len \"zio\" 4))",
    )
    .expect("authorized after the grant");
    assert_eq!(value, Value::Integer(7));
}

#[test]
fn revoking_the_grant_refuses_the_warmed_default_block_at_the_call_path() {
    let (ctx, _) = granted_host();
    run_source(
        ctx.as_ref(),
        "test.zio",
        "(def f #!<js (s)> return s.length; <!js>#)",
    )
    .expect("the callable binds");
    let block = run_source(ctx.as_ref(), "test.zio", "f").expect("the binding reads back");
    let value =
        match zio_core::eval::apply(block.clone(), vec![Value::String("abcd".into())], &*ctx)
            .expect("calls under the grant")
        {
            zio_core::special::TailResult::Value(value) => value,
            other => panic!("expected a value, got {other:?}"),
        };
    assert_eq!(value, Value::Integer(4));
    // Revoke after warm-up: the hit path refuses, not just compilation.
    ctx.set_capabilities(CapabilitySet::empty());
    let error = zio_core::eval::apply(block, vec![Value::String("abc".into())], &*ctx)
        .expect_err("the warmed callable refuses");
    assert!(
        matches!(&error, EvalError::CapabilityDenied { capability, .. } if capability.as_str() == "JsEngine"),
        "{error}"
    );
}

#[test]
fn a_bad_body_is_a_compile_time_diagnostic_anchored_to_the_source() {
    let (ctx, _) = granted_host();
    let prefix = "(def bad #!<js (x)>";
    let body = " let bad = ; ";
    let source = format!("{prefix}{body}<!js>#)");
    let error = run_source(ctx.as_ref(), "test.zio", &source)
        .err()
        .expect("does not compile");
    let text = error.to_string();
    // The body-relative coordinates ride the message…
    assert!(
        text.contains("js-block compile error at body line 1"),
        "{text}"
    );
    // …and the diagnostic anchors to the body's own span in the Zio
    // source: the body starts right after the `#!<js (x)>` opener.
    let EvalError::Custom(_, span) = &error else {
        panic!("expected a custom error, got {error:?}");
    };
    let span = span.span.expect("anchored to the original source");
    assert_eq!(span.start.0, prefix.len());
    let file = ctx
        .source_map
        .get(span.source_id)
        .expect("registered source");
    assert_eq!(&file.source[span.start.0..span.start.0 + body.len()], body);
}

#[test]
fn a_runtime_failure_anchors_to_the_original_body_span() {
    let (ctx, _) = granted_host();
    let prefix = "(def f #!<js (n)>";
    let body = "  if (n === 0) {\n    throw new Error('boom');\n  }\n  return n;";
    let source = format!("{prefix}{body}<!js>#)");
    run_source(ctx.as_ref(), "test.zio", &source).expect("compiles and defines");
    let error = run_source(ctx.as_ref(), "test.zio", "(call f 0)")
        .err()
        .expect("throws");
    let text = error.to_string();
    assert!(text.contains("body line 2"), "{text}");
    assert!(text.contains("boom"), "{text}");
    // The anchor is the throw site: body line 2 starts 17 bytes into the
    // body, and the body itself starts right after the opener.
    let EvalError::Custom(_, span) = &error else {
        panic!("expected a custom error, got {error:?}");
    };
    let span = span.span.expect("anchored to the original source");
    assert_eq!(span.start.0, prefix.len() + 17);
    let file = ctx
        .source_map
        .get(span.source_id)
        .expect("registered source");
    assert!(
        file.source[span.start.0..].starts_with("    throw"),
        "{}",
        file.source
    );
}

#[test]
fn the_lexical_lane_outranks_the_host_default_and_restores() {
    let (ctx, _) = granted_host();
    // Inside with-syntax the assembled handler wins; outside the same
    // form the host default answers again.
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(defun mock (tag params body spans) (list 'quote 41)) \
         (list (with-syntax [(js mock)] #!<js (s)> return s.length; <!js>#) \
         (call #!<js (s)> return s.length; <!js># \"abcd\"))",
    )
    .expect("both lanes assemble");
    let Some(items) = value.as_proper_list() else {
        panic!("expected the two results, got {value:?}");
    };
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], Value::Integer(41));
    assert_eq!(items[1], Value::Integer(4));
}

#[test]
fn a_tag_without_a_registered_backend_stays_typed_refused() {
    let (ctx, _) = granted_host();
    // Only the `js` backend is assembled here: `py` has no default, and
    // an unassembled tag never falls through to an ordinary call.
    let error = run_source(ctx.as_ref(), "test.zio", "(call #!<py> 1 <!py>#)")
        .err()
        .expect("py is not assembled");
    assert!(
        error
            .to_string()
            .contains("tag-not-assembled: no tag handler assembled for :py"),
        "{error}"
    );
}

#[test]
fn the_default_assembly_relocates_through_the_host_vouched_digest() {
    // Session A assembles through the default lane; the host lifts the
    // artifact out of band through the trusted compile stage — the same
    // realm and the same content-addressed compile, so the artifact is
    // exactly what session A runs.
    let (ctx_a, host_a) = granted_host();
    let value = run_source(
        ctx_a.as_ref(),
        "a.zio",
        "(do (def b #!<js (s n)> return s.length + n; <!js>#) (call b \"zio\" 4))",
    )
    .expect("session A assembles and runs");
    assert_eq!(value, Value::Integer(7));
    let artifact = host_a
        .block_artifact(&["s", "n"], "return s.length + n;")
        .expect("the trusted compile stage reuses the session's own block");
    let digest = zio_core::archive::sha256_hex(&artifact);

    // Session B is a genuinely fresh session. Before the host vouches,
    // the digest resolves to nothing and the load refuses fail closed.
    let (ctx_b, host_b) = granted_host();
    let error = run_source(
        ctx_b.as_ref(),
        "b.zio",
        &format!("(js/block-load \"{digest}\")"),
    )
    .err()
    .expect("an unvouched digest refuses fail closed");
    assert!(error.to_string().contains(&digest), "{error}");

    // The host vouches out of band; the loaded artifact runs through the
    // value bridge with no recompilation.
    host_b.trust(TrustedBlockArtifact::new(artifact, digest.clone()));
    let value = run_source(
        ctx_b.as_ref(),
        "b.zio",
        &format!("(call (js/block-load \"{digest}\") \"zio\" 4)"),
    )
    .expect("the vouched artifact loads and runs");
    assert_eq!(value, Value::Integer(7));
}

#[test]
fn a_rebound_js_block_compile_never_rewires_the_default_lane() {
    let (ctx, _) = granted_host();
    // The default expansion references the trusted native through a
    // private defsite-lane dsref, so the public `js/block-compile`
    // spelling is an ordinary rebindable fn — rebinding it, before the
    // default assembles or after, never rewires the default lane.
    // Rebind BEFORE, block compiles and runs through the lane:
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(defun js/block-compile (a b c) :drifted) \
         (call #!<js (s n)> return s.length + n; <!js># \"zio\" 4)",
    )
    .expect("the lane answers regardless of the public rebind");
    assert_eq!(value, Value::Integer(7));
    // The user's own rebinding keeps working (head position reads the
    // public fn slot, Lisp-2).
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(js/block-compile nil \"ignored\" nil)",
    )
    .expect("the user's own rebinding still works");
    assert_eq!(value, Value::Keyword("drifted".into()));
    // Rebind AFTER (compile→run rebind): a precompiled expansion still
    // resolves through the lane, not the impostor.
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(do (defun later () (call #!<js (s)> return s.length; <!js># \"abcd\")) \
         (defun js/block-compile (a b c) :drifted-2) (later))",
    )
    .expect("a compiled-then-rebound session still runs the lane");
    assert_eq!(value, Value::Integer(4));
    // A real local flet shadow of the public name does not hijack
    // either: the lane is not a lexical or public slot.
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(flet ((js/block-compile (a b c) :shadowed)) \
         (call #!<js (s)> return s.length; <!js># \"zio\"))",
    )
    .expect("a flet shadow never hijacks the default lane");
    assert_eq!(value, Value::Integer(3));
}

#[test]
fn a_bare_block_assembles_inside_a_module_body_even_under_a_root_rebind() {
    let (ctx, _) = granted_host();
    // Cross-module: a module is a file — the header comes first and the
    // body follows as sibling top-level forms. The module body hangs
    // under the prelude tier (ADR-098 决定 3), which carries the
    // host-authorized private lane but none of the requiring scope's
    // ordinary bindings, so a block defined inside the body assembles
    // and runs even while the root rebinds the public spelling before
    // the module compiles.
    run_source(
        ctx.as_ref(),
        "test.zio",
        "(defun js/block-compile (a b c) :drifted)",
    )
    .expect("the root rebind lands");
    let module = zio_core::bytecode::compile_source(
        ctx.as_ref(),
        "module-m",
        "(module m (export [len]))\n\
         (def len #!<js (s)> return s.length; <!js>#)\n\
         (call len \"abcd\")",
    )
    .expect("a module body assembles through the lane");
    let value =
        zio_core::bytecode::execute_module(ctx.as_ref(), &module).expect("the module body runs");
    assert_eq!(value, Value::Integer(4));
}

#[test]
fn a_macro_data_block_assembles_with_nil_provenance() {
    let (ctx, _) = granted_host();
    // A block that arrives as macro expansion DATA (a hand-assembled
    // %raw-block list) carries no spans of its own; the seam passes nil
    // provenance and the block still assembles and runs — the map never
    // invents offsets.
    let value = run_source(
        ctx.as_ref(),
        "test.zio",
        "(defmacro mk-block () (quote (def g #!<js (s)> return s.length; <!js>#))) \
         (do (mk-block) (call g \"zio\"))",
    )
    .expect("macro-generated block data assembles");
    assert_eq!(value, Value::Integer(3));
    // A block that arrives as pure macro DATA is demoted to a plain
    // datum by the quote: it owns no reader span, so the failure anchors
    // to the point of use (the span belongs to the use site, never to a
    // fabricated offset) while the message keeps the body-relative
    // coordinates.
    let error = run_source(
        ctx.as_ref(),
        "test.zio",
        "(defmacro mk-throws () (quote (def h #!<js (s)> throw new Error('late'); <!js>#))) \
         (do (mk-throws) (call h \"zio\"))",
    )
    .err()
    .expect("the data block still runs and reports its body position");
    let text = error.to_string();
    assert!(text.contains("body line 1"), "{text}");
    assert!(text.contains("late"), "{text}");
}

#[test]
fn the_default_lane_survives_a_module_wire_into_a_fresh_registered_context() {
    // The real module wire (the same public API the compiled-artifact
    // path uses): compile a bare-block form on the original registered
    // context, serialize, restore, execute.
    let (ctx_a, _) = granted_host();
    let module = zio_core::bytecode::compile_source(
        ctx_a.as_ref(),
        "block-wire",
        "(call #!<js (x)> return x + 1; <!js># 6)",
    )
    .expect("the bare block compiles through the default lane");
    let value = zio_core::bytecode::execute_module(ctx_a.as_ref(), &module)
        .expect("session A executes the module");
    assert_eq!(value, Value::Integer(7));
    let wire = zio_core::bytecode::serialize_module(&module).expect("the wire serializes");

    // A fresh context with grant + JS registration reads the SAME wire:
    // the marker resolves through the fresh root lane (fixed
    // host-reserved key) and the block recompiles in the fresh realm.
    let (ctx_b, _) = granted_host();
    let restored = zio_core::bytecode::deserialize_module(&wire).expect("the wire restores");
    let value = zio_core::bytecode::execute_module(ctx_b.as_ref(), &restored)
        .expect("a fresh registered context executes the wire");
    assert_eq!(value, Value::Integer(7));

    // A context WITHOUT the backend registration fails closed on the
    // same wire — the lane does not exist, and the marker spelling is
    // unreachable as a public symbol. The grant is present, so the
    // refusal is the missing lane, never a silent substitute.
    let ctx_c = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    ctx_c.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    let restored = zio_core::bytecode::deserialize_module(&wire).expect("the wire restores");
    let error = zio_core::bytecode::execute_module(ctx_c.as_ref(), &restored)
        .err()
        .expect("an unregistered context fails closed on the wire");
    assert!(error.to_string().contains("js/block-compile"), "{error}");
}
