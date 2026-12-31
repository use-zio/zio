//! M00 image graph contracts: identity, shared cells and reference
//! boundaries. These tests pin the encodable runtime graph — the format
//! premise for M01 save/restore — not a recursive JSON value copy.

use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::image::{self, ImageLimits};
use zio_core::value::Value;

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn encode(roots: &[Value]) -> zio_core::image::wire::Image {
    image::encode_graph(roots, &ImageLimits::default()).expect("encode")
}

// ── Savability rules ─────────────────────────────────────────────

#[test]
fn pure_values_encode_without_reference_nodes() {
    let image = encode(&[
        Value::Integer(1),
        Value::String("a".into()),
        Value::Boolean(true),
    ]);
    assert_eq!(image.header.format, "zio-image");
    assert_eq!(image.roots.len(), 3);
    // Scalars are self-contained: no env/function/resource records.
    assert!(
        image
            .nodes
            .iter()
            .all(|n| matches!(n.kind.as_str(), "integer" | "string" | "boolean"))
    );
    assert!(image.resources.is_empty());
}

#[test]
fn native_bindings_record_registration_never_counter_ids() {
    let native = zio_core::value::NativeFn::new("test-binding", |_args, _| Ok(Value::Nil));
    let image = encode(&[Value::NativeFunction(Arc::new(native))]);
    let node = image
        .nodes
        .iter()
        .find(|n| n.kind == "native")
        .expect("native node");
    let name = node.payload["name"].as_str().expect("name");
    assert_eq!(name, "test-binding");
    assert_eq!(
        image.resources,
        vec![zio_core::image::wire::ResourceRequirement {
            kind: "native-binding".into(),
            name: "test-binding".into(),
            path: "roots[0]".into(),
        }]
    );
    // The process-lifetime counter id must not leak into the format.
    let canonical = image.canonical().expect("canonical");
    assert!(
        !canonical.contains("\"id\":1"),
        "counter id leaked: {canonical}"
    );
}

#[test]
fn active_futures_and_channels_are_rejected_by_name() {
    let future = Value::Future(zio_core::gc::Gc::new(zio_core::value::FutureCell::new()));
    let error = image::encode_graph(&[future], &ImageLimits::default()).unwrap_err();
    assert!(error.to_string().contains("future"), "{error}");
    let channel = zio_core::value::ChannelPair::new(None);
    let error = image::encode_graph(
        &[Value::Channel(zio_core::gc::Gc::new(channel))],
        &ImageLimits::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("channel"), "{error}");
}

// ── Identity and sharing ─────────────────────────────────────────

#[test]
fn one_environment_referenced_twice_is_one_node() {
    // (fn (make-adder 10)) evaluated twice shares the adder environment.
    let ctx = context();
    let adder = bootstrap::eval_source(&ctx, "adder.zio", "((fn (k) (fn (x) (+ x k))) 10)")
        .expect("adder closure");
    let Value::Function(inner) = adder else {
        panic!("expected closure");
    };
    let outer = inner.env.clone();
    // Two references to the same closure plus one distinct closure with
    // the same environment.
    let image = encode(&[
        Value::Function(inner.clone()),
        Value::Function(inner),
        Value::Function(zio_core::gc::Gc::new(zio_core::value::Function {
            params: zio_core::im::Vector::new(),
            rest_param: None,
            body: zio_core::sexp::Sexp::Nil,
            env: outer.clone(),
            compiled: None,
            doc: Default::default(),
            definition_site: Default::default(),
        })),
    ]);
    let env_nodes: Vec<_> = image.nodes.iter().filter(|n| n.kind == "env").collect();
    let function_nodes: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "function")
        .collect();
    assert_eq!(env_nodes.len(), 1, "shared env must intern to one node");
    assert_eq!(function_nodes.len(), 2, "the cloned closure interns once");
    let env_id = env_nodes[0].id;
    for function in &function_nodes {
        assert_eq!(function.payload["env"], ref_id(env_id));
    }
}

#[test]
fn distinct_environments_with_equal_contents_are_not_merged() {
    let ctx = context();
    let first = bootstrap::eval_source(&ctx, "a.zio", "((fn (k) (fn (x) (+ x k))) 10)").unwrap();
    let second = bootstrap::eval_source(&ctx, "b.zio", "((fn (k) (fn (x) (+ x k))) 10)").unwrap();
    let image = encode(&[first, second]);
    assert_eq!(
        image.nodes.iter().filter(|n| n.kind == "env").count(),
        2,
        "equal envs are distinct identity nodes"
    );
}

#[test]
fn shared_mutable_buffer_is_one_cell() {
    let buffer = Value::Buffer(Arc::new(parking_lot::Mutex::new(b"abc".to_vec())));
    let image = encode(&[buffer.clone(), buffer]);
    let buffers: Vec<_> = image.nodes.iter().filter(|n| n.kind == "buffer").collect();
    assert_eq!(buffers.len(), 1, "buffer identity is the shared cell");
    assert_eq!(buffers[0].payload["bytes"], serde_json::json!([97, 98, 99]));
}

#[test]
fn cyclic_environment_terminates_with_mutual_refs() {
    // A let-bound f mutated to a fn that reads f: env → fn → env.
    let ctx = context();
    let cyclic = bootstrap::eval_source(
        &ctx,
        "cycle.zio",
        "((fn () (let ((f nil)) (do (set! f (fn () f)) f))))",
    )
    .expect("cyclic closure");
    let image = encode(&[cyclic]);
    let envs: Vec<_> = image.nodes.iter().filter(|n| n.kind == "env").collect();
    let fns: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "function")
        .collect();
    assert_eq!(envs.len(), 1);
    assert_eq!(fns.len(), 1);
    assert_eq!(envs[0].payload["bindings"]["f"], ref_id(fns[0].id));
    assert_eq!(fns[0].payload["env"], ref_id(envs[0].id));
}

