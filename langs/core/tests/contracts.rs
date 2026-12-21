//! The Zio core contract suite, in one binary.
//!
//! Every contract file under `langs/core/tests/` lives at its original
//! path (docs/plan/feature-matrix.md links to those paths) and keeps its
//! own `#[test]` functions; this file only *includes* them, as modules,
//! so the suite links once instead of once per file. The alternative —
//! one binary per contract file — paid 70+ full links of the core
//! library per test run, and the link dominated the wall clock.
//!
//! The module boundaries are the contract files' own: each `mod` below
//! is exactly one file, so a failure names the contract it came from
//! (`amop_contract::…`) and a file can be read on its own without
//! knowing about the others.
//!
//! Three files stay out of this module set because they are separate
//! targets with their own reasons:
//!
//! * `conformance_three_face_contract.rs` — the three-face runner; it
//!   parallelizes across cores and asserts the face-gap ledger.
//! * `self_hosting.rs` — the self-build fixed point; it is the slowest
//!   contract in the tree and earns its own target.
//! * `wasm_barrier_contract.rs` — carries `#![cfg(feature = "wasm")]`,
//!   an inner attribute that decides the whole file's contents, so it
//!   must be a crate root rather than a module.

// One include of the shared three-face parity helper for the whole suite;
// the contract modules below reach it as `crate::face_support` instead of
// re-including the file (which would be a duplicate module).
#[path = "face_support.rs"]
mod face_support;

