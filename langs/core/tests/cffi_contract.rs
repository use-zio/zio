//! CFFI Tier1 contract (ADR-082 §8): the first layer of the C ABI face.
//!
//! Eight contracts, one per bullet:
//!
//! 1. declaration → build-time bridge (inspectable types, auditable
//!    generated artifact);
//! 2. value mapping round trip (scalars, string, buffer, declared byte
//!    order and float format);
//! 3. undeclared / non-Tier1 types are typed rejections pointing at a
//!    wrapper package;
//! 4. release semantics (C allocations are not GC-freed; explicit free;
//!    use-after-free and double-free are typed rejections);
//! 5. capability fail-closed installation (`capability-denied: …`);
//! 6. an opaque handle cannot enter an image (ADR-032);
//! 7. an escaping continuation inside a C callback is the typed
//!    `:continuation-barrier` / `:c-callback` rejection;
//! 8. a normal C callback is not harmed and its errors propagate, while
//!    a cross-thread callback is rejected.

use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::cffi::{
    BYTE_ORDER, CffiCallback, CffiCallbackDecl, CffiFunctionDecl, CffiManifest, CffiOwnership,
    CffiParam, CffiType, FLOAT_FORMAT, OpaqueHandle, decode_c_string, encode_c_string, free_handle,
    invoke_c_callback,
};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::image::{self, ImageLimits, Savability};
use zio_core::value::{NativeFn, Value};

fn param(name: &str, ty: CffiType) -> CffiParam {
    CffiParam {
        name: name.into(),
        ty,
        ownership: CffiOwnership::Copy,
    }
}

fn sample_manifest() -> CffiManifest {
    let mut manifest = CffiManifest::new("example");
    manifest.functions.push(CffiFunctionDecl {
        name: "add".into(),
        symbol: "example_add".into(),
        params: vec![param("a", CffiType::I32), param("b", CffiType::I32)],
        returns: CffiType::I32,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![],
    });
    manifest.functions.push(CffiFunctionDecl {
        name: "greet".into(),
        symbol: "example_greet".into(),
        params: vec![param("name", CffiType::CString)],
        returns: CffiType::I32,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![],
    });
    manifest.functions.push(CffiFunctionDecl {
        name: "open-db".into(),
        symbol: "example_open_db".into(),
        params: vec![],
        returns: CffiType::OpaqueHandle("db".into()),
        returns_ownership: CffiOwnership::Owned,
        release: Some("close-db".into()),
        capabilities: vec![Capability::FileRead],
    });
    manifest.functions.push(CffiFunctionDecl {
        name: "close-db".into(),
        symbol: "example_close_db".into(),
        params: vec![CffiParam {
            name: "handle".into(),
            ty: CffiType::OpaqueHandle("db".into()),
            ownership: CffiOwnership::Borrowed,
        }],
        returns: CffiType::Void,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![],
    });
    manifest.callbacks.push(CffiCallbackDecl {
        name: "on_tick".into(),
        params: vec![CffiType::I64],
        returns: CffiType::Void,
        cross_thread: false,
    });
    manifest
}

fn assert_cffi_kind(error: &EvalError, kind: &str) {
    match error {
        EvalError::Cffi { kind: actual, .. } => {
            assert_eq!(*actual, kind, "wrong CFFI kind: {error}")
        }
        other => panic!("expected EvalError::Cffi({kind}), got {other:?}"),
    }
}

fn round_trip(ty: &CffiType, value: &Value) -> Value {
    let c = ty
        .from_zio(value)
        .unwrap_or_else(|error| panic!("from_zio({ty:?}) refused {value:?}: {error}"));
    ty.to_zio(c)
        .unwrap_or_else(|error| panic!("to_zio({ty:?}) refused: {error}"))
}

// ── contract 1: declaration → auditable build artifact ─────────────

