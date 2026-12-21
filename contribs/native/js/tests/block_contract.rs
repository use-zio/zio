//! The managed foreign block backend (ADR-090 `:js` tag): compile-once
//! reuse, value-bridge arguments, span-mapped failures, fail-closed
//! capability gating and authenticated artifacts. The engine-level
//! contract runs against `Engine` directly; the language-level contract
//! runs through the real interpreter with `js/block-compile`.

use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::eval::apply;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::special::TailResult;
use zio_core::value::Value;

use zio_js::block::{BlockFailureKind, TrustedBlockArtifact, encode_artifact};
use zio_js::{Engine, JsArg, JsOutcome};

fn engine() -> Engine {
    Engine::new().expect("engine")
}

// ---------------------------------------------------------------------------
// Engine level

#[test]
fn the_same_signature_and_body_compile_once() {
    let js = engine();
    let params = vec!["s".to_string(), "n".to_string()];
    let body = "  return s.length + n;\n";
    let first = js.compile_block(&params, body).expect("compiles");
    let again = js.compile_block(&params, body).expect("compiles");
    // Identical handle: the second request reused the compiled module.
    assert_eq!(first.handle(), again.handle());
    assert_eq!(first.module_name(), again.module_name());
    // A different signature is a different block.
    let other = js
        .compile_block(&["t".to_string(), "n".to_string()], body)
        .expect("compiles");
    assert_ne!(first.handle(), other.handle());
}

#[test]
fn arguments_cross_as_values_never_as_code() {
    let js = engine();
    // If this string were spliced into the wrapper source it would
    // terminate the function body and run `eval`; through the bridge it
    // is plain data whose length the block reports.
    let hostile = "'}); eval('boom'); //";
    let block = js
        .compile_block(&["s".to_string()], "  return s.length;\n")
        .expect("compiles");
    let outcome = js
        .call_block(&block, &[JsArg::String(hostile.to_string())])
        .expect("calls");
    assert_eq!(outcome, JsOutcome::Integer(hostile.len() as i64));
}

#[test]
fn a_compile_failure_points_into_the_body() {
    let js = engine();
    let body = "  let ok = 1;\n  let bad = ;";
    let failure = js
        .compile_block(&["x".to_string()], body)
        .expect_err("does not compile");
    assert_eq!(failure.kind, BlockFailureKind::Compile);
    let position = failure.position.expect("the error sits on a body line");
    assert_eq!(position.line, 2);
    // The byte offset of the error line's start in the body is exact.
    assert_eq!(position.offset, 14);
    // The column is best-effort; QuickJS's syntax-error columns are not
    // trustworthy, so only require that one was reported.
    assert!(position.column >= 1, "column {}", position.column);
    assert!(!failure.message.is_empty());
}

#[test]
fn a_runtime_failure_points_into_the_body() {
    let js = engine();
    let block = js
        .compile_block(
            &["n".to_string()],
            "  if (n === 0) {\n    throw new Error('boom');\n  }\n  return n;",
        )
        .expect("compiles");
    let failure = js.call_block(&block, &[JsArg::Int(0)]).expect_err("throws");
    assert_eq!(failure.kind, BlockFailureKind::Runtime);
    let position = failure.position.expect("the throw site is on a body line");
    assert_eq!(position.line, 2);
    assert_eq!(position.offset, 17);
    assert!(failure.message.contains("boom"), "{}", failure.message);
    // The engine survives a block failure and the block stays callable.
    let outcome = js
        .call_block(&block, &[JsArg::Int(5)])
        .expect("calls after a failure");
    assert_eq!(outcome, JsOutcome::Integer(5));
}

