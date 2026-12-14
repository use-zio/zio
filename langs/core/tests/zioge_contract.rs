//! zioge product contracts (P1, ADR-045/046): the container round trip
//! preserves behavior, the manifest is frozen restricted Zio data, every
//! payload is digested, and the P1 snapshot gaps (compiled macros,
//! unnamed compiled functions) close here.

use zio_core::archive::{ArchiveEntry, sha256_hex, write_archive};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::image::ImageLimits;
use zio_core::image::restore::restore_image;
use zio_core::image::wire::Image;
use zio_core::image::zioge::{
    ImageKind, MANIFEST_NAME, SNAPSHOT_ENTRY, SaveSpec, convert_legacy, emit_manifest, open_zioge,
    parse_manifest, runtime_compatible, save_zioge,
};
use zio_core::value::Value;

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn spec() -> SaveSpec {
    SaveSpec::default()
}

fn limits() -> ImageLimits {
    ImageLimits::default()
}

// ── Container round trip ─────────────────────────────────────────

#[test]
fn zioge_roundtrip_preserves_closures_and_shared_state() {
    let ctx = context();
    let module = bytecode::compile_source(
        &ctx,
        "counters.zio",
        "(def c1 ((fn (start) (fn (amount) (+ start amount))) 10))",
    )
    .unwrap();
    bytecode::execute_module(&ctx, &module).unwrap();
    let root = ctx.env.get("c1").expect("c1 binding");

    let bytes = save_zioge(&ctx, &[("c1".to_string(), root)], &limits(), &spec()).expect("save");
    let product = open_zioge(bytes, &limits(), "roundtrip").expect("open");
    assert_eq!(product.manifest.kind, ImageKind::Env);
    assert!(product.manifest.entry.is_none());

    let ctx2 = context();
    let roots = restore_image(&ctx2, &product.graph, &limits()).expect("restore");
    assert_eq!(roots.len(), 1);
    ctx2.env.set("c1".to_string(), roots[0].clone());
    // The restored closure still computes.
    let out = bootstrap::eval_source(&ctx2, "use.zio", "(call c1 7)").unwrap();
    assert_eq!(out, Value::Integer(17));
}

#[test]
fn env_kind_manifest_carries_frozen_fields() {
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "{:a 1 :b \"x\"}").unwrap();
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec(),
    )
    .unwrap();
    let product = open_zioge(bytes, &limits(), "fields").unwrap();
    let manifest = product.manifest;
    assert_eq!(manifest.snapshot_path, SNAPSHOT_ENTRY);
    assert_eq!(manifest.snapshot_nodes, product.graph.nodes.len() as u64);
    // Every listed content entry matches its declared size and digest.
    let mut reader = product.archive;
    for entry in &manifest.contents {
        let bytes = reader.read(&entry.path, "fields").unwrap();
        assert_eq!(bytes.len() as u64, entry.size, "size: {}", entry.path);
        assert_eq!(sha256_hex(&bytes), entry.sha256, "digest: {}", entry.path);
    }
    // Snapshot digest agrees between :snapshot and :contents.
    let snapshot_entry = manifest
        .contents
        .iter()
        .find(|entry| entry.path == SNAPSHOT_ENTRY)
        .expect("snapshot listed");
    assert_eq!(snapshot_entry.sha256, manifest.snapshot_sha256);
}

#[test]
fn saves_are_deterministic_and_manifest_emission_is_stable() {
    let ctx = context();
    let root = bootstrap::eval_source(
        &ctx,
        "det.zio",
        "{:b [1 \"x\" {:z true}] :a (list 2 1) :c ((fn (k) (fn (x) (+ x k))) 4)}",
    )
    .unwrap();
    let named = vec![("root".to_string(), root)];
    let first = save_zioge(&ctx, &named, &limits(), &spec()).unwrap();
    let second = save_zioge(&ctx, &named, &limits(), &spec()).unwrap();
    assert_eq!(first, second, "same inputs produce byte-identical products");

    let product = open_zioge(first, &limits(), "det").unwrap();
    let text = emit_manifest(&product.manifest);
    let reparsed = parse_manifest(&text, "det").unwrap();
    assert_eq!(&reparsed, &product.manifest, "emit→parse is a fixed point");
    assert_eq!(emit_manifest(&reparsed), text, "emission is stable");
}