#[test]
fn the_bridge_is_generated_from_the_manifest_and_is_auditable() {
    let manifest = sample_manifest();
    let bridge = manifest.generate().expect("sample manifest must generate");
    let summary = bridge.summary.render();

    assert!(
        bridge
            .header
            .contains("int32_t example_add(int32_t a, int32_t b);"),
        "the header must carry the declared scalar signature:\n{}",
        bridge.header
    );
    assert!(
        bridge
            .header
            .contains("int32_t example_greet(const char* name);"),
        "the header must carry the declared C string mapping:\n{}",
        bridge.header
    );
    assert!(
        bridge.header.contains("void* example_open_db(void);"),
        "the header must carry the opaque handle mapping:\n{}",
        bridge.header
    );
    assert!(
        bridge
            .header
            .contains("typedef void (*zio_on_tick)(int64_t);"),
        "the header must carry the declared callback typedef:\n{}",
        bridge.header
    );
    assert!(
        bridge.header.contains(&format!("byte-order: {BYTE_ORDER}")),
        "the generated header must declare the byte order:\n{}",
        bridge.header
    );
    assert!(
        bridge
            .rust
            .contains("pub fn example_add(a: i32, b: i32) -> i32;"),
        "the Rust bridge must declare the extern symbol:\n{}",
        bridge.rust
    );
    assert!(
        bridge
            .rust
            .contains("pub type on_tick = unsafe extern \"C\" fn(i64) -> ();"),
        "the Rust bridge must declare the callback type:\n{}",
        bridge.rust
    );

    // The summary is the inspectable mapping table: types, ownership,
    // release, capabilities, byte order and float format are all named.
    assert!(summary.contains("byte-order: little") || summary.contains("byte-order: big"));
    assert!(summary.contains(&format!("float: {FLOAT_FORMAT}")));
    assert!(
        summary.contains("function add symbol=example_add (a: i32 copy, b: i32 copy) -> i32"),
        "the summary must name the mapping:\n{summary}"
    );
    assert!(
        summary.contains("release=close-db"),
        "the summary must name the explicit release binding:\n{summary}"
    );
    assert!(
        summary.contains("capabilities=FileRead"),
        "the summary must name the declared capability:\n{summary}"
    );
    assert!(
        summary.contains(
            "function open-db symbol=example_open_db () -> opaque-handle(db) \
             release=close-db capabilities=FileRead"
        ),
        "the handle mapping must be auditable:\n{summary}"
    );

    // Generation is deterministic: one declaration, one artifact.
    let again = manifest.generate().expect("generation is repeatable");
    assert_eq!(bridge.header, again.header);
    assert_eq!(bridge.rust, again.rust);
    assert_eq!(bridge.summary, again.summary);
}

// ── contract 2: value mapping round trip ───────────────────────────

#[test]
fn the_tier1_values_round_trip_with_declared_width_and_byte_order() {
    let scalars = [
        (CffiType::I8, Value::Integer(i8::MIN as i64)),
        (CffiType::I16, Value::Integer(i16::MIN as i64)),
        (CffiType::I32, Value::Integer(i32::MIN as i64)),
        (CffiType::I64, Value::Integer(i64::MIN)),
        (CffiType::U8, Value::Integer(u8::MAX as i64)),
        (CffiType::U16, Value::Integer(u16::MAX as i64)),
        (CffiType::U32, Value::Integer(u32::MAX as i64)),
        (CffiType::U64, Value::Integer(i64::MAX)),
    ];
    for (ty, value) in scalars {
        assert_eq!(round_trip(&ty, &value), value, "scalar {ty:?}");
    }

    // f32 precision: the declared width is the wire width. The f64
    // carrier of an f32 value round-trips bit-exactly through f32.
    let f32_value = 0.1f32 as f64;
    assert_eq!(
        round_trip(&CffiType::F32, &Value::Float(f32_value)),
        Value::Float(f32_value)
    );
    // f64 precision: full bits, including a non-trivial significand.
    let f64_value = std::f64::consts::PI;
    match round_trip(&CffiType::F64, &Value::Float(f64_value)) {
        Value::Float(got) => assert_eq!(got.to_bits(), f64_value.to_bits()),
        other => panic!("f64 round trip changed the variant: {other:?}"),
    }

    // NUL-terminated string: the C bytes carry exactly one trailing NUL.
    let text = "zio-cffi";
    let bytes = encode_c_string(text).expect("encode");
    assert_eq!(bytes, b"zio-cffi\0");
    assert_eq!(decode_c_string(&bytes).expect("decode"), text);
    assert_eq!(
        round_trip(&CffiType::CString, &Value::String(text.into())),
        Value::String(text.into())
    );
    assert!(
        encode_c_string("a\0b").is_err(),
        "an interior NUL cannot be a C string"
    );

    // Byte buffer: pointer + length, bytes preserved.
    let buffer = Value::Buffer(Arc::new(parking_lot::Mutex::new(vec![0u8, 1, 255])));
    match round_trip(&CffiType::ByteBuffer, &buffer) {
        Value::Buffer(bytes) => assert_eq!(&*bytes.lock(), &[0u8, 1, 255]),
        other => panic!("buffer round trip changed the variant: {other:?}"),
    }

    // Byte order and float format are declared, not inferred silently.
    let expected_order = if cfg!(target_endian = "little") {
        "little"
    } else {
        "big"
    };
    assert_eq!(BYTE_ORDER, expected_order);
    assert_eq!(FLOAT_FORMAT, "IEEE-754 binary32/binary64");
    let manifest = sample_manifest();
    let summary = manifest.summary().expect("summary");
    assert_eq!(summary.byte_order, expected_order);
    assert_eq!(summary.float_format, FLOAT_FORMAT);

    // Out-of-width integers and void values are typed rejections.
    assert_cffi_kind(
        &CffiType::I8
            .from_zio(&Value::Integer(128))
            .expect_err("i8 cannot carry 128"),
        "type",
    );
    assert_cffi_kind(
        &CffiType::Void
            .from_zio(&Value::Nil)
            .expect_err("void carries no value"),
        "type",
    );
}