#[path = "amop_contract.rs"]
mod amop_contract;
#[path = "archive_contract.rs"]
mod archive_contract;
#[path = "assembly_contract.rs"]
mod assembly_contract;
#[path = "bigint_contract.rs"]
mod bigint_contract;
#[path = "bindings_semantics_contract.rs"]
mod bindings_semantics_contract;
#[path = "bounded_execution.rs"]
mod bounded_execution;
#[path = "build_contract.rs"]
mod build_contract;
#[path = "call_surface_contract.rs"]
mod call_surface_contract;
#[path = "capability_contract.rs"]
mod capability_contract;
#[path = "cffi_contract.rs"]
mod cffi_contract;
#[path = "cl_compat_contract.rs"]
mod cl_compat_contract;
#[path = "cl_native_contract.rs"]
mod cl_native_contract;
#[path = "cl_pair_contract.rs"]
mod cl_pair_contract;
#[path = "collection_keys_contract.rs"]
mod collection_keys_contract;
#[path = "collections_set_contract.rs"]
mod collections_set_contract;
#[path = "compiled_literal_contract.rs"]
mod compiled_literal_contract;
#[path = "concurrency_contract.rs"]
mod concurrency_contract;
#[path = "condition_delivery_contract.rs"]
mod condition_delivery_contract;
#[path = "condition_restart_contract.rs"]
mod condition_restart_contract;
#[path = "continuation_barrier_contract.rs"]
mod continuation_barrier_contract;
#[path = "continuation_contract.rs"]
mod continuation_contract;
#[path = "control_macros_contract.rs"]
mod control_macros_contract;
#[path = "control_transfer_contract.rs"]
mod control_transfer_contract;
#[path = "core_special_forms_contract.rs"]
mod core_special_forms_contract;
#[path = "destructuring_contract.rs"]
mod destructuring_contract;
#[path = "docstring_contract.rs"]
mod docstring_contract;
#[path = "dynamic_wind_contract.rs"]
mod dynamic_wind_contract;
#[path = "effect_contract.rs"]
mod effect_contract;
#[path = "effect_identity_contract.rs"]
mod effect_identity_contract;
#[path = "effect_state_contract.rs"]
mod effect_state_contract;
#[path = "equality_v1_contract.rs"]
mod equality_v1_contract;
#[path = "experiment_contract.rs"]
mod experiment_contract;
#[path = "extent_contract.rs"]
mod extent_contract;
#[path = "external_contract.rs"]
mod external_contract;
#[path = "ffi_embed_contract.rs"]
mod ffi_embed_contract;
#[path = "future_contract.rs"]
mod future_contract;
#[path = "global_slot_contract.rs"]
mod global_slot_contract;
#[path = "harness_contract.rs"]
mod harness_contract;
#[path = "heap_lifecycle_contract.rs"]
mod heap_lifecycle_contract;
#[path = "host_io_contract.rs"]
mod host_io_contract;
#[path = "image_contract.rs"]
mod image_contract;
#[path = "lambda_list_contract.rs"]
mod lambda_list_contract;
#[path = "lambda_list_lazy_initform_contract.rs"]
mod lambda_list_lazy_initform_contract;
#[path = "layer_contract.rs"]
mod layer_contract;
#[path = "let_loop_tail_contract.rs"]
mod let_loop_tail_contract;
#[path = "lexer_literal_contract.rs"]
mod lexer_literal_contract;
#[path = "lisp2_contract.rs"]
mod lisp2_contract;
#[path = "lisp2_pure_contract.rs"]
mod lisp2_pure_contract;
#[path = "lisp2_strict_head_contract.rs"]
mod lisp2_strict_head_contract;
#[path = "literal_surface_contract.rs"]
mod literal_surface_contract;
#[path = "local_syntax_contract.rs"]
mod local_syntax_contract;
#[path = "macro_hygiene_contract.rs"]
mod macro_hygiene_contract;
#[path = "macro_param_table_contract.rs"]
mod macro_param_table_contract;
#[path = "meta_condition_contract.rs"]
mod meta_condition_contract;
#[path = "meta_interpreter_contract.rs"]
mod meta_interpreter_contract;
#[path = "module_contract.rs"]
mod module_contract;
#[path = "multi_arity_contract.rs"]
mod multi_arity_contract;
#[path = "multiple_values_contract.rs"]
mod multiple_values_contract;
#[path = "nonfinite_float_contract.rs"]
mod nonfinite_float_contract;
#[path = "numeric_boundary_contract.rs"]
mod numeric_boundary_contract;
#[path = "numeric_tower_contract.rs"]
mod numeric_tower_contract;
#[path = "observer_contract.rs"]
mod observer_contract;
#[path = "package_contract.rs"]
mod package_contract;
#[path = "pause_resume_contract.rs"]
mod pause_resume_contract;
#[path = "protocol_contract.rs"]
mod protocol_contract;
#[path = "pure_zio_libs_contract.rs"]
mod pure_zio_libs_contract;
#[path = "query_contract.rs"]
mod query_contract;
#[path = "reader_dispatch_contract.rs"]
mod reader_dispatch_contract;
#[path = "resume_delivery_contract.rs"]
mod resume_delivery_contract;
#[path = "runtime_contract.rs"]
mod runtime_contract;
#[path = "scheduler_contract.rs"]
mod scheduler_contract;
#[path = "semantic_contract.rs"]
mod semantic_contract;
#[path = "shape_cl_contract.rs"]
mod shape_cl_contract;
#[path = "slot_type_contract.rs"]
mod slot_type_contract;
#[path = "stdlib_contract.rs"]
mod stdlib_contract;
#[path = "stdlib_span_contract.rs"]
mod stdlib_span_contract;
#[path = "stdlib_surface_contract.rs"]
mod stdlib_surface_contract;
#[path = "strings_contract.rs"]
mod strings_contract;
#[path = "syntax_atom_contract.rs"]
mod syntax_atom_contract;
#[path = "syntax_object_hygiene_contract.rs"]
mod syntax_object_hygiene_contract;
#[path = "tag_assembly_contract.rs"]
mod tag_assembly_contract;
#[path = "task_cancellation_contract.rs"]
mod task_cancellation_contract;
#[path = "termination_priority_contract.rs"]
mod termination_priority_contract;
#[path = "toolchain_contract.rs"]
mod toolchain_contract;
#[path = "try_catch_category_contract.rs"]
mod try_catch_category_contract;
#[path = "type_algebra_contract.rs"]
mod type_algebra_contract;
#[path = "type_hierarchy_contract.rs"]
mod type_hierarchy_contract;
#[path = "uninitialized_binding_contract.rs"]
mod uninitialized_binding_contract;
#[path = "update_class_contract.rs"]
mod update_class_contract;
#[path = "vfs_contract.rs"]
mod vfs_contract;
#[path = "vm_condition_contract.rs"]
mod vm_condition_contract;
#[path = "vm_frames_contract.rs"]
mod vm_frames_contract;
#[path = "vm_loader_contract.rs"]
mod vm_loader_contract;
#[path = "vm_reentry_contract.rs"]
mod vm_reentry_contract;
#[path = "zioge_contract.rs"]
mod zioge_contract;
#[path = "zos_contract.rs"]
mod zos_contract;

#[path = "with_handler_dynscope_contract.rs"]
mod with_handler_dynscope_contract;

#[path = "async_fs_open_contract.rs"]
mod async_fs_open_contract;
#[path = "class_catch_contract.rs"]
mod class_catch_contract;
#[path = "declare_contract.rs"]
mod declare_contract;
#[path = "macro_defsite_contract.rs"]
mod macro_defsite_contract;
#[path = "module_identity_graph.rs"]
mod module_identity_graph;
#[path = "module_reregister_contract.rs"]
mod module_reregister_contract;
#[path = "module_v1_contract.rs"]
mod module_v1_contract;
#[path = "namespace_keyword_contract.rs"]
mod namespace_keyword_contract;
#[path = "prelude_artifact.rs"]
mod prelude_artifact;
#[path = "prelude_scope_contract.rs"]
mod prelude_scope_contract;
mod sealed_class_contract;
#[path = "zio_test_lib_contract.rs"]
mod zio_test_lib_contract;
mod diagnostic_contract;