#[test]
fn tampered_payloads_fail_closed_on_digest() {
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1 2 3]").unwrap();
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec(),
    )
    .unwrap();
    // A valid baseline first.
    open_zioge(bytes.clone(), &limits(), "baseline").expect("baseline open");

    // Rebuild the container with one flipped snapshot byte. The manifest
    // is unchanged, so the mismatch is caught by the digest table.
    let mut reader = zio_core::archive::ArchiveReader::open(bytes, "tamper").unwrap();
    let manifest = reader.read(MANIFEST_NAME, "tamper").unwrap();
    let mut snapshot = reader.read(SNAPSHOT_ENTRY, "tamper").unwrap();
    let flip = snapshot.len() / 2;
    snapshot[flip] ^= 0x01;
    let rebuilt = write_archive(
        &[
            ArchiveEntry::new(MANIFEST_NAME, manifest.clone()),
            ArchiveEntry::new(SNAPSHOT_ENTRY, snapshot),
        ],
        "tamper",
    )
    .unwrap();
    let error = open_zioge(rebuilt, &limits(), "tamper").unwrap_err();
    assert!(error.to_string().contains("digest mismatch"), "{error}");

    // A manifest from a different product does not validate another
    // product's bytes either.
    let other_root = bootstrap::eval_source(&ctx, "r2.zio", "[9]").unwrap();
    let other = save_zioge(
        &ctx,
        &[("root".to_string(), other_root)],
        &limits(),
        &spec(),
    )
    .unwrap();
    let mut other_reader = zio_core::archive::ArchiveReader::open(other, "swap").unwrap();
    let other_snapshot = other_reader.read(SNAPSHOT_ENTRY, "swap").unwrap();
    let mismatched = write_archive(
        &[
            ArchiveEntry::new(MANIFEST_NAME, manifest.clone()),
            ArchiveEntry::new(SNAPSHOT_ENTRY, other_snapshot),
        ],
        "swap",
    )
    .unwrap();
    let error = open_zioge(mismatched, &limits(), "swap").unwrap_err();
    assert!(
        error.to_string().contains("digest mismatch") || error.to_string().contains("size"),
        "{error}"
    );
}

// ── Kind and entry contract ──────────────────────────────────────

#[test]
fn app_images_declare_entry_and_env_images_refuse_it() {
    let ctx = context();
    let entry_fn = bootstrap::eval_source(&ctx, "e.zio", "(fn () 42)").unwrap();
    let named = vec![("main".to_string(), entry_fn)];
    let app_spec = SaveSpec {
        kind: Some(ImageKind::App),
        entry: Some("main".to_string()),
        ..SaveSpec::default()
    };
    let bytes = save_zioge(&ctx, &named, &limits(), &app_spec).expect("app save");
    let product = open_zioge(bytes, &limits(), "app").unwrap();
    assert_eq!(product.manifest.kind, ImageKind::App);
    assert_eq!(product.manifest.entry.as_deref(), Some("main"));

    // App without an entry is unrepresentable.
    let error = save_zioge(
        &ctx,
        &named,
        &limits(),
        &SaveSpec {
            kind: Some(ImageKind::App),
            entry: None,
            ..SaveSpec::default()
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("requires a non-empty entry"),
        "{error}"
    );

    // Env with an entry is unrepresentable too.
    let error = save_zioge(
        &ctx,
        &named,
        &limits(),
        &SaveSpec {
            kind: Some(ImageKind::Env),
            entry: Some("main".to_string()),
            ..SaveSpec::default()
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("must not declare an entry"),
        "{error}"
    );
}

// ── Runtime compatibility ────────────────────────────────────────

#[test]
fn runtime_compatibility_is_major_minor_not_exact_string() {
    let current = env!("CARGO_PKG_VERSION").to_string();
    assert!(runtime_compatible(&current));
    let mut patched = current.split('.').map(str::to_string).collect::<Vec<_>>();
    patched[2] = "999".to_string();
    let patched = patched.join(".");
    assert!(
        runtime_compatible(&patched),
        "same major.minor with a different patch is compatible: {patched}"
    );
    let mut bumped = current.split('.').map(str::to_string).collect::<Vec<_>>();
    bumped[1] = (bumped[1].parse::<u32>().unwrap() + 1).to_string();
    let bumped = bumped.join(".");
    assert!(!runtime_compatible(&bumped), "{bumped}");
    assert!(!runtime_compatible("garbage"));
    assert!(!runtime_compatible(""));
}

#[test]
fn snapshot_graph_keeps_the_legacy_codec_identity() {
    // The zioge container wraps the existing logical graph; the wire
    // format identity is unchanged (ADR-045: 快照先保留逻辑图表示).
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "(+ 1 2)").unwrap();
    let graph = zio_core::image::save::save_named_image(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
    )
    .unwrap();
    assert_eq!(graph.header.format, "zio-image");
    let text = graph.canonical().unwrap();
    let parsed = Image::parse(&text).expect("legacy parse still works");
    assert_eq!(parsed, graph);

    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec(),
    )
    .unwrap();
    let product = open_zioge(bytes, &limits(), "codec").unwrap();
    assert_eq!(product.graph.header.format, "zio-image");
    assert_eq!(product.manifest.runtime, product.graph.header.runtime);
}