#[test]
fn invalid_signatures_are_refused_before_any_js_runs() {
    let js = engine();
    for bad in [
        vec!["1st".to_string()],
        vec!["a b".to_string()],
        vec!["return".to_string()],
        vec!["class".to_string()],
        vec!["s".to_string(), "s".to_string()],
    ] {
        let failure = js
            .compile_block(&bad, "  return 1;\n")
            .expect_err("signature refused");
        assert_eq!(failure.kind, BlockFailureKind::Compile);
        assert!(failure.position.is_none());
    }
}

#[test]
fn an_artifact_round_trips_into_a_fresh_engine() {
    let js = engine();
    let block = js
        .compile_block(&["s".to_string()], "  return 'x' + s;\n")
        .expect("compiles");
    let artifact = encode_artifact(&block);

    let fresh = engine();
    let digest = zio_core::archive::sha256_hex(&artifact);
    let loaded = fresh
        .load_block_artifact(&TrustedBlockArtifact::new(artifact, digest))
        .expect("loads");
    // The loaded module keeps its name, so its errors still map.
    assert_eq!(loaded.module_name(), block.module_name());
    let outcome = fresh
        .call_block(&loaded, &[JsArg::String("a".to_string())])
        .expect("calls");
    assert_eq!(outcome, JsOutcome::String("xa".into()));
    // The loaded block joins the compile-once cache.
    let recompiled = fresh
        .compile_block(&["s".to_string()], "  return 'x' + s;\n")
        .expect("compiles");
    assert_eq!(loaded.handle(), recompiled.handle());
}

#[test]
fn a_loaded_block_maps_errors_onto_the_body() {
    let js = engine();
    let body = "  if (s === '') {\n    throw new Error('empty');\n  }\n  return s;";
    let block = js
        .compile_block(&["s".to_string()], body)
        .expect("compiles");
    let artifact = encode_artifact(&block);
    let fresh = engine();
    let digest = zio_core::archive::sha256_hex(&artifact);
    let loaded = fresh
        .load_block_artifact(&TrustedBlockArtifact::new(artifact, digest))
        .expect("loads");
    let failure = fresh
        .call_block(&loaded, &[JsArg::String(String::new())])
        .expect_err("throws");
    let position = failure.position.expect("mapped");
    assert_eq!(position.line, 2);
    assert_eq!(position.offset, 18);
}

#[test]
fn artifacts_are_refused_unless_the_host_vouches_for_them() {
    let js = engine();
    let block = js
        .compile_block(&["s".to_string()], "  return s;\n")
        .expect("compiles");
    let artifact = encode_artifact(&block);

    // A digest that is not the host's is refused.
    let wrong = TrustedBlockArtifact::new(artifact.clone(), "0".repeat(64));
    let error = js.load_block_artifact(&wrong).expect_err("refused");
    assert!(error.message.contains("digest"), "{}", error.message);

    // So is tampered bytecode carrying the original digest.
    let mut tampered = artifact.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    let tampered_trusted =
        TrustedBlockArtifact::new(tampered, zio_core::archive::sha256_hex(&artifact));
    let error = js
        .load_block_artifact(&tampered_trusted)
        .expect_err("refused");
    assert!(error.message.contains("digest"), "{}", error.message);

    // And a foreign bytecode version is refused before QuickJS sees it.
    let mut foreign = artifact.clone();
    foreign[8] = foreign[8].wrapping_add(1);
    let foreign_digest = zio_core::archive::sha256_hex(&foreign);
    let foreign_trusted = TrustedBlockArtifact::new(foreign, foreign_digest);
    let error = js
        .load_block_artifact(&foreign_trusted)
        .expect_err("refused");
    assert!(
        error.message.contains("bytecode version"),
        "{}",
        error.message
    );

    // Truncated artifacts are refused structurally.
    let truncated = TrustedBlockArtifact::new(
        artifact[..artifact.len() - 4].to_vec(),
        zio_core::archive::sha256_hex(&artifact),
    );
    assert!(js.load_block_artifact(&truncated).is_err());
}

// ---------------------------------------------------------------------------
// Language level