// ── contract 3: undeclared / non-Tier1 types ───────────────────────

#[test]
fn non_tier1_types_are_typed_rejections_pointing_at_a_wrapper_package() {
    for declared in [
        "struct Point",
        "union Value",
        "int items[]",
        "int (*callback)(int)",
        "unsigned flag:1",
        "WidgetHandle",
    ] {
        let error = match CffiType::parse(declared) {
            Ok(ty) => panic!("{declared:?} must be rejected, got {ty:?}"),
            Err(error) => error,
        };
        assert_cffi_kind(&error, "type");
        let message = format!("{error}");
        assert!(
            message.contains("wrapper package"),
            "{declared:?}: the rejection must point at a wrapper package: {message}"
        );
    }

    assert_eq!(CffiType::parse("int32_t").unwrap(), CffiType::I32);
    assert_eq!(CffiType::parse("f64").unwrap(), CffiType::F64);
    assert_eq!(
        CffiType::parse("opaque-handle db").unwrap(),
        CffiType::OpaqueHandle("db".into())
    );

    // The manifest rejects declarations Tier1 cannot honor: cross-thread
    // callbacks and owned values without an explicit release binding.
    let mut manifest = CffiManifest::new("bad");
    manifest.callbacks.push(CffiCallbackDecl {
        name: "threaded".into(),
        params: vec![],
        returns: CffiType::Void,
        cross_thread: true,
    });
    let error = manifest.validate().expect_err("cross-thread callback");
    assert_cffi_kind(&error, "type");
    assert!(format!("{error}").contains("cross-thread"));
    assert!(format!("{error}").contains("wrapper package"));

    let mut manifest = CffiManifest::new("bad");
    manifest.functions.push(CffiFunctionDecl {
        name: "open".into(),
        symbol: "bad_open".into(),
        params: vec![],
        returns: CffiType::OpaqueHandle("db".into()),
        returns_ownership: CffiOwnership::Owned,
        release: None,
        capabilities: vec![],
    });
    let error = manifest.validate().expect_err("owned return needs release");
    assert_cffi_kind(&error, "ownership");
    assert!(format!("{error}").contains("not freed by the GC"));
}

// ── contract 4: release semantics ──────────────────────────────────

#[test]
fn c_allocations_are_not_gc_freed_and_release_is_explicit() {
    let handle = OpaqueHandle::new("db");
    let value = Value::OpaqueHandle(handle.clone());

    // Dropping every Zio value does not release the C allocation: the
    // handle has no Drop path and the collector never owns it.
    drop(value.clone());
    drop(value);
    assert!(!handle.is_freed(), "drop must not free a C allocation");
    handle.ensure_live().expect("still live");

    // The explicit free primitive is the only release path.
    free_handle(&handle).expect("explicit release");
    assert!(handle.is_freed());

    // Use-after-free is typed and names the failure.
    let error = handle.ensure_live().expect_err("use-after-free");
    assert_cffi_kind(&error, "use-after-free");
    assert!(format!("{error}").contains("use-after-free"));

    // A second release is a typed double-free, not a silent no-op.
    let error = free_handle(&handle).expect_err("double free");
    assert_cffi_kind(&error, "double-free");
    assert!(format!("{error}").contains("double-free"));

    // The value mapping refuses a released handle at the boundary too.
    let error = CffiType::OpaqueHandle("db".into())
        .from_zio(&Value::OpaqueHandle(handle.clone()))
        .expect_err("a released handle cannot cross the boundary");
    assert_cffi_kind(&error, "use-after-free");
}

// ── contract 5: capability fail-closed installation ────────────────

