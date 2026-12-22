//! ADR-087 §4.3 / R-MOD-13 命名空间关键字 contract: `::foo` reads as
//! `:<module>/foo` and `::alias/foo` expands through the loader-verified
//! prefix table — at the value-production seam on BOTH faces (the AST
//! face's eval/quote seams and the compiled face's constant
//! materialization), so quoted data, map keys and the keyword call head
//! share one normalization. The raw `::` token rides readers, syntax and
//! the compiled wire unchanged; plain `:foo` never enters the expansion.

use std::fs;
use std::path::PathBuf;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;

fn kw(text: &str) -> Value {
    Value::Keyword((text.to_string()).into())
}

struct Root {
    dir: PathBuf,
    ctx: EvalContext,
}

impl Root {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("zio-ns-keyword-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("app/http")).expect("root dir");
        fs::create_dir_all(dir.join("std/src")).expect("root dir");
        fs::create_dir_all(dir.join("pkg")).expect("root dir");
        fs::write(
            dir.join("app/http/server.zio"),
            "(module app/http/server (edition 1) (export [kw tag-map quoted head]))\n(def kw ::ready)\n(def tag-map {::ready 41})\n(def quoted [(quote ::ready) (quote {::ready 7}) (quote [::ready])])\n(defun head (m) (get m ::ready))",
        )
        .expect("write app/http/server.zio");
        fs::write(
            dir.join("app/user.zio"),
            "(module app/user (edition 1) (require [std/json :as json]) (export [alias-kw]))\n(def alias-kw ::json/ok)",
        )
        .expect("write app/user.zio");
        fs::write(
            dir.join("app/missing.zio"),
            "(module app/missing (edition 1) (require [std/json :as json]) (export [bad]))\n(def bad ::nope/x)",
        )
        .expect("write app/missing.zio");
        fs::write(
            dir.join("std/src/json.zio"),
            "(module std/json (edition 1) (export [tag]))\n(def tag \"json-v1\")",
        )
        .expect("write std/src/json.zio");
        fs::write(
            dir.join("pkg/base.zio"),
            "(module pkg/base (edition 1) (export [run]))\n(defun run (x) (+ x 1))",
        )
        .expect("write pkg/base.zio");
        let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
        let ctx = bootstrap::language_context(roots).expect("language context");
        Root { dir, ctx }
    }

    fn run_vm(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        bytecode::run_source(&self.ctx, name, src)
    }

    fn run_ast(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        bootstrap::eval_source(&self.ctx, name, src)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const BOTH_FACES: [(&str, fn(&Root, &str, &str) -> Result<Value, EvalError>); 2] =
    [("vm", Root::run_vm), ("ast", Root::run_ast)];

/// `::foo` inside the defining module reads as `:<module-path>/foo` —
/// the canonical slash spelling — at definition time, on both faces.
#[test]
fn scoped_current_module_keyword() {
    let root = Root::new("scoped");
    let script = "(require [app/http/server :refer []]) app/http/server/kw";
    for (face, run) in BOTH_FACES {
        let value =
            run(&root, "script", script).unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, kw("app/http/server/ready"), "{face} face");
    }
}

/// The expanded keyword is an ORDINARY keyword afterwards: it prints and
/// reads back as `:app/http/server/ready`, and quote sees the same value.
#[test]
fn quoted_namespace_keyword_expands() {
    let root = Root::new("quoted");
    // The quoted data lives INSIDE the defining module: the quote seam
    // expands under the quoting environment's scope, and a script owns
    // no module path (its own quoted ::ready would be the typed
    // script-level refusal the scoped test pins).
    let script = "(require [app/http/server :refer []]) app/http/server/quoted";
    for (face, run) in BOTH_FACES {
        let value =
            run(&root, "script", script).unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        let items = match &value {
            Value::Vector(items) => items.iter().cloned().collect::<Vec<_>>(),
            other => panic!("{face} face: expected vector, got {other:?}"),
        };
        assert_eq!(items[0], kw("app/http/server/ready"), "{face} quote");
        let Value::Map(map) = &items[1] else {
            panic!("{face} face: expected map, got {:?}", items[1])
        };
        assert_eq!(
            map.get(&kw("app/http/server/ready")),
            Some(&Value::Integer(7)),
            "{face} quoted map key"
        );
        let Value::Vector(inner) = &items[2] else {
            panic!("{face} face: expected vector, got {:?}", items[2])
        };
        assert_eq!(
            inner[0],
            kw("app/http/server/ready"),
            "{face} quoted vector"
        );
    }
}

/// `::alias/foo` expands through the loader-verified prefix table — the
/// alias target is the loader's resolved canonical module path.
#[test]
fn alias_keyword_expands_to_canonical_path() {
    let root = Root::new("alias");
    let script = "(require [app/user :refer []]) app/user/alias-kw";
    for (face, run) in BOTH_FACES {
        let value =
            run(&root, "script", script).unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, kw("std/json/ok"), "{face} face");
    }
}

