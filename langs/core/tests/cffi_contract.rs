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
use std::sync::atomic::{AtomicUsize, Ordering};

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::cffi::{
    BYTE_ORDER, CValue, CffiBinding, CffiCallback, CffiCallbackDecl, CffiFunctionDecl,
    CffiManifest, CffiOwnership, CffiParam, CffiRuntime, CffiType, FLOAT_FORMAT, OpaqueHandle,
    decode_c_string, encode_c_string, free_handle, invoke_c_callback,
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
        "(do (def k (c-call (fn () (call-cc (fn (c) c))))) (call k :late))",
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

    let value = bytecode::run_source(&ctx, "c-callback-normal", "(c-call (fn (x) (+ x 1)) 41)")
        .expect("a normal callback must not be refused");
    assert_eq!(value, Value::Integer(42));

    let error = bytecode::run_source(&ctx, "c-callback-error", "(c-call (fn (x) (car x)) 1)")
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

// ── contracts 9–11: the callable typed bridge ──────────────────────
//
// The manifest declares the ABI, the host supplies one compiled wrapper
// per declaration, and the runtime marshals declared Tier1 values only.
// Pointer <-> handle ownership lives in the runtime's token table; the
// value layout is unchanged.

#[cfg(not(any(target_os = "espidf", target_arch = "wasm32")))]
mod native {
    use super::*;
    use std::ffi::{c_char, c_void};
    use std::ptr::NonNull;

    // Concrete libc signatures: each wrapper below calls exactly one of
    // these, so no function pointer is erased or reinterpreted.
    unsafe extern "C" {
        fn strlen(text: *const c_char) -> usize;
        fn abs(value: i32) -> i32;
        fn malloc(size: usize) -> *mut c_void;
        fn free(pointer: *mut c_void);
    }

    fn manifest() -> CffiManifest {
        let mut manifest = CffiManifest::new("libc-native");
        manifest.functions.push(CffiFunctionDecl {
            name: "strlen".into(),
            symbol: "strlen".into(),
            params: vec![param("text", CffiType::CString)],
            returns: CffiType::U64,
            returns_ownership: CffiOwnership::Copy,
            release: None,
            capabilities: vec![],
        });
        manifest.functions.push(CffiFunctionDecl {
            name: "abs".into(),
            symbol: "abs".into(),
            params: vec![param("value", CffiType::I32)],
            returns: CffiType::I32,
            returns_ownership: CffiOwnership::Copy,
            release: None,
            capabilities: vec![],
        });
        manifest.functions.push(CffiFunctionDecl {
            name: "malloc".into(),
            symbol: "malloc".into(),
            params: vec![param("size", CffiType::U64)],
            returns: CffiType::OpaqueHandle("block".into()),
            returns_ownership: CffiOwnership::Owned,
            release: Some("free".into()),
            capabilities: vec![],
        });
        manifest.functions.push(CffiFunctionDecl {
            name: "free".into(),
            symbol: "free".into(),
            params: vec![CffiParam {
                name: "block".into(),
                ty: CffiType::OpaqueHandle("block".into()),
                ownership: CffiOwnership::Borrowed,
            }],
            returns: CffiType::Void,
            returns_ownership: CffiOwnership::Copy,
            release: None,
            capabilities: vec![],
        });
        manifest
    }

    fn runtime() -> Arc<CffiRuntime> {
        CffiRuntime::install(
            manifest(),
            &CapabilitySet::empty(),
            vec![
                CffiBinding::new("strlen", |call| {
                    let text = call.c_string(0)?;
                    let length = unsafe { strlen(text.as_ptr()) };
                    Ok(CValue::U64(length as u64))
                }),
                CffiBinding::new("abs", |call| Ok(CValue::I32(unsafe { abs(call.i32(0)?) }))),
                malloc_binding(),
                CffiBinding::new("free", |call| {
                    unsafe { free(call.handle_ptr(0)?) };
                    Ok(CValue::Void)
                }),
            ],
        )
        .expect("the libc manifest installs with complete typed wrappers")
    }

    /// ⑨ Real C functions run through the production `run_source`, with
    /// native allocation/free ownership on a declared opaque handle.
    #[test]
    fn typed_native_bindings_run_through_the_production_vm() {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
        runtime().bind_to(&ctx.env);

        assert_eq!(
            bytecode::run_source(&ctx, "cffi-strlen", "(strlen \"hello\")").expect("strlen"),
            Value::Integer(5)
        );
        assert_eq!(
            bytecode::run_source(&ctx, "cffi-abs", "(abs -7)").expect("abs"),
            Value::Integer(7)
        );

        let value = bytecode::run_source(&ctx, "cffi-malloc", "(malloc 8)").expect("malloc");
        let Value::OpaqueHandle(handle) = &value else {
            panic!("malloc must return an opaque handle: {value:?}");
        };
        assert_eq!(handle.kind(), "block");
        assert!(!handle.is_freed());

        // The handle crosses back into the concrete free(void*) wrapper.
        bytecode::run_source(
            &ctx,
            "cffi-free",
            "(do (def block (malloc 4)) (free block))",
        )
        .expect("free");

        // A second release is the typed use-after-free, refused at the
        // boundary before the wrapper runs again.
        let error = bytecode::run_source(
            &ctx,
            "cffi-free-again",
            "(do (def block (malloc 4)) (free block) (free block))",
        )
        .expect_err("second free");
        assert_cffi_kind(&error, "use-after-free");
        assert!(format!("{error}").contains("use-after-free"));

        // ⑩ Cross-boundary value errors are typed at the bridge.
        let error = bytecode::run_source(&ctx, "cffi-strlen-type", "(strlen 5)").expect_err("type");
        assert_cffi_kind(&error, "type");
        assert!(format!("{error}").contains("cannot cross"));
        let error =
            bytecode::run_source(&ctx, "cffi-abs-width", "(abs 3000000000)").expect_err("width");
        assert_cffi_kind(&error, "type");
        assert!(format!("{error}").contains("outside"));
        let error =
            bytecode::run_source(&ctx, "cffi-malloc-type", "(malloc \"eight\")").expect_err("type");
        assert_cffi_kind(&error, "type");
    }

    fn malloc_binding() -> CffiBinding {
        CffiBinding::new("malloc", |call| {
            let size = usize::try_from(call.u64(0)?)
                .map_err(|_| EvalError::cffi("type", "size does not fit usize"))?;
            let pointer = NonNull::new(unsafe { malloc(size) })
                .ok_or_else(|| EvalError::cffi("allocation", "malloc returned null"))?;
            call.own(pointer)
        })
    }

    fn failing_release_runtime() -> Arc<CffiRuntime> {
        let mut manifest = CffiManifest::new("libc-release-error");
        manifest.functions.push(CffiFunctionDecl {
            name: "malloc".into(),
            symbol: "malloc".into(),
            params: vec![param("size", CffiType::U64)],
            returns: CffiType::OpaqueHandle("block".into()),
            returns_ownership: CffiOwnership::Owned,
            release: Some("discard".into()),
            capabilities: vec![],
        });
        manifest.functions.push(CffiFunctionDecl {
            name: "discard".into(),
            symbol: "discard".into(),
            params: vec![CffiParam {
                name: "block".into(),
                ty: CffiType::OpaqueHandle("block".into()),
                ownership: CffiOwnership::Borrowed,
            }],
            returns: CffiType::Void,
            returns_ownership: CffiOwnership::Copy,
            release: None,
            capabilities: vec![],
        });
        CffiRuntime::install(
            manifest,
            &CapabilitySet::empty(),
            vec![
                malloc_binding(),
                CffiBinding::new("discard", |call| {
                    unsafe { free(call.handle_ptr(0)?) };
                    Err(EvalError::cffi(
                        "allocation",
                        "release failed after freeing",
                    ))
                }),
            ],
        )
        .expect("the failing-release manifest installs")
    }

    /// ⑭ A release consumes its handle at invocation entry: even a release
    /// wrapper that deallocates and then errors must not leave a live token
    /// for the freed pointer.
    #[test]
    fn a_failed_release_never_leaves_a_live_dangling_handle() {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
        failing_release_runtime().bind_to(&ctx.env);

        let error = bytecode::run_source(
            &ctx,
            "cffi-release-error",
            "(do (def block (malloc 4)) (try (discard block) (catch any nil)) (discard block))",
        )
        .expect_err("the second discard must be refused");
        assert_cffi_kind(&error, "use-after-free");
    }
}

fn gated_manifest() -> CffiManifest {
    let mut manifest = CffiManifest::new("gated");
    manifest.functions.push(CffiFunctionDecl {
        name: "fetch".into(),
        symbol: "gated_fetch".into(),
        params: vec![],
        returns: CffiType::I32,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![Capability::Network],
    });
    manifest
}

/// ⑪ The call-site gate reads the actual invoking engine: a zero-grant
/// context is refused before the C wrapper runs, a context holding the
/// grant calls through, and install itself stays fail-closed.
#[test]
fn an_ungranted_context_refuses_before_the_c_wrapper_runs() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let runtime = CffiRuntime::install(
        gated_manifest(),
        &CapabilitySet::with(Capability::Network),
        vec![CffiBinding::new("fetch", move |_call| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(CValue::I32(200))
        })],
    )
    .expect("the granted manifest installs");

    let denied_ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    runtime.bind_to(&denied_ctx.env);
    let error = bytecode::run_source(&denied_ctx, "cffi-denied", "(fetch)")
        .expect_err("an ungranted context must refuse");
    assert!(
        matches!(error, EvalError::CapabilityDenied { .. }),
        "the refusal must be the typed capability variant: {error:?}"
    );
    assert!(format!("{error}").contains("capability-denied: Network"));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the C wrapper must not run in a context without the grant"
    );

    // The same installed runtime serves a context that does hold the bit.
    let granted_ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    granted_ctx.set_capabilities(CapabilitySet::with(Capability::Network));
    runtime.bind_to(&granted_ctx.env);
    assert_eq!(
        bytecode::run_source(&granted_ctx, "cffi-granted", "(fetch)").expect("granted call"),
        Value::Integer(200)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let error = CffiRuntime::install(
        gated_manifest(),
        &CapabilitySet::empty(),
        vec![CffiBinding::new("fetch", move |_call| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(CValue::I32(0))
        })],
    )
    .expect_err("an ungranted manifest installs nothing");
    assert!(matches!(error, EvalError::CapabilityDenied { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// ⑫ Incomplete registration refuses the whole runtime; a declaration
/// name that would escape generated source never reaches the generator.
#[test]
fn incomplete_registration_and_unsafe_names_install_nothing() {
    let granted = CapabilitySet::with(Capability::FileRead);
    let manifest = sample_manifest();
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");

    let error = CffiRuntime::install(
        manifest.clone(),
        &granted,
        vec![
            CffiBinding::new("add", |_call| Ok(CValue::I32(0))),
            CffiBinding::new("greet", |_call| Ok(CValue::I32(0))),
            CffiBinding::new("open-db", |_call| Ok(CValue::Void)),
            // close-db is declared but unregistered.
        ],
    )
    .expect_err("a partial registration must refuse the whole install");
    assert_cffi_kind(&error, "registration");
    assert!(format!("{error}").contains("no typed host wrapper"));
    assert!(
        ctx.env.get_fn("add").is_none(),
        "a refused install binds nothing"
    );

    let complete = |extra: bool| {
        let mut bindings = vec![
            CffiBinding::new("add", |_call| Ok(CValue::I32(0))),
            CffiBinding::new("greet", |_call| Ok(CValue::I32(0))),
            CffiBinding::new("open-db", |_call| Ok(CValue::Void)),
            CffiBinding::new("close-db", |_call| Ok(CValue::Void)),
        ];
        if extra {
            bindings.push(CffiBinding::new("not-declared", |_call| Ok(CValue::Void)));
        }
        bindings
    };
    let error = CffiRuntime::install(manifest.clone(), &granted, complete(true))
        .expect_err("an undeclared registration must refuse");
    assert_cffi_kind(&error, "registration");
    assert!(format!("{error}").contains("does not declare"));
    assert!(ctx.env.get_fn("add").is_none());
    // Sanity: the same manifest with exactly its declared wrappers installs.
    CffiRuntime::install(manifest, &granted, complete(false)).expect("complete registration");

    let mut injected = CffiManifest::new("inject");
    injected.functions.push(CffiFunctionDecl {
        name: "evil".into(),
        symbol: "x); system(\"id\"); //".into(),
        params: vec![],
        returns: CffiType::Void,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![],
    });
    let error = injected
        .generate()
        .expect_err("a C symbol that closes the statement must be refused");
    assert_cffi_kind(&error, "manifest");
    assert!(format!("{error}").contains("identifier"));

    let mut injected = CffiManifest::new("inject");
    injected.functions.push(CffiFunctionDecl {
        name: "ok".into(),
        symbol: "ok".into(),
        params: vec![param("a) ; system(1", CffiType::I32)],
        returns: CffiType::Void,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![],
    });
    let error = injected
        .generate()
        .expect_err("a parameter name that closes the statement must be refused");
    assert_cffi_kind(&error, "manifest");

    let mut injected = CffiManifest::new("inject");
    injected.callbacks.push(CffiCallbackDecl {
        name: "tick); /*".into(),
        params: vec![],
        returns: CffiType::Void,
        cross_thread: false,
    });
    let error = injected
        .generate()
        .expect_err("a callback name that closes the typedef must be refused");
    assert_cffi_kind(&error, "manifest");

    let injected = CffiManifest::new("lib */ int main(void) { return 0; }");
    let error = injected
        .generate()
        .expect_err("a library name that closes the header comment must be refused");
    assert_cffi_kind(&error, "manifest");
}

/// ⑬ A handle kind has exactly one deallocator, and the declared release
/// must free the kind its owner returns.
#[test]
fn a_handle_kind_has_one_deallocator() {
    let owned = |name: &str, symbol: &str, kind: &str, release: &str| CffiFunctionDecl {
        name: name.into(),
        symbol: symbol.into(),
        params: vec![],
        returns: CffiType::OpaqueHandle(kind.into()),
        returns_ownership: CffiOwnership::Owned,
        release: Some(release.into()),
        capabilities: vec![],
    };
    let free = |name: &str, symbol: &str, kind: &str| CffiFunctionDecl {
        name: name.into(),
        symbol: symbol.into(),
        params: vec![CffiParam {
            name: "object".into(),
            ty: CffiType::OpaqueHandle(kind.into()),
            ownership: CffiOwnership::Borrowed,
        }],
        returns: CffiType::Void,
        returns_ownership: CffiOwnership::Copy,
        release: None,
        capabilities: vec![],
    };

    let mut manifest = CffiManifest::new("pair");
    manifest
        .functions
        .push(owned("open-a", "pair_open_a", "db", "close-a"));
    manifest
        .functions
        .push(owned("open-b", "pair_open_b", "db", "close-b"));
    manifest
        .functions
        .push(free("close-a", "pair_close_a", "db"));
    manifest
        .functions
        .push(free("close-b", "pair_close_b", "db"));
    let error = manifest
        .validate()
        .expect_err("two deallocators for one kind must be refused");
    assert_cffi_kind(&error, "ownership");
    assert!(format!("{error}").contains("exactly one deallocator"));

    let mut manifest = CffiManifest::new("pair");
    manifest
        .functions
        .push(owned("open-file", "pair_open_file", "file", "close-db"));
    manifest
        .functions
        .push(free("close-db", "pair_close_db", "db"));
    let error = manifest
        .validate()
        .expect_err("a release that frees another kind must be refused");
    assert_cffi_kind(&error, "ownership");
    assert!(format!("{error}").contains("owns kind"));
}