fn registered_context() -> (Rc<EvalContext>, zio_js::interop::BlockHost) {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    let host = zio_js::interop::register(Rc::clone(&ctx));
    (ctx, host)
}

fn bare_context() -> Rc<EvalContext> {
    registered_context().0
}

fn granted_host() -> (Rc<EvalContext>, zio_js::interop::BlockHost) {
    let (ctx, host) = registered_context();
    ctx.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    (ctx, host)
}

fn granted_context() -> Rc<EvalContext> {
    granted_host().0
}

fn call(ctx: &Rc<EvalContext>, func: Value, args: Vec<Value>) -> Result<Value, EvalError> {
    match apply(func, args, &**ctx)? {
        TailResult::Value(value) => Ok(value),
        _ => Err(EvalError::custom("the block did not return a value")),
    }
}

#[test]
fn without_the_capability_the_block_entry_fails_closed() {
    let ctx = bare_context();
    let error = eval_source(
        &ctx,
        "test.zio",
        "(js/block-compile (list \"s\") \"return s\")",
    )
    .err()
    .expect("denied");
    assert!(
        matches!(&error, EvalError::CapabilityDenied { capability, .. } if capability.as_str() == "JsEngine"),
        "{error}"
    );
}

#[test]
fn granted_blocks_compile_once_and_call_through_the_bridge() {
    let ctx = granted_context();
    let value = eval_source(
        &ctx,
        "test.zio",
        "(do (def b (js/block-compile (list \"s\" \"n\") \"return s.length + n;\")) \
         (call b \"zio\" 4))",
    )
    .expect("runs");
    assert_eq!(value, Value::Integer(7));
    // The compiled block is reused across evaluations of the session.
    let value = eval_source(&ctx, "test.zio", "(call b \"ab\" 10)").expect("runs");
    assert_eq!(value, Value::Integer(12));
}

#[test]
fn revoking_the_grant_refuses_the_warm_block_at_the_call_path() {
    let ctx = granted_context();
    let block = eval_source(
        &ctx,
        "test.zio",
        "(js/block-compile (list \"s\") \"return s.length;\")",
    )
    .expect("warms");
    // Revoke after warm-up: the hit path refuses, not just compilation.
    ctx.set_capabilities(CapabilitySet::empty());
    let error = call(&ctx, block, vec![Value::String("abc".into())]).expect_err("denied");
    assert!(
        matches!(&error, EvalError::CapabilityDenied { capability, .. } if capability.as_str() == "JsEngine"),
        "{error}"
    );
}

#[test]
fn a_hostile_string_argument_is_data_at_the_language_boundary() {
    let ctx = granted_context();
    let block = eval_source(
        &ctx,
        "test.zio",
        "(js/block-compile (list \"s\") \"return s.length;\")",
    )
    .expect("compiles");
    let hostile = "'}); eval('boom'); //".to_string();
    let outcome = call(&ctx, block, vec![Value::String(hostile.clone().into())]).expect("calls");
    assert_eq!(outcome, Value::Integer(hostile.len() as i64));
}