#[test]
fn every_instance_is_one_node_and_an_alias_shares_it() {
    // ADR-087 决定 3: every instance carries a unique identity, so a
    // live instance is exactly one graph node however many roots reach
    // it, and an alias of that instance is the SAME node.
    let class = zio_core::gc::Gc::new(zio_core::zos::object::Class {
        version: None,
        name: "Box".into(),
        superclasses: Vec::new(),
        slots: Vec::new(),
        cpl: vec!["Box".into()],
        shared: Default::default(),
        doc: Default::default(),
        metaclass: Default::default(),
        sealed: false,
    });
    let first = zio_core::value::ZosInstance::new(class.clone());
    let second = zio_core::value::ZosInstance::new(class);
    let first_value = Value::object(Box::new(first));
    let alias = first_value.clone();
    let image = encode(&[first_value, alias, Value::object(Box::new(second))]);
    let objects: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "instance")
        .collect();
    assert_eq!(
        objects.len(),
        2,
        "the alias shares the first instance's node; the second instance is its own"
    );
}

#[test]
fn a_restored_instance_is_a_fresh_object_with_the_saved_label() {
    // The id an image records is the object's PERSISTENT label (its
    // name across runs). The run identity is always fresh, so two
    // restores of one image are two distinct live objects — while the
    // aliases inside one image share one node.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "identity.zio",
        "(defclass Box () ((n :init 1)))\n\
         (def b (make-instance 'Box))\n\
         (set-slot! b :n 5)\n\
         [b b]",
    )
    .expect("roots");
    let Value::Vector(items) = &roots else {
        panic!("expected a vector of roots");
    };
    assert!(
        same_object(&items[0], &items[1]),
        "the two roots are the same live object"
    );
    let image = encode(&[items[0].clone()]);
    let instances: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "instance")
        .collect();
    assert_eq!(instances.len(), 1, "the alias shares one node");

    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let ctx3 = context();
    let restored_again =
        restore::restore_image(&ctx3, &image, &ImageLimits::default()).expect("restore again");
    assert!(
        !same_object(&restored[0], &restored_again[0]),
        "two restores are two distinct live objects"
    );
    let Value::Object(cell) = &restored[0] else {
        panic!("expected an object");
    };
    let instance = cell
        .inner()
        .as_any()
        .downcast_ref::<zio_core::value::ZosInstance>()
        .expect("an instance");
    assert_eq!(
        instance.header.persistent_id,
        instances[0].payload["identity"].as_u64(),
        "the persistent label survives the round trip"
    );
}

#[test]
fn a_restored_graph_keeps_its_aliases_values_and_shared_slots() {
    // The restore must reproduce what the save recorded: the two roots
    // are the SAME live object again, the written instance slot value
    // survives, and the class-shared value survives.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "graph.zio",
        "(defclass Counter () ((n :init 1) (total :init 0 :scope :class)))\n\
         (def c (make-instance 'Counter))\n\
         (set-slot! c :n 5)\n\
         (set-slot! c :total 9)\n\
         [c c]",
    )
    .expect("roots");
    let Value::Vector(items) = &roots else {
        panic!("expected a vector of roots");
    };
    // TWO roots into the graph — the alias must survive the round trip.
    let image = encode(&[items[0].clone(), items[1].clone()]);
    let instances: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "instance")
        .collect();
    assert_eq!(instances.len(), 1, "the alias shares one node");

    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(restored.len(), 2, "both roots came back");
    assert!(
        same_object(&restored[0], &restored[1]),
        "the two restored roots are the same live object"
    );
    let instance = instance_of(&restored[0]);
    assert_eq!(
        instance.slots.borrow().get("n"),
        Some(&Value::Integer(5)),
        "the written instance slot value survived"
    );
    // The class-shared value lives on the class node, not the instance.
    let shared = instance.header.class.shared.borrow().get("total").cloned();
    assert_eq!(
        shared,
        Some(Value::Integer(9)),
        "the class-shared value survived"
    );
}

#[test]
fn a_self_referencing_instance_survives_the_round_trip() {
    // `(set-slot! b :next b)` closes a cycle through the instance's own
    // slots. The image must record it and the restore must rebuild it —
    // not produce an image the restore cannot open.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "cycle.zio",
        "(defclass Node () ((next :init 0)))\n\
         (def b (make-instance 'Node))\n\
         (set-slot! b :next b)\n\
         b",
    )
    .expect("roots");
    let image = encode(std::slice::from_ref(&roots));
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let instance = instance_of(&restored[0]);
    let next = instance.slots.borrow().get("next").cloned();
    assert!(
        matches!(&next, Some(Value::Object(cell))
        if zio_core::gc::ptr_eq(cell, match &restored[0] {
            Value::Object(cell) => cell,
            _ => unreachable!(),
        })),
        "the restored instance points at itself"
    );
}

#[test]
fn a_class_shared_slot_may_hold_an_instance_of_that_class() {
    // Class → Instance → Class: the shared storage holds an instance of
    // the very class that owns it.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "classcycle.zio",
        "(defclass Holder () ((self :scope :class :arg :self)))\n\
         (def h (make-instance 'Holder :self (make-instance 'Holder)))\n\
         h",
    )
    .expect("roots");
    let image = encode(std::slice::from_ref(&roots));
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let instance = instance_of(&restored[0]);
    let held = instance.header.class.shared.borrow().get("self").cloned();
    assert!(
        matches!(&held, Some(Value::Object(_))),
        "the shared storage still holds an instance: {held:?}"
    );
}

#[test]
fn encoding_the_same_live_graph_twice_produces_the_same_image() {
    // The node numbers follow the encoding order, so the order must be
    // deterministic — the class-shared map is sorted by slot name for
    // exactly this reason.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "determinism.zio",
        "(defclass Multi () ((a :init 1 :scope :class) (b :init 2 :scope :class)\n\
                           (c :init 3 :scope :class)))\n\
         (def m (make-instance 'Multi))\n\
         m",
    )
    .expect("roots");
    let first = encode(std::slice::from_ref(&roots))
        .canonical()
        .expect("canonical");
    let second = encode(std::slice::from_ref(&roots))
        .canonical()
        .expect("canonical");
    assert_eq!(first, second, "the same live graph encodes identically");
}

/// The instance behind an object value.
fn instance_of(value: &Value) -> &zio_core::value::ZosInstance {
    let Value::Object(cell) = value else {
        panic!("expected an object");
    };
    cell.inner()
        .as_any()
        .downcast_ref::<zio_core::value::ZosInstance>()
        .expect("an instance")
}