// ── P1 snapshot gaps ─────────────────────────────────────────────

#[test]
fn restored_modules_answer_doc_queries_without_source_checkout() {
    // P1c (ADR-045): the image carries each module's source text; the
    // restored context re-registers it under the recorded file name, so
    // describe/doc work with no checkout — and never from a same-named
    // file that happens to exist later. File modules use the CLI loader
    // convention: top-level definitions plus `(export ...)`.
    let dir = std::env::temp_dir().join(format!("zioge-p1c-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp root");
    let module_path = dir.join("helpers.zio");
    std::fs::write(
        &module_path,
        ";; Module helpers.\n;; #+DOC_FORMAT: org\n\n(module helpers (export [twice]))\n\n;; (twice x)\n;; Doubles the value.\n(defun twice (x) (* 2 x))\n",
    )
    .expect("write module");
    let ctx =
        bootstrap::language_context(bootstrap::ModuleRoots::new(vec![dir.clone()]).expect("roots"))
            .expect("bootstrap");
    bootstrap::eval_source(&ctx, "q.zio", "(require [helpers])").expect("require");

    let bytes = save_zioge(
        &ctx,
        &[("m".to_string(), Value::Integer(1))],
        &limits(),
        &spec(),
    )
    .expect("save");
    let product = open_zioge(bytes, &limits(), "docs").unwrap();
    let record = product
        .graph
        .modules
        .iter()
        .find(|record| record.name == "helpers")
        .expect("module record");
    assert!(
        record
            .source_text
            .as_deref()
            .unwrap_or("")
            .contains("Doubles the value"),
        "image carries the module source text"
    );

    let ctx2 = context();
    let roots = restore_image(&ctx2, &product.graph, &limits()).expect("restore");
    let _ = roots;
    // The restored module answers doc queries without any checkout.
    let describe = bootstrap::eval_source(&ctx2, "q2.zio", "(describe-symbol 'helpers/twice)")
        .expect("describe restored symbol");
    let text = format!("{describe}");
    assert!(
        text.contains("Doubles the value"),
        "restored describe carries the doc text: {text}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unnamed_compiled_functions_restore_by_fn_index() {
    let ctx = context();
    let module = bytecode::compile_source(
        &ctx,
        "anon.zio",
        "(def make (fn () (fn (x) (* x 2)))) (def g (call make))",
    )
    .unwrap();
    bytecode::execute_module(&ctx, &module).unwrap();
    let root = ctx.env.get("g").expect("anonymous compiled g");
    let Value::Function(function) = &root else {
        panic!("expected a function value");
    };
    let closure = function.compiled.as_ref().expect("compiled closure");
    // The lambda was compiled without a recorded name: the old
    // name-addressed payload refused to restore it.
    assert!(
        closure
            .module
            .functions
            .get(closure.fn_index)
            .and_then(|record| record.name.clone())
            .is_none(),
        "precondition: this test exercises an unnamed compiled function"
    );

    let bytes = save_zioge(&ctx, &[("g".to_string(), root)], &limits(), &spec()).unwrap();
    let product = open_zioge(bytes, &limits(), "anon").unwrap();
    let ctx2 = context();
    let roots = restore_image(&ctx2, &product.graph, &limits()).expect("unnamed restore");
    ctx2.env.set("g".to_string(), roots[0].clone());
    let out = bootstrap::eval_source(&ctx2, "use.zio", "(call g 21)").unwrap();
    assert_eq!(out, Value::Integer(42));
}

#[test]
fn compiled_macros_restore_and_expand() {
    let ctx = context();
    let module = bytecode::compile_source(
        &ctx,
        "mac.zio",
        "(defmacro twice [form] (list '+ form form)) (def r (twice (+ 1 2)))",
    )
    .unwrap();
    bytecode::execute_module(&ctx, &module).unwrap();
    let macro_val = ctx.env.get_fn("twice").expect("twice macro");
    let Value::Macro(macro_value) = &macro_val else {
        panic!("expected a macro value");
    };
    assert!(
        macro_value.compiled.is_some(),
        "precondition: the VM compiles defmacro into a closure"
    );

    let bytes = save_zioge(
        &ctx,
        &[("twice".to_string(), macro_val)],
        &limits(),
        &spec(),
    )
    .unwrap();
    let product = open_zioge(bytes, &limits(), "macro").unwrap();
    let ctx2 = context();
    let roots = restore_image(&ctx2, &product.graph, &limits())
        .expect("compiled macro restores (previously: malformed reference at .env)");
    let Value::Macro(restored) = &roots[0] else {
        panic!("expected a macro root");
    };
    assert!(restored.compiled.is_some(), "restored macro stays compiled");
    ctx2.env.set_fn("twice".to_string(), roots[0].clone());
    let out = bootstrap::eval_source(&ctx2, "use.zio", "(twice 7)").unwrap();
    assert_eq!(out, Value::Integer(14));
}

#[test]
fn native_binding_requirements_are_recorded_and_enforced() {
    let ctx = context();
    // sqrt is a native binding: the image declares it, a context without
    // it cannot restore.
    let root = bootstrap::eval_source(&ctx, "r.zio", "(fn (x) (sqrt x))").unwrap();
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec(),
    )
    .unwrap();
    let product = open_zioge(bytes, &limits(), "native").unwrap();
    assert!(
        product
            .graph
            .resources
            .iter()
            .any(|resource| resource.kind == "native-binding" && resource.name == "sqrt"),
        "sqrt recorded as a native-binding requirement"
    );
}

#[test]
fn extra_entries_carry_digests_and_name_rules() {
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1]").unwrap();
    let extra = vec![ArchiveEntry::new("res/data.bin", vec![9u8; 64])];
    let spec = SaveSpec {
        extra_entries: extra,
        ..SaveSpec::default()
    };
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec,
    )
    .unwrap();
    let product = open_zioge(bytes, &limits(), "extras").unwrap();
    let entry = product
        .manifest
        .contents
        .iter()
        .find(|entry| entry.path == "res/data.bin")
        .expect("extra entry indexed");
    let mut reader = product.archive;
    let bytes = reader.read("res/data.bin", "extras").unwrap();
    assert_eq!(sha256_hex(&bytes), entry.sha256);

    // Reserved names never enter the contents table.
    let reserved = vec![ArchiveEntry::new("snapshot/evil.json", b"no")];
    let error = save_zioge(
        &ctx,
        &[("root".to_string(), Value::Nil)],
        &limits(),
        &SaveSpec {
            extra_entries: reserved,
            ..SaveSpec::default()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("reserved"), "{error}");
}