/// A script-level v1 require installs a prefix table too: the alias form
/// works there, while the module-own form (`::ready`, no alias) stays a
/// typed rejection — a script owns no module path.
#[test]
fn script_scope_alias_works_and_own_form_is_refused() {
    let root = Root::new("script-scope");
    let alias_script = "(require [std/json :as json]) ::json/ok";
    for (face, run) in BOTH_FACES {
        let value = run(&root, "script", alias_script)
            .unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, kw("std/json/ok"), "{face} alias");
    }
    let own_script = "::ready";
    for (face, run) in BOTH_FACES {
        let error = run(&root, "script", own_script)
            .expect_err("{face} face: script ::ready must be refused");
        assert!(
            error.to_string().contains("::ready") && error.to_string().contains("module"),
            "{face} face typed rejection, got: {error}"
        );
    }
}

/// The keyword call head `(::ready m)` reads as `(get m :ready-expanded)`.
#[test]
fn keyword_head_uses_expanded_key() {
    let root = Root::new("head");
    let script = "(require [app/http/server :refer []]) \
                  (app/http/server/head app/http/server/tag-map)";
    for (face, run) in BOTH_FACES {
        let value =
            run(&root, "script", script).unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, Value::Integer(41), "{face} face");
    }
}

/// A namespace keyword naming an unregistered alias is a typed refusal
/// listing the registered prefixes — module install fails on both faces.
#[test]
fn missing_alias_is_typed_refusal() {
    let root = Root::new("missing-alias");
    let script = "(require [app/missing :refer []]) 1";
    for (face, run) in BOTH_FACES {
        let error =
            run(&root, "script", script).expect_err("{face} face: missing alias must be refused");
        let message = error.to_string();
        assert!(
            message.contains("::nope/x") && message.contains("json"),
            "{face} face refusal must name the token and registered prefixes, got: {error}"
        );
    }
}

/// The empty member spellings (`::`, `::alias/`) are typed refusals.
#[test]
fn empty_member_is_typed_refusal() {
    let root = Root::new("empty-member");
    for (face, run) in BOTH_FACES {
        for token in ["::", "::json/"] {
            let error =
                run(&root, "script", token).expect_err("{face} face: {token} must be refused");
            assert!(
                error
                    .to_string()
                    .contains(&format!("keyword must have a non-empty name: {token}")),
                "{face} face typed refusal for {token}, got: {error}"
            );
        }
    }
}

/// INVOKE CONTEXT MUST NOT CHANGE THE DEFINING MODULE'S LITERAL: a
/// compiled/defined function keeps its defining module's expansion even
/// when the caller required the same alias spelling to a DIFFERENT
/// module. Never a dynamic caller alias.
#[test]
fn external_invocation_keeps_defining_module_literal() {
    let root = Root::new("invoke-context");
    // The caller's own `::json/ok` would read as :pkg/base/ok here — the
    // callee must still answer :std/json/ok.
    let script = "(require [pkg/base :as json :refer []]) \
                  (require [app/user :refer []]) \
                  [app/user/alias-kw ::json/ok]";
    for (face, run) in BOTH_FACES {
        let value =
            run(&root, "script", script).unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        let Value::Vector(items) = &value else {
            panic!("{face} face: expected vector, got {value:?}")
        };
        assert_eq!(items[0], kw("std/json/ok"), "{face} callee literal");
        assert_eq!(items[1], kw("pkg/base/ok"), "{face} caller literal");
    }
}

/// The AST-face refusal carries the original token's span.
#[test]
fn ast_refusal_carries_span() {
    let root = Root::new("span");
    let error = root
        .run_ast("script", "\n  ::ready")
        .expect_err("script ::ready must be refused");
    let span = error.span_context().span;
    assert!(
        span.is_some_and(|span| span.line == 2),
        "expected the ::ready token's span (line 2), got {span:?}"
    );
}

/// Plain `:foo` is untouched everywhere: evaluation, quote, map keys,
/// get, equality.
#[test]
fn plain_keywords_are_unchanged() {
    let root = Root::new("plain");
    let script = "(require [app/http/server :refer []]) \
                  [:foo ':foo {:foo 1} (get {:foo 5} :foo) (= :a :a) \
                   app/http/server/kw]";
    for (face, run) in BOTH_FACES {
        let value =
            run(&root, "script", script).unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        let Value::Vector(items) = &value else {
            panic!("{face} face: expected vector, got {value:?}")
        };
        assert_eq!(items[0], kw("foo"), "{face} eval");
        assert_eq!(items[1], kw("foo"), "{face} quote");
        let Value::Map(map) = &items[2] else {
            panic!("{face} face: expected map, got {:?}", items[2])
        };
        assert!(map.contains_key(&kw("foo")), "{face} map key");
        assert_eq!(items[3], Value::Integer(5), "{face} get");
        assert_eq!(items[4], Value::Boolean(true), "{face} equality");
        assert_eq!(items[5], kw("app/http/server/ready"), "{face} expanded");
    }
}