/// Whether two values are the same live object (ADR-087 决定 3: the
/// run identity is what makes an object the object it is).
fn same_object(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => zio_core::gc::ptr_eq(a, b),
        _ => false,
    }
}

#[test]
fn restored_generic_functions_keep_their_distinct_identities() {
    // `GFObject::new` mints a unique identity. A restore must do the
    // same: two distinct generic functions of the same class must not
    // collapse into one equality/hash key.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "gfs.zio",
        "(defgeneric one (x))\n\
         (defgeneric two (x))\n\
         [#'one #'two]",
    )
    .expect("roots");
    let Value::Vector(items) = &roots else {
        panic!("expected a vector of roots");
    };
    assert!(
        !same_object(&items[0], &items[1]),
        "two live GFs are distinct"
    );
    let image = encode(&[items[0].clone(), items[1].clone()]);
    let nodes: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "generic-function")
        .collect();
    assert_eq!(nodes.len(), 2, "two GFs are two graph nodes");

    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(restored.len(), 2);
    assert!(
        !same_object(&restored[0], &restored[1]),
        "two restored GFs are distinct live objects"
    );
    assert_ne!(
        restored[0], restored[1],
        "the GF identity is part of its equality — they must not compare equal"
    );
    // The keys are restored object values: `Hash` reads the identity minted at
    // construction (plus the class name), which cannot change while they key
    // the set — that identity is exactly what the assertion checks.
    #[allow(clippy::mutable_key_type)]
    let mut keys = std::collections::HashSet::new();
    keys.insert(restored[0].clone());
    keys.insert(restored[1].clone());
    assert_eq!(keys.len(), 2, "two restored GFs are two hash keys");
}

#[test]
fn compiled_functions_reference_their_module_once() {
    let ctx = context();
    let module = bytecode::compile_source(&ctx, "mod.zio", "(defun f (x) (* x x)) (f 3)").unwrap();
    let result = bytecode::execute_module(&ctx, &module).expect("run");
    let _ = result;
    // Take the compiled function value out of the module's global install.
    let function = ctx.env.get_fn("f").expect("compiled f");
    let Value::Function(function) = function else {
        panic!("expected compiled function");
    };
    assert!(function.compiled.is_some());
    // The same compiled closure twice: one function node, one module node.
    let image = encode(&[Value::Function(function.clone()), Value::Function(function)]);
    let modules: Vec<_> = image.nodes.iter().filter(|n| n.kind == "module").collect();
    let fns: Vec<_> = image
        .nodes
        .iter()
        .filter(|n| n.kind == "function")
        .collect();
    assert_eq!(
        modules.len(),
        1,
        "module artifact is referenced, not copied"
    );
    assert_eq!(fns.len(), 1, "the closure interns to one node");
    assert_eq!(fns[0].payload["module"], ref_id(modules[0].id));
    assert_eq!(fns[0].payload["function"], "f");
}

// ── Determinism and limits ───────────────────────────────────────

#[test]
fn encoding_is_deterministic_across_runs() {
    let ctx = context();
    let value = bootstrap::eval_source(
        &ctx,
        "det.zio",
        "{:b [1 \"x\" {:z true}] :a (list 2 1) :c ((fn (k) (fn (x) (+ x k))) 4)}",
    )
    .unwrap();
    let first = encode(std::slice::from_ref(&value)).canonical().unwrap();
    let second = encode(std::slice::from_ref(&value)).canonical().unwrap();
    assert_eq!(first, second);
}

#[test]
fn limits_reject_unbounded_graphs_with_named_errors() {
    // Pure nesting is bounded by an explicit depth budget: recursion must
    // stop before the test stack is at risk (deep Values already overflow
    // plain drop, the known quoted-list runtime limit).
    let deep: Value = (0..300).fold(Value::Nil, |acc, _| {
        Value::from_spine(Arc::new(vec![acc].into()))
    });
    let budget = ImageLimits {
        max_depth: 8,
        ..ImageLimits::default()
    };
    let error = image::encode_graph(&[deep], &budget).unwrap_err();
    assert!(error.to_string().contains("nesting limit"), "{error}");

    // Node budget trips without deep recursion: many sibling roots.
    let roots: Vec<Value> = (0..64).map(|i| Value::Integer(i)).collect();
    let tight = ImageLimits {
        max_nodes: 16,
        ..ImageLimits::default()
    };
    let error = image::encode_graph(&roots, &tight).unwrap_err();
    assert!(error.to_string().contains("node limit"), "{error}");
}

// ── Wire validation ──────────────────────────────────────────────

#[test]
fn wire_rejects_unknown_kind_orphan_ref_duplicate_id_and_mismatch() {
    let valid = encode(&[Value::Integer(1)]).canonical().unwrap();

    let unknown = valid.replace("\"kind\":\"integer\"", "\"kind\":\"blob\"");
    let error = image::wire::Image::parse(&unknown).unwrap_err();
    assert!(error.to_string().contains("unknown node kind"), "{error}");

    let mut image = encode(&[Value::from_spine(Arc::new(vec![Value::Integer(1)].into()))]);
    // Point the list's element at a missing node.
    let list_id = image.nodes.iter().find(|n| n.kind == "list").unwrap().id;
    image.nodes[list_id].payload["items"] = serde_json::json!([{ "$ref": 999 }]);
    let error = image.validate(&ImageLimits::default()).unwrap_err();
    assert!(error.to_string().contains("reference"), "{error}");

    let mut bad = encode(&[Value::Integer(1)]);
    bad.nodes.insert(
        0,
        zio_core::image::wire::Node {
            id: 0,
            kind: "integer".into(),
            payload: serde_json::json!({ "value": 9 }),
        },
    );
    let error = bad.validate(&ImageLimits::default()).unwrap_err();
    assert!(error.to_string().contains("duplicate node id"), "{error}");

    // A scalar kind carrying a reference payload is a named mismatch.
    let mut mismatched = encode(&[Value::Integer(1)]);
    mismatched.nodes[0].kind = "string".into();
    let error = mismatched.validate(&ImageLimits::default()).unwrap_err();
    assert!(error.to_string().contains("payload"), "{error}");
}