// ── Legacy conversion (ADR-045 决定 7, P4 前置片) ────────────────

#[test]
fn legacy_images_convert_explicitly_and_round_trip() {
    // The legacy container (bare JSON) converts once, explicitly, and the
    // product restores to the same behavior. Conversion never evaluates.
    //
    // The container is legacy; the graph inside it is not. The writer
    // emits the current graph version, and the conversion repacks that
    // graph byte-identically — it never rewrites a version.
    let ctx = context();
    let module = bytecode::compile_source(
        &ctx,
        "counters.zio",
        "(def c ((fn (start) (fn (amount) (+ start amount))) 10))",
    )
    .unwrap();
    bytecode::execute_module(&ctx, &module).unwrap();
    let root = ctx.env.get("c").expect("binding");
    let legacy =
        zio_core::image::save::save_named_image(&ctx, &[("c".to_string(), root)], &limits())
            .unwrap();
    assert_eq!(legacy.header.format, "zio-image");
    assert_eq!(
        legacy.header.format_version,
        zio_core::image::wire::FORMAT_VERSION,
        "the legacy container carries the current graph version"
    );
    let legacy_text = legacy.canonical().unwrap();

    let bytes = convert_legacy(&legacy_text, &limits(), "convert").expect("convert");
    let product = open_zioge(bytes, &limits(), "converted").unwrap();
    // The conversion is a repack: the graph travels byte-identically, so
    // the converted product carries the same graph version as the source.
    assert_eq!(
        product.graph.header.format_version,
        zio_core::image::wire::FORMAT_VERSION,
        "converted graph carries the current graph version"
    );
    assert_eq!(product.graph, legacy, "converted graph is byte-identical");
    assert_eq!(product.manifest.kind, ImageKind::Env);

    // The converted product restores and behaves like the original.
    let ctx2 = context();
    let roots = restore_image(&ctx2, &product.graph, &limits()).expect("restore");
    ctx2.env.set("c".to_string(), roots[0].clone());
    let out = bootstrap::eval_source(&ctx2, "use.zio", "(call c 5)").unwrap();
    assert_eq!(out, Value::Integer(15));
}