#[test]
fn ungranted_c_bindings_fail_closed() {
    let mut manifest = CffiManifest::new("example");
    manifest.functions.push(CffiFunctionDecl {
        name: "fetch".into(),
        symbol: "example_fetch".into(),
        params: vec![param("url", CffiType::CString)],
        returns: CffiType::I32,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![Capability::Network],
    });

    let error = manifest
        .install(&CapabilitySet::empty())
        .expect_err("an ungranted binding must fail closed");
    assert!(
        matches!(error, EvalError::CapabilityDenied { .. }),
        "the refusal must be the typed capability variant: {error:?}"
    );
    let message = format!("{error}");
    assert!(
        message.contains("capability-denied: Network"),
        "the refusal must use the host/ shape: {message}"
    );

    // Nothing installed: partial installation is not a state.
    let installed = manifest
        .install(&CapabilitySet::with(Capability::Network))
        .expect("the granted set installs the manifest");
    assert_eq!(installed.library, "example");
    assert_eq!(installed.functions, vec!["fetch".to_string()]);
}

// ── contract 6: handles cannot enter images ────────────────────────

#[test]
fn opaque_handles_cannot_enter_an_image() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let value = Value::OpaqueHandle(OpaqueHandle::new("db"));

    // Level check: the savability table refuses active external state.
    assert_eq!(image::savability(&value), Savability::Refused);

    let error = image::encode_graph(std::slice::from_ref(&value), &ImageLimits::default())
        .expect_err("a handle must not encode");
    let message = format!("{error}");
    assert!(
        message.contains("cannot be encoded"),
        "the refusal must name the image boundary: {message}"
    );
    assert!(
        message.contains("cffi-handle"),
        "the refusal must name the carrier: {message}"
    );
    assert!(
        message.contains("roots[0]"),
        "the refusal must name the offending path: {message}"
    );

    // The save entry point refuses it as well (ADR-032).
    let error = image::save::save_image(&ctx, &[value], &ImageLimits::default())
        .expect_err("save_image must refuse a handle");
    assert!(format!("{error}").contains("cffi-handle"));
}

// ── contracts 7/8: the C callback face ─────────────────────────────

fn callback_context(callback: Arc<CffiCallback>) -> EvalContext {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    ctx.env.set_fn(
        "c-call".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("c-call", move |args, engine| {
            let function = args.first().cloned().unwrap_or(Value::Nil);
            let arguments: Vec<Value> = args.iter().skip(1).cloned().collect();
            invoke_c_callback(&callback, function, arguments, engine)
        }))),
    );
    ctx
}

fn capture_callback() -> Arc<CffiCallback> {
    Arc::new(
        CffiCallback::new(CffiCallbackDecl {
            name: "capture".into(),
            params: vec![],
            returns: CffiType::Void,
            cross_thread: false,
        })
        .expect("callback declaration"),
    )
}

#[test]
fn an_escaping_continuation_in_a_c_callback_hits_the_barrier() {
    let ctx = callback_context(capture_callback());
    let error = bytecode::run_source(
        &ctx,
        "c-callback-barrier",
        "(do (def k (c-call (fn [] (call-cc (fn [c] c))))) (funcall k :late))",
    )
    .expect_err("the out-of-domain re-entry must be refused");
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "the refusal must name the barrier: {message}"
    );
    assert!(
        message.contains(":c-callback"),
        "the refusal must carry the C callback face word: {message}"
    );
    match &error {
        EvalError::ContinuationBarrier { boundary, .. } => assert_eq!(boundary, ":c-callback"),
        other => panic!("expected the typed barrier rejection, got {other:?}"),
    }
}

#[test]
fn a_normal_c_callback_succeeds_and_errors_propagate() {
    let callback = Arc::new(
        CffiCallback::new(CffiCallbackDecl {
            name: "echo".into(),
            params: vec![CffiType::I32],
            returns: CffiType::I32,
            cross_thread: false,
        })
        .expect("callback declaration"),
    );
    let ctx = callback_context(callback);

    let value = bytecode::run_source(&ctx, "c-callback-normal", "(c-call (fn [x] (+ x 1)) 41)")
        .expect("a normal callback must not be refused");
    assert_eq!(value, Value::Integer(42));

    let error = bytecode::run_source(&ctx, "c-callback-error", "(c-call (fn [x] (car x)) 1)")
        .expect_err("the Zio error must propagate through the callback");
    assert!(
        format!("{error}").contains("type error"),
        "the original error must survive: {error}"
    );
}

#[test]
fn a_cross_thread_c_callback_is_rejected() {
    let callback = capture_callback();
    let moved = callback.clone();
    let kind = std::thread::spawn(move || match moved.ensure_calling_thread() {
        Err(error) => match error {
            EvalError::Cffi { kind, .. } => kind.to_string(),
            other => panic!("expected the typed CFFI rejection, got {other:?}"),
        },
        Ok(()) => panic!("cross-thread entry must be refused"),
    })
    .join()
    .expect("the probe thread must finish");
    assert_eq!(kind, "cross-thread");
}