#[test]
fn wire_rejects_wrong_format_and_version() {
    let valid = encode(&[Value::Nil]).canonical().unwrap();
    let wrong = valid.replace("\"format\":\"zio-image\"", "\"format\":\"zio-blob\"");
    assert!(image::wire::Image::parse(&wrong).is_err());

    // The image FORMAT version is its own axis (WireGate), separate from
    // the product version in `runtime`: the current format is 2, and an
    // old version-1 image is refused by name instead of being silently
    // re-read under the post-switch interpretation (ADR-096/098 旧制品).
    let current = format!("\"format_version\":{}", image::wire::FORMAT_VERSION);
    assert_eq!(
        image::wire::FORMAT_VERSION,
        2,
        "the switch's image format is version 2"
    );
    let old = valid.replacen(&current, "\"format_version\":1", 1);
    let error = image::wire::Image::parse(&old).unwrap_err().to_string();
    assert!(
        error.contains("format version 1") && error.contains("not readable"),
        "old image must be refused by version: {error}"
    );
    let future = valid.replacen(&current, "\"format_version\":99", 1);
    assert!(image::wire::Image::parse(&future).is_err());

    // The two axes are independent: the structural parse never judges the
    // product version (restore does that), so a foreign `runtime` string
    // still parses while a wrong format version never does.
    let product_axis = valid.replacen(
        &format!("\"runtime\":\"{}\"", env!("CARGO_PKG_VERSION")),
        "\"runtime\":\"9.9.9\"",
        1,
    );
    assert!(
        image::wire::Image::parse(&product_axis).is_ok(),
        "the format gate must not decide the product version axis"
    );
}

#[test]
fn named_roots_round_trip_and_validate() {
    let ctx1 = context();
    let roots = bootstrap::eval_source(&ctx1, "named.zio", "[42 \"session\"]").expect("roots");
    let Value::Vector(items) = &roots else {
        panic!("expected a vector");
    };
    let image = save::save_named_image(
        &ctx1,
        &[
            ("answer".to_string(), items[0].clone()),
            ("label".to_string(), items[1].clone()),
        ],
        &ImageLimits::default(),
    )
    .expect("save");
    assert_eq!(
        image.root_names,
        vec!["answer".to_string(), "label".to_string()]
    );
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(restored[0], items[0]);
    assert_eq!(restored[1], items[1]);

    // Duplicate names would silently shadow a root on restore.
    let mut duplicated = image.clone();
    duplicated.root_names[1] = "answer".into();
    let error = duplicated.validate(&ImageLimits::default()).unwrap_err();
    assert!(error.to_string().contains("duplicate root name"), "{error}");

    // Names must line up with roots.
    let mut misaligned = image;
    misaligned.root_names.pop();
    let error = misaligned.validate(&ImageLimits::default()).unwrap_err();
    assert!(error.to_string().contains("root names"), "{error}");
}

fn ref_id(id: usize) -> serde_json::Value {
    serde_json::json!({ "$ref": id })
}

// ── M01: still-image save/restore ────────────────────────────────

use zio_core::image::{restore, save};

fn map_entry(value: &Value, key: &str) -> Value {
    let Value::Map(entries) = value else {
        panic!("expected a map of roots");
    };
    entries
        .get(&Value::Keyword(key.into()))
        .cloned()
        .unwrap_or_else(|| panic!("missing root :{key}"))
}

fn bind(ctx: &EvalContext, name: &str, value: Value) {
    ctx.env.set(name.into(), value);
}