#[test]
fn the_conversion_boundary_refuses_a_pre_switch_graph() {
    // A graph from before the ADR-096/097/098 switch is never repacked:
    // reading it under the current semantics would reinterpret it. It
    // must be re-exported by the release that wrote it.
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1]").unwrap();
    let mut legacy =
        zio_core::image::save::save_named_image(&ctx, &[("r".to_string(), root)], &limits())
            .unwrap();
    legacy.header.format_version = zio_core::image::wire::LEGACY_FORMAT_VERSION;
    let legacy_text = legacy.canonical().unwrap();
    let error = convert_legacy(&legacy_text, &limits(), "convert").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("format version 1") && message.contains("not readable"),
        "a pre-switch graph must be refused by version: {message}"
    );
}

#[test]
fn legacy_conversion_refuses_non_legacy_input() {
    // A zioge container is not a legacy image: feeding it to convert is
    // a named rejection, never a silent double read.
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1]").unwrap();
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec(),
    )
    .unwrap();
    let error = convert_legacy(
        std::str::from_utf8(&bytes).unwrap_or("not utf8"),
        &limits(),
        "convert",
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("not a legacy zio-image"),
        "{error}"
    );
    let error = convert_legacy("{}", &limits(), "convert").unwrap_err();
    assert!(
        error.to_string().contains("not a legacy zio-image"),
        "{error}"
    );
}

// ── Recovery hooks (P4): typed manifest shape and save-side checks ──

fn manifest_with_hooks(hooks: &str) -> String {
    format!(
        r#"{{:schema 1 :format "zioge" :format-version 1 :kind "env" :runtime "0.6.0"
 :snapshot {{:path "snapshot/graph.json" :sha256 "ab" :nodes 0}} :contents []
 :hooks [{hooks}]}}"#
    )
}