#[test]
// The span map's keys are inert `:keyword` identities; nothing mutates
// a key after insertion, so hashing is stable for the map's lifetime.
#[allow(clippy::mutable_key_type)]
fn failures_anchor_to_the_body_span_the_caller_supplies() {
    let ctx = granted_context();
    // The body as the tag expansion would hand it over, sitting inside a
    // registered source: the span map claims exactly its real position.
    let body = "  let ok = 1;\n  let bad = ;";
    let prefix = "(def marker 1)\n(js-block\n";
    let source_text = format!("{prefix}{body}\n)");
    let source_id = ctx
        .source_map
        .register("block.zio".into(), source_text.clone());
    let body_start = prefix.len();

    let compile = eval_source(&ctx, "test.zio", "(function js/block-compile)").expect("binding");
    let params = Value::list(vec![Value::Symbol("x".into())]);
    let span_map: std::collections::HashMap<Value, Value> = [
        (
            Value::Keyword("source-id".into()),
            Value::Integer(source_id.0 as i64),
        ),
        (
            Value::Keyword("start".into()),
            Value::Integer(body_start as i64),
        ),
        (
            Value::Keyword("end".into()),
            Value::Integer((body_start + body.len()) as i64),
        ),
    ]
    .into_iter()
    .collect();
    let span = Value::Map(std::sync::Arc::new(span_map.into()));
    let error = call(
        &ctx,
        compile,
        vec![params, Value::String(body.into()), span],
    )
    .expect_err("does not compile");
    // The message carries the body-relative coordinates…
    let text = error.to_string();
    assert!(text.contains("body line 2"), "{text}");
    assert!(text.contains("byte offset 14"), "{text}");
    // …and the error is anchored to the original body span: the failing
    // body line starts 14 bytes into the body.
    let EvalError::Custom(_, span) = &error else {
        panic!("expected a custom error, got {error:?}");
    };
    let span = span.span.expect("anchored");
    assert_eq!(span.start.0, body_start + 14);
    assert_eq!(span.source_id, source_id);
}

#[test]
fn a_block_relocates_between_real_sessions_through_a_host_vouched_digest() {
    // Session A compiles and warms the block through the real
    // interpreter; the host lifts the artifact out of band through the
    // trusted compile stage — the same realm, so the artifact is
    // exactly what session A runs.
    let (ctx_a, host_a) = granted_host();
    let value = eval_source(
        &ctx_a,
        "a.zio",
        "(do (def b (js/block-compile (list \"s\" \"n\") \"return s.length + n;\")) \
         (call b \"zio\" 4))",
    )
    .expect("session A compiles and runs");
    assert_eq!(value, Value::Integer(7));
    let artifact = host_a
        .block_artifact(&["s", "n"], "return s.length + n;")
        .expect("the trusted compile stage reuses the session's own block");
    let digest = zio_core::archive::sha256_hex(&artifact);

    // Session B is a genuinely fresh session: its own context, its own
    // realm, nothing shared with session A. Before the host vouches,
    // the digest resolves to nothing and the load refuses fail closed,
    // naming the digest it could not vouch.
    let (ctx_b, host_b) = granted_host();
    let error = eval_source(&ctx_b, "b.zio", &format!("(js/block-load \"{digest}\")"))
        .err()
        .expect("an unvouched digest refuses fail closed");
    assert!(
        error.to_string().contains(&digest),
        "the refusal names the digest: {error}"
    );

    // The host vouches out of band; only then does session B resolve
    // the digest to the compiled block. No recompilation: the loaded
    // artifact is the same bytecode, called through the value bridge.
    host_b.trust(TrustedBlockArtifact::new(artifact, digest.clone()));
    let value = eval_source(
        &ctx_b,
        "b.zio",
        &format!("(call (js/block-load \"{digest}\") \"zio\" 4)"),
    )
    .expect("the vouched artifact loads and runs");
    assert_eq!(value, Value::Integer(7));
}

#[test]
fn a_digest_vouching_for_other_bytes_is_refused_before_quickjs() {
    let (_, host_a) = granted_host();
    let artifact = host_a
        .block_artifact(&["s"], "return s;")
        .expect("session A compiles");
    let (ctx_b, host_b) = granted_host();
    // A tampered vouch: the digest names different bytes than the
    // artifact carries. Loading re-verifies the digest against the
    // bytes before QuickJS sees any of the bytecode, so the mismatch
    // refuses.
    host_b.trust(TrustedBlockArtifact::new(artifact, "deadbeef"));
    let error = eval_source(&ctx_b, "b.zio", "(js/block-load \"deadbeef\")")
        .err()
        .expect("a mismatched vouch refuses");
    assert!(
        error
            .to_string()
            .contains("does not match the digest the host vouches for"),
        "{error}"
    );
}