#[test]
fn save_restore_round_trips_shared_mutable_binding() {
    let ctx1 = context();
    let roots = bootstrap::eval_source(
        &ctx1,
        "shared.zio",
        "(let ((n 0)) {:get (fn () n) :bump (fn () (set! n (+ n 1)) n)})",
    )
    .expect("closures");
    let image = save::save_image(&ctx1, &[roots], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let Value::Map(entries) = &restored[0] else {
        panic!("expected the root map");
    };
    let get = entries.get(&Value::Keyword("get".into())).unwrap().clone();
    let bump = entries.get(&Value::Keyword("bump".into())).unwrap().clone();
    bind(&ctx2, "get", get);
    bind(&ctx2, "bump", bump);
    assert_eq!(
        bootstrap::eval_source(&ctx2, "bump.zio", "(call bump)").unwrap(),
        Value::Integer(1)
    );
    assert_eq!(
        bootstrap::eval_source(&ctx2, "get.zio", "(call get)").unwrap(),
        Value::Integer(1),
        "setter and getter must share the restored binding cell"
    );
}

#[test]
fn self_referential_environment_survives_the_round_trip() {
    let ctx1 = context();
    let spin = bootstrap::eval_source(
        &ctx1,
        "spin.zio",
        "((fn () (let ((f nil)) (do (set! f (fn () f)) f))))",
    )
    .expect("cyclic closure");
    let image = save::save_image(&ctx1, &[spin], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let Value::Function(function) = &restored[0] else {
        panic!("expected the closure");
    };
    // The env's `f` binding is the very same function object.
    assert_eq!(function.env.get("f"), Some(restored[0].clone()));
    bind(&ctx2, "spin", restored[0].clone());
    assert_eq!(
        bootstrap::eval_source(&ctx2, "call-spin.zio", "(call spin)").unwrap(),
        restored[0],
        "calling the restored closure returns the same object"
    );
}

#[test]
fn restored_macro_expands_in_the_new_context() {
    let ctx1 = context();
    bootstrap::eval_source(&ctx1, "macro.zio", "(defmacro twice (e) `(+ ,e ,e))").expect("macro");
    let macro_value = ctx1.env.get_fn("twice").expect("twice");
    let image = save::save_image(&ctx1, &[macro_value], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    ctx2.env.set_fn("twice".into(), restored[0].clone());
    let expanded = bootstrap::eval_source(&ctx2, "expand.zio", "(macroexpand-1 '(twice 3))")
        .expect("macroexpand");
    assert_eq!(
        expanded,
        Value::from_spine(Arc::new(
            vec![
                Value::Symbol("+".into()),
                Value::Integer(3),
                Value::Integer(3),
            ]
            .into()
        ))
    );
}

#[test]
fn module_exports_survive_the_round_trip() {
    let ctx1 = context();
    bootstrap::eval_source(
        &ctx1,
        "mod.zio",
        "(module session (export [answer]))\n(def answer 42)",
    )
    .expect("module");
    let image = save::save_image(&ctx1, &[], &ImageLimits::default()).expect("save");
    // The image walks the whole loaded module table, so the bootstrap's
    // `zio/core` prelude module rides along with `session` — expected
    // graph, not a failure. The user record is addressed by NAME.
    let session = image
        .modules
        .iter()
        .filter(|record| record.name == "session")
        .collect::<Vec<_>>();
    assert_eq!(session.len(), 1, "exactly one `session` record travels");
    assert_eq!(session[0].exports, vec!["answer".to_string()]);
    let ctx2 = context();
    restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let exported = ctx2
        .modules
        .borrow()
        .find(&["session".to_string()])
        .and_then(|module| module.exported("answer"));
    assert_eq!(
        exported,
        Some(Value::Integer(42)),
        "module exports resolve from the restored environment"
    );
}

#[test]
fn class_dispatch_works_after_restore() {
    let ctx1 = context();
    let roots = bootstrap::eval_source(
        &ctx1,
        "class.zio",
        "(do
            (defclass Widget () ((label :initarg :label)))
            (defgeneric describe-widget (w))
            (defmethod describe-widget ((w Widget)) (slot-value w :label))
            (def box (make-instance Widget :label \"kept\"))
            {:box box :describe #'describe-widget})",
    )
    .expect("classes");
    let image = save::save_image(&ctx1, &[roots], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    bind(&ctx2, "box", map_entry(&restored[0], "box"));
    bind(
        &ctx2,
        "describe-widget",
        map_entry(&restored[0], "describe"),
    );
    let dispatched = bootstrap::eval_source(&ctx2, "dispatch.zio", "(call describe-widget box)")
        .expect("dispatch");
    assert_eq!(dispatched, Value::String("kept".into()));
}

#[test]
fn restored_buffer_is_one_shared_cell() {
    let ctx1 = context();
    let buffer = Value::Buffer(Arc::new(parking_lot::Mutex::new(b"abc".to_vec())));
    let image =
        save::save_image(&ctx1, &[buffer.clone(), buffer], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(restored[0], restored[1], "one cell, not two copies");
    let Value::Buffer(cell) = &restored[0] else {
        panic!("expected the buffer");
    };
    cell.lock().push(b'd');
    let Value::Buffer(same) = &restored[1] else {
        panic!("expected the buffer");
    };
    assert_eq!(&*same.lock(), b"abcd", "mutation is visible through both");
}

#[test]
fn missing_native_binding_and_version_mismatch_are_named_errors() {
    let ctx1 = context();
    let native = zio_core::value::NativeFn::new("only-in-one", |_args, _| Ok(Value::Nil));
    let image = save::save_image(
        &ctx1,
        &[Value::NativeFunction(Arc::new(native))],
        &ImageLimits::default(),
    )
    .expect("save");
    let ctx2 = context();
    let error = restore::restore_image(&ctx2, &image, &ImageLimits::default()).unwrap_err();
    assert!(
        error.to_string().contains("missing native binding")
            && error.to_string().contains("only-in-one"),
        "{error}"
    );
    // Compatibility is major.minor — pick a synthetic future major.minor
    // so the mismatch check stays valid across workspace version bumps.
    let plain = save::save_image(&ctx1, &[Value::Nil], &ImageLimits::default()).expect("save");
    let mut stale = plain;
    stale.header.runtime = "99.99.0".into();
    let error = restore::restore_image(&ctx2, &stale, &ImageLimits::default()).unwrap_err();
    assert!(
        error.to_string().contains("runtime compatibility mismatch"),
        "{error}"
    );
}

#[test]
fn image_session_example_round_trips_end_to_end() {
    let ctx1 = context();
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/toolchain/image-session.zio"
    );
    let source = std::fs::read_to_string(example).expect("example source");
    let roots = bootstrap::eval_source(&ctx1, "image-session.zio", &source).expect("example");
    let macro_value = ctx1.env.get_fn("twice").expect("twice macro");
    let image = save::save_image(
        &ctx1,
        &[roots.clone(), macro_value],
        &ImageLimits::default(),
    )
    .expect("save");
    let canonical = image.canonical().expect("canonical");
    let reparsed = image::wire::Image::parse(&canonical).expect("reparse");

    let ctx2 = context();
    let restored =
        restore::restore_image(&ctx2, &reparsed, &ImageLimits::default()).expect("restore");
    bind(&ctx2, "get", map_entry(&restored[0], "get"));
    bind(&ctx2, "bump", map_entry(&restored[0], "bump"));
    bind(&ctx2, "spin", map_entry(&restored[0], "spin"));
    ctx2.env.set_fn("twice".into(), restored[1].clone());
    bind(&ctx2, "box", map_entry(&restored[0], "box"));
    bind(&ctx2, "describe", map_entry(&restored[0], "describe"));
    bind(&ctx2, "one", map_entry(&restored[0], "one"));
    bind(&ctx2, "two", map_entry(&restored[0], "two"));

    assert_eq!(
        bootstrap::eval_source(&ctx2, "s1.zio", "(do (call bump) (call bump) (call get))").unwrap(),
        Value::Integer(2)
    );
    assert_eq!(
        bootstrap::eval_source(&ctx2, "s2.zio", "(call spin)").unwrap(),
        map_entry(&restored[0], "spin")
    );
    assert_eq!(
        bootstrap::eval_source(&ctx2, "s3.zio", "(macroexpand-1 '(twice 3))").unwrap(),
        Value::from_spine(Arc::new(
            vec![
                Value::Symbol("+".into()),
                Value::Integer(3),
                Value::Integer(3),
            ]
            .into()
        ))
    );
    assert_eq!(
        bootstrap::eval_source(&ctx2, "s4.zio", "(call describe box)").unwrap(),
        Value::String("kept".into())
    );
    let Value::Buffer(cell) = map_entry(&restored[0], "one") else {
        panic!("expected the buffer");
    };
    cell.lock().push(b'!');
    let Value::Buffer(same) = map_entry(&restored[0], "two") else {
        panic!("expected the shared buffer");
    };
    assert_eq!(&*same.lock(), b"abc!");
}

#[test]
fn save_is_deterministic_across_runs() {
    let ctx1 = context();
    let roots = bootstrap::eval_source(
        &ctx1,
        "det.zio",
        "{:b ((fn (k) (fn (x) (+ x k))) 4) :a (list 2 1)}",
    )
    .expect("roots");
    let first = save::save_image(&ctx1, std::slice::from_ref(&roots), &ImageLimits::default())
        .expect("save")
        .canonical()
        .expect("canonical");
    let second = save::save_image(&ctx1, &[roots], &ImageLimits::default())
        .expect("save")
        .canonical()
        .expect("canonical");
    assert_eq!(first, second);
}

// ── ADR-089: the metaclass closure in the image ───────────────────

#[test]
fn a_class_records_its_metaclass_and_the_closure_survives_the_round_trip() {
    // The metaclass is part of the class's identity: the image records
    // the chain Widget → MC → StandardClass → (itself) as class refs,
    // and a restore keeps the dispatch going through MC.
    let ctx = context();
    let roots = bootstrap::eval_source(
        &ctx,
        "meta.zio",
        "(defclass MC (StandardClass) ())\n\
         (defclass Widget () ((n :init 1)) (:metaclass MC))\n\
         Widget",
    )
    .expect("roots");
    let image = encode(&[roots]);
    fn class_node<'a>(
        image: &'a zio_core::image::wire::Image,
        name: &str,
    ) -> &'a zio_core::image::wire::Node {
        image
            .nodes
            .iter()
            .find(|n| n.kind == "class" && n.payload["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("no class node {name}"))
    }
    let widget = class_node(&image, "Widget");
    let mc = class_node(&image, "MC");
    let standard = class_node(&image, "StandardClass");
    assert_eq!(
        widget.payload["metaclass"]["$ref"].as_u64(),
        Some(mc.id as u64),
        "Widget records MC as its metaclass"
    );
    assert_eq!(
        mc.payload["metaclass"]["$ref"].as_u64(),
        Some(standard.id as u64),
        "MC records StandardClass as its metaclass"
    );
    assert_eq!(
        standard.payload["metaclass"]["$ref"].as_u64(),
        Some(standard.id as u64),
        "the meta bottom closes on itself as a self-ref"
    );

    let ctx2 = context();
    let restored =
        image::restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(restored.len(), 1);
    let effective = zio_core::zos::class::value_class_ref(&restored[0], &ctx2)
        .expect("the restored class object dispatches");
    assert_eq!(
        effective.name, "MC",
        "the restored class still dispatches through its metaclass"
    );
}

#[test]
fn an_image_without_metaclass_records_keeps_the_default_dispatch() {
    // 旧记录兼容: an image written before the metaclass field existed
    // has no key on its class nodes; the restore keeps metaclass None —
    // which IS the standard metaclass — so the dispatch falls back to
    // the session's canonical StandardClass instead of degrading.
    let ctx = context();
    let roots = bootstrap::eval_source(&ctx, "old.zio", "(defclass Box () ((n :init 1))) Box")
        .expect("roots");
    let mut image = encode(&[roots]);
    for node in &mut image.nodes {
        if node.kind == "class" {
            if let Some(object) = node.payload.as_object_mut() {
                object.remove("metaclass");
            }
        }
    }
    let ctx2 = context();
    let restored =
        image::restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let effective = zio_core::zos::class::value_class_ref(&restored[0], &ctx2)
        .expect("the restored class object dispatches");
    assert_eq!(
        effective.name, "StandardClass",
        "an old record's classes dispatch through the standard metaclass"
    );
}

// ── ADR-088 §2: lexical effect tags in the image ─────────────────

/// A `make-effect` label saved into an image restores as a label of the
/// DESTINATION session's kernel registry: the exact gate
/// `resolve_perform_op` applies (`effect_instance_class`) accepts it, a
/// target VM handler matches it by identity and passes the payload, and
/// the readonly diagnostic name survived the wire.
#[test]
fn a_restored_lexical_effect_tag_is_a_performable_op_again() {
    let ctx1 = context();
    let tag = bootstrap::eval_source(&ctx1, "tag.zio", "(make-effect :count)").expect("tag");
    let image = save::save_image(&ctx1, &[tag], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert!(
        zio_core::zos::class::effect_instance_class(&restored[0]).is_some(),
        "the restored label must rebind onto the destination kernel Effect root"
    );
    bind(&ctx2, "op", restored[0].clone());
    // The diagnostic name is preserved.
    assert_eq!(
        zio_core::bytecode::run_source(&ctx2, "name.zio", "(slot-value op 'name)").unwrap(),
        Value::Keyword("count".into())
    );
    // A target VM handler accepts its own restored label and the
    // payload passes through the clause parameters untouched.
    assert_eq!(
        zio_core::bytecode::run_source(
            &ctx2,
            "dispatch.zio",
            "(handle (perform op 3 4) (op (a b) (+ a b)))"
        )
        .unwrap(),
        Value::Integer(7)
    );
}

/// Graph aliasing: one label referenced twice in one image interns to
/// one node and restores as ONE object — never two copies.
#[test]
fn two_aliases_of_one_label_in_one_image_restore_as_one_object() {
    let ctx1 = context();
    let tag = bootstrap::eval_source(&ctx1, "tag.zio", "(make-effect :tally)").expect("tag");
    let image =
        save::save_image(&ctx1, &[tag.clone(), tag], &ImageLimits::default()).expect("save");
    let tag_nodes = image
        .nodes
        .iter()
        .filter(|n| n.kind == "instance" && n.payload["flags"].as_u64().unwrap_or(0) & 16 != 0)
        .count();
    assert_eq!(
        tag_nodes, 1,
        "one label is one EFFECT_TAG instance node however many roots reach it"
    );
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(
        restored[0], restored[1],
        "both aliases must resolve to the same restored object"
    );
}

/// Fresh runtime identity (ADR-087 决定 3): two independent restores of
/// one image are two runs — the tags are distinct objects, each
/// dispatchable in its own context.
#[test]
fn two_restores_of_one_label_are_two_distinct_runs() {
    let ctx1 = context();
    let tag = bootstrap::eval_source(&ctx1, "tag.zio", "(make-effect :tick)").expect("tag");
    let image = save::save_image(&ctx1, &[tag], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let ctx3 = context();
    let a = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore a");
    let b = restore::restore_image(&ctx3, &image, &ImageLimits::default()).expect("restore b");
    assert_ne!(
        a[0], b[0],
        "two restores are two runs: fresh runtime identity, not eq"
    );
    for (ctx, tag) in [(&ctx2, a[0].clone()), (&ctx3, b[0].clone())] {
        bind(ctx, "op", tag);
        // Each context's own VM handler accepts ITS OWN restored label
        // and the payload passes through the clause parameter.
        assert_eq!(
            zio_core::bytecode::run_source(
                ctx,
                "dispatch.zio",
                "(handle (perform op :payload) (op (x) x))"
            )
            .unwrap(),
            Value::Keyword("payload".into()),
            "the restored label dispatches in its own restored context"
        );
    }
}

/// The rebind is the kernel Effect root and NOTHING the image carried:
/// no restoration of arbitrary class ancestry — the label's class is the
/// destination session's kernel root identity, never the version-less
/// class graph the wire recorded.
#[test]
fn a_restored_label_rebinds_onto_the_kernel_root_and_nothing_else() {
    let ctx1 = context();
    let tag = bootstrap::eval_source(&ctx1, "tag.zio", "(make-effect :count)").expect("tag");
    let image = save::save_image(&ctx1, &[tag], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    let class = zio_core::zos::class::effect_instance_class(&restored[0])
        .expect("the restored label classifies");
    // Cell identity against the DESTINATION context's own registry: the
    // restored label's class IS this context's kernel Effect root
    // handle — the same cell `effect_root` resolves — and never any
    // version-less class graph the image carried.
    let destination_root = zio_core::zos::class::effect_root(&ctx2.env)
        .expect("the destination context bootstrapped its kernel roots");
    assert!(
        zio_core::gc::ptr_eq(&class, &destination_root),
        "the restored label's class must be the destination effect_root cell"
    );
}

/// Invalid mixed kernel metadata is refused typed: a node cannot be a
/// lexical label AND a kernel type descriptor / protocol record — the
/// rebind targets would contradict, so the restore fails by name
/// instead of silently picking one.
#[test]
fn mixed_kernel_metadata_on_a_tag_node_is_refused_typed() {
    let ctx1 = context();
    let tag = bootstrap::eval_source(&ctx1, "tag.zio", "(make-effect :count)").expect("tag");
    for extra in [4u64, 8] {
        // 4 = TYPE_DESCRIPTOR, 8 = PROTOCOL_OBJECT.
        let mut image =
            save::save_image(&ctx1, std::slice::from_ref(&tag), &ImageLimits::default())
                .expect("save");
        for node in &mut image.nodes {
            if node.kind == "instance" {
                let flags = node.payload["flags"].as_u64().expect("flags");
                node.payload["flags"] = serde_json::json!(flags | extra);
            }
        }
        let ctx2 = context();
        let error = restore::restore_image(&ctx2, &image, &ImageLimits::default()).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("effect tag") && text.contains("kernel"),
            "expected a typed mixed-metadata refusal, got: {error}"
        );
    }
}

// ── M2-3: AMOP Persistence (Image Save/Restore + ZBW2) ───────────

#[test]
fn amop_specializers_and_method_combinations_round_trip() {
    let ctx1 = context();
    let src = r#"
(defprotocol Scorable (score-of [self]))
(defclass Badge () ((pts :initarg :pts)))
(extend-protocol Scorable Badge (score-of [self] (slot-value self :pts)))

;; Static specializers: eql, oneof, and, protocol
(defgeneric classify (x))
(defmethod classify ((x (eql :gold))) :tier-gold)
(defmethod classify ((x (oneof :silver :bronze))) :tier-metal)
(defmethod classify ((x (and Badge (protocol Scorable)))) (slot-value x :pts))
(defmethod classify ((x T)) :tier-other)

;; Built-in short-form method combination (+)
(defgeneric sum-vals (x) (:method-combination +))
(defclass Base () ((v :initarg :v)))
(defclass Sub (Base) ())
(defmethod sum-vals :+ ((x Base)) (slot-value x :v))
(defmethod sum-vals :+ ((x Sub)) 100)

;; Custom short-form and long-form method combinations
(define-method-combination mul-combo :operator * :identity-with-one-argument true)
(defgeneric prod-vals (x) (:method-combination mul-combo))
(defmethod prod-vals :mul-combo ((x Base)) (slot-value x :v))
(defmethod prod-vals :mul-combo ((x Sub)) 3)

(define-method-combination tagged-list (methods args)
  (let ((vals (map (fn (m) (call-method m args)) methods)))
    [:tagged vals]))
(defgeneric tag-vals (x) (:method-combination tagged-list))
(defmethod tag-vals ((x Base)) :base)
(defmethod tag-vals ((x Sub)) :sub)

[(function classify)
 (function sum-vals)
 (function prod-vals)
 (function tag-vals)
 (make-instance Badge :pts 42)
 (make-instance Sub :v 7)
 Scorable]
"#;
    let vals = bootstrap::eval_source(&ctx1, "amop-persist.zio", src).expect("eval");
    let Value::Vector(roots) = vals else {
        panic!("expected vector");
    };
    let root_slice: Vec<Value> = roots.iter().cloned().collect();
    let image = save::save_image(&ctx1, &root_slice, &ImageLimits::default()).expect("save");

    // Round-trip through both JSON wire AND ZBW2 binary container.
    let canonical = image.canonical().expect("canonical");
    let from_json = zio_core::image::wire::Image::parse(&canonical).expect("reparse json");
    let zbw2_bytes = image.to_zbw2().expect("to_zbw2");
    let from_zbw2 = zio_core::image::wire::Image::from_zbw2(&zbw2_bytes).expect("from_zbw2");

    for (label, wire_img) in [("json", &from_json), ("zbw2", &from_zbw2)] {
        let ctx2 = context();
        let restored =
            restore::restore_image(&ctx2, wire_img, &ImageLimits::default()).expect("restore");
        ctx2.env.set_fn("classify".into(), restored[0].clone());
        ctx2.env.set_fn("sum-vals".into(), restored[1].clone());
        ctx2.env.set_fn("prod-vals".into(), restored[2].clone());
        ctx2.env.set_fn("tag-vals".into(), restored[3].clone());
        ctx2.env.set("r-badge".into(), restored[4].clone());
        ctx2.env.set("r-sub".into(), restored[5].clone());
        ctx2.env.set("Scorable".into(), restored[6].clone());

        let check = bootstrap::eval_source(
            &ctx2,
            "amop-check.zio",
            r#"
;; Also verify session-registered custom method combinations survived on ctx2.env
(defgeneric fresh-long (x) (:method-combination tagged-list))
(defmethod fresh-long ((x Integer)) (+ x 1))
[(classify :gold)
 (classify :silver)
 (classify :bronze)
 (classify r-badge)
 (classify 9)
 (sum-vals r-sub)
 (prod-vals r-sub)
 (tag-vals r-sub)
 (fresh-long 10)]
"#,
        )
        .expect("check restored");
        let Value::Vector(out) = check else {
            panic!("{label}: expected vector");
        };
        assert_eq!(out[0], Value::Keyword("tier-gold".into()), "{label}: eql");
        assert_eq!(
            out[1],
            Value::Keyword("tier-metal".into()),
            "{label}: oneof :silver"
        );
        assert_eq!(
            out[2],
            Value::Keyword("tier-metal".into()),
            "{label}: oneof :bronze"
        );
        assert_eq!(out[3], Value::Integer(42), "{label}: and + protocol");
        assert_eq!(
            out[4],
            Value::Keyword("tier-other".into()),
            "{label}: T fallback"
        );
        assert_eq!(out[5], Value::Integer(107), "{label}: builtin +");
        assert_eq!(out[6], Value::Integer(21), "{label}: custom short *");
        assert_eq!(
            out[7].to_string(),
            "[:tagged [:sub :base]]",
            "{label}: custom long"
        );
        assert_eq!(
            out[8].to_string(),
            "[:tagged [11]]",
            "{label}: fresh defgeneric using restored custom method-combination"
        );
    }
}

#[test]
fn amop_first_class_method_and_method_combination_objects_round_trip() {
    let ctx1 = context();
    let src = r#"
(define-method-combination add-one :operator + :identity-with-one-argument true)
(defgeneric g (x) (:method-combination add-one))
(defmethod g :add-one ((x Integer)) (+ x 5))
(def methods (compute-applicable-methods (function g) [10]))
(def m (first methods))
(def mc (generic-function-method-combination (function g)))
[m mc]
"#;
    let vals = bootstrap::eval_source(&ctx1, "amop-metaobjs.zio", src).expect("eval");
    let Value::Vector(roots) = vals else {
        panic!("expected vector");
    };
    let root_slice: Vec<Value> = roots.iter().cloned().collect();
    let image = save::save_image(&ctx1, &root_slice, &ImageLimits::default()).expect("save");
    let zbw2 = image.to_zbw2().expect("zbw2");
    let reparsed = zio_core::image::wire::Image::from_zbw2(&zbw2).expect("from_zbw2");

    let ctx2 = context();
    let restored =
        restore::restore_image(&ctx2, &reparsed, &ImageLimits::default()).expect("restore");
    ctx2.env.set("r-m".into(), restored[0].clone());
    ctx2.env.set("r-mc".into(), restored[1].clone());

    let check = bootstrap::eval_source(
        &ctx2,
        "amop-metaobjs-check.zio",
        r#"
[(class-name (class-of r-m))
 (method-qualifiers r-m)
 (method-specializers r-m)
 (call-method r-m [37])
 (class-name (class-of r-mc))]
"#,
    )
    .expect("check metaobjects");
    let Value::Vector(out) = check else {
        panic!("expected vector");
    };
    assert_eq!(out[0], Value::Symbol("StandardMethod".into()));
    assert_eq!(out[1].to_string(), "[:add-one]");
    assert_eq!(out[2].to_string(), "[Integer]");
    assert_eq!(out[3], Value::Integer(42));
    assert_eq!(out[4], Value::Symbol("MethodCombination".into()));
}

#[test]
fn amop_change_class_instance_and_customized_protocol_gf_round_trip() {
    let ctx1 = context();
    let src = r#"
(defclass Point2D () ((x :initarg :x) (y :initarg :y)))
(defclass Point3D () ((x :initarg :x) (y :initarg :y) (z :initarg :z :init 0)))
(def p (make-instance Point2D :x 3 :y 4))
(change-class p Point3D :z 99)

;; Customize Family 1 AMOP protocol GF on a custom metaclass.
(defclass DoubledClass (StandardClass) ())
(defclass Box () ((v :initarg :v)) (:metaclass DoubledClass))
(defmethod slot-value-using-class ((cls DoubledClass) inst slot)
  (* 2 (call-next-method)))
(def b (make-instance Box :v 21))

[p b (function slot-value-using-class)]
"#;
    let vals = bootstrap::eval_source(&ctx1, "amop-protocol-save.zio", src).expect("eval");
    let Value::Vector(roots) = vals else {
        panic!("expected vector");
    };
    let root_slice: Vec<Value> = roots.iter().cloned().collect();
    let image = save::save_image(&ctx1, &root_slice, &ImageLimits::default()).expect("save");

    let ctx2 = context();
    // Before restore, ctx2's AMOP fast-path bitmap is clean (0).
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    ctx2.env.set("r-p".into(), restored[0].clone());
    ctx2.env.set("r-b".into(), restored[1].clone());
    // Install the restored customized protocol GF into ctx2.
    ctx2.env
        .set_fn("slot-value-using-class".into(), restored[2].clone());

    let check = bootstrap::eval_source(
        &ctx2,
        "amop-protocol-check.zio",
        r#"
[(class-name (class-of r-p))
 (slot-value r-p :x)
 (slot-value r-p :y)
 (slot-value r-p :z)
 (slot-value r-b :v)]
"#,
    )
    .expect("check restored protocol");
    let Value::Vector(out) = check else {
        panic!("expected vector");
    };
    assert_eq!(out[0], Value::Symbol("Point3D".into()));
    assert_eq!(out[1], Value::Integer(3));
    assert_eq!(out[2], Value::Integer(4));
    assert_eq!(out[3], Value::Integer(99));
    assert_eq!(
        out[4],
        Value::Integer(42),
        "restored custom slot-value-using-class must reactivate amop_flags and intercept slot-value"
    );
}