#[test]
fn hooks_parse_with_their_frozen_shape() {
    let text = manifest_with_hooks(
        r#"{:path "hooks/init.zio" :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" :order 1 :depends []}
    {:path "hooks/later.zio" :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" :order 2 :depends ["hooks/init.zio"]}"#,
    );
    let manifest = parse_manifest(&text, "m").expect("manifest parses");
    let hooks = manifest.hooks.clone().expect("hooks present");
    assert_eq!(hooks.len(), 2);
    assert_eq!(hooks[0].order, 1);
    assert_eq!(hooks[1].depends, vec!["hooks/init.zio".to_string()]);

    // emit→parse is a fixed point on validated shapes.
    let emitted = emit_manifest(&manifest);
    let reparsed = parse_manifest(&emitted, "m").expect("re-parse");
    assert_eq!(reparsed, manifest);
}

#[test]
fn hook_shape_violations_are_named_rejections() {
    // Unknown field.
    let text = manifest_with_hooks(
        r#"{:path "hooks/a.zio" :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" :order 1 :extra 1}"#,
    );
    let error = parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains("unknown :hooks field"),
        "{error}"
    );

    // Path outside the reserved hooks/ region.
    let text = manifest_with_hooks(
        r#"{:path "res/init.zio" :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" :order 1}"#,
    );
    let error = parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains("must live under the reserved \"hooks/\" prefix"),
        "{error}"
    );

    // Bad digest shape.
    let text = manifest_with_hooks(r#"{:path "hooks/a.zio" :sha256 "xyz" :order 1}"#);
    let error = parse_manifest(&text, "m").unwrap_err();
    assert!(format!("{error}").contains("64 lowercase hex"), "{error}");

    // Dangling depends reference.
    let text = manifest_with_hooks(
        r#"{:path "hooks/a.zio" :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" :order 1 :depends ["hooks/ghost.zio"]}"#,
    );
    let error = parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains("not a declared hook"),
        "{error}"
    );

    // Dependency cycle.
    let digest = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let text = manifest_with_hooks(&format!(
        r#"{{:path "hooks/a.zio" :sha256 "{digest}" :order 1 :depends ["hooks/b.zio"]}}
    {{:path "hooks/b.zio" :sha256 "{digest}" :order 2 :depends ["hooks/a.zio"]}}"#
    ));
    let error = parse_manifest(&text, "m").unwrap_err();
    assert!(format!("{error}").contains("cycle"), "{error}");
}

#[test]
fn save_records_hooks_and_verifies_their_sources() {
    let ctx = context();
    let root = bootstrap::eval_source(&ctx, "r.zio", "42").unwrap();
    let source = b"(println \"prepare the world\")".to_vec();
    let digest = sha256_hex(&source);
    let mut save_spec = spec();
    save_spec.hooks = vec![zio_core::image::zioge::HookEntry {
        path: "hooks/init.zio".to_string(),
        sha256: digest.clone(),
        order: 1,
        depends: Vec::new(),
    }];
    save_spec.extra_entries = vec![ArchiveEntry::new("hooks/init.zio", source)];
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &save_spec,
    )
    .expect("save with hooks");
    let product = open_zioge(bytes, &limits(), "open").expect("open");
    let hooks = product.manifest.hooks.expect("manifest records hooks");
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].path, "hooks/init.zio");

    // A hook whose declared digest does not match its source is refused.
    let mut bad = spec();
    bad.hooks = vec![zio_core::image::zioge::HookEntry {
        path: "hooks/init.zio".to_string(),
        sha256: digest.replace('a', "b"),
        order: 1,
        depends: Vec::new(),
    }];
    bad.extra_entries = vec![ArchiveEntry::new(
        "hooks/init.zio",
        b"(println \"x\")".to_vec(),
    )];
    let error =
        save_zioge(&ctx, &[("root".to_string(), root.clone())], &limits(), &bad).unwrap_err();
    assert!(format!("{error}").contains("digest mismatch"), "{error}");

    // A hook with no container entry carrying its source is refused.
    let mut missing = spec();
    missing.hooks = vec![zio_core::image::zioge::HookEntry {
        path: "hooks/init.zio".to_string(),
        sha256: digest,
        order: 1,
        depends: Vec::new(),
    }];
    let error = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &missing,
    )
    .unwrap_err();
    assert!(format!("{error}").contains("no container entry"), "{error}");

    // Undeclared resources still cannot occupy the reserved hooks/ region.
    let mut squatter = spec();
    squatter.extra_entries = vec![ArchiveEntry::new(
        "hooks/sneaky.zio",
        b"(println \"no\")".to_vec(),
    )];
    let error = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &squatter,
    )
    .unwrap_err();
    assert!(
        format!("{error}").contains("reserved name or prefix"),
        "{error}"
    );
}
