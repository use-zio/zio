//! End-to-end contracts for pure-Zio core libraries (`libs/std/src/json.zio` and
//! `libs/std/src/archive.zio`, TASK-25 / `docs/design/core-boundary.org`).
//!
//! Both modules live in Layer 2 (pure Zio stdlib + effect protocol) and must
//! execute with zero Rust `serde_json` or `zip`/`tar`/`flate2` dependencies.

use std::path::PathBuf;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;

fn libs_ctx() -> zio_core::context::EvalContext {
    let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
    let roots = ModuleRoots::new(vec![libs_dir]).expect("libs module roots");
    bootstrap::language_context(roots).expect("language context")
}

fn eval_with_libs(name: &str, src: &str) -> Result<Value, String> {
    let ctx = libs_ctx();
    bytecode::run_source(&ctx, name, src).map_err(|e| format!("{e}"))
}

// ── libs/std/src/json.zio: RFC 8259 & Zio tag protocol ───────────────────

#[test]
fn pure_zio_json_primitives_numbers_and_nested_structures() {
    let program = r#"
(require [std/json :refer [json-stringify json-parse]])

(let ((parsed-null  (json-parse "  null \t\r\n"))
      (parsed-true  (json-parse "true"))
      (parsed-false (json-parse "false"))
      (parsed-int   (json-parse "-42"))
      (parsed-zero  (json-parse "0"))
      (parsed-float (json-parse "-0.125"))
      (parsed-sci1  (json-parse "1.25e2"))
      (parsed-sci2  (json-parse "5E-2"))
      (parsed-empty-arr (json-parse " [ ] "))
      (parsed-empty-obj (json-parse " { } "))
      (nested (json-parse "{\"items\":[1,{\"ok\":true,\"empty\":[]}],\"count\":2}")))
  (vector
    (nil? parsed-null)
    parsed-true
    parsed-false
    parsed-int
    parsed-zero
    parsed-float
    parsed-sci1
    parsed-sci2
    (= (length parsed-empty-arr) 0)
    (= (count parsed-empty-obj) 0)
    (get nested "count")
    (get (nth (get nested "items") 1) "ok")
    (json-stringify (list 1 2 3))
    (json-stringify (hash-map))))
"#;
    let val = eval_with_libs("json-primitives", program).expect("json primitives");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(items[0], Value::Boolean(true));
    assert_eq!(items[1], Value::Boolean(true));
    assert_eq!(items[2], Value::Boolean(false));
    assert_eq!(items[3], Value::Integer(-42));
    assert_eq!(items[4], Value::Integer(0));
    assert_eq!(items[5], Value::Float(-0.125));
    assert_eq!(items[6], Value::Float(125.0));
    assert_eq!(items[7], Value::Float(0.05));
    assert_eq!(items[8], Value::Boolean(true));
    assert_eq!(items[9], Value::Boolean(true));
    assert_eq!(items[10], Value::Integer(2));
    assert_eq!(items[11], Value::Boolean(true));
    assert_eq!(items[12], Value::String("[1,2,3]".into()));
    assert_eq!(items[13], Value::String("{}".into()));
}

#[test]
fn pure_zio_json_escaping_unicode_and_surrogate_pairs() {
    let program = r#"
(require [std/json :refer [json-stringify json-parse]])

(let ((ctrl-str (str (char->string (integer->char 0))
                     (char->string (integer->char 8))
                     (char->string (integer->char 9))
                     (char->string (integer->char 10))
                     (char->string (integer->char 12))
                     (char->string (integer->char 13))
                     (char->string (integer->char 31))
                     "\"\\")))
  (let ((encoded (json-stringify ctrl-str))
        (roundtripped (json-parse (json-stringify ctrl-str)))
        (slash (json-parse "\"a\\/b\""))
        (bmp   (json-parse "\"\\u4e2d\\u6587\""))
        (emoji (json-parse "\"\\uD83D\\uDE00\"")))
    (vector encoded
            (= roundtripped ctrl-str)
            slash
            bmp
            emoji)))
"#;
    let val = eval_with_libs("json-unicode", program).expect("json unicode");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(
        items[0],
        Value::String(r#""\u0000\b\t\n\f\r\u001f\"\\""#.into())
    );
    assert_eq!(items[1], Value::Boolean(true));
    assert_eq!(items[2], Value::String("a/b".into()));
    assert_eq!(items[3], Value::String("中文".into()));
    assert_eq!(items[4], Value::String("😀".into()));
}

#[test]
fn pure_zio_json_tagged_values_and_non_canonical_rational_preservation() {
    let program = r#"
(require [std/json :refer [json-stringify json-parse]])

(let* ((sample (hash-map :z :my-kw
                        :y 'my-sym
                        :r (/ -3 4)
                        :arr (vector :a 'b (/ 1 3))))
      (encoded (json-stringify sample))
      (decoded (json-parse encoded))
      (non-canon-1 (json-parse "{\"$rational\":\"2/4\"}"))
      (non-canon-2 (json-parse "{\"$rational\":\"4/2\"}"))
      (non-canon-3 (json-parse "{\"$rational\":\"1/0\"}"))
      (extra-key   (json-parse "{\"$rational\":\"1/3\",\"extra\":1}")))
  (vector
    encoded
    (= (get decoded "z") :my-kw)
    (= (get decoded "y") 'my-sym)
    (= (get decoded "r") (/ -3 4))
    (= (type (get decoded "r")) :rational)
    (= (nth (get decoded "arr") 0) "a")
    (= (nth (get decoded "arr") 1) "b")
    (= (nth (get decoded "arr") 2) (/ 1 3))
    (= (type non-canon-1) :map)
    (= (get non-canon-1 "$rational") "2/4")
    (= (type non-canon-2) :map)
    (= (type non-canon-3) :map)
    (= (type extra-key) :map)))
"#;
    let val = eval_with_libs("json-tags", program).expect("json tags");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(
        items[0],
        Value::String(
            r#"{"arr":["a","b",{"$rational":"1/3"}],"r":{"$rational":"-3/4"},"y":{"$symbol":"my-sym"},"z":{"$keyword":"my-kw"}}"#
                .into()
        )
    );
    for (idx, item) in items.iter().enumerate().skip(1) {
        assert_eq!(
            item,
            &Value::Boolean(true),
            "assertion at index {idx} failed"
        );
    }
}

#[test]
fn pure_zio_json_rfc8259_parse_and_encode_error_boundaries() {
    let parse_error_cases = [
        r#"(json-parse "")"#,
        r#"(json-parse "   ")"#,
        r#"(json-parse 123)"#,
        r#"(json-parse "01")"#,
        r#"(json-parse "-01")"#,
        r#"(json-parse "1.")"#,
        r#"(json-parse "1e")"#,
        r#"(json-parse "1e+")"#,
        r#"(json-parse "[1, 2,]")"#,
        r#"(json-parse "{\"a\":1,}")"#,
        r#"(json-parse "{a:1}")"#,
        r#"(json-parse "{\"a\" 1}")"#,
        r#"(json-parse "tru")"#,
        r#"(json-parse "fals")"#,
        r#"(json-parse "nul")"#,
        r#"(json-parse "123 trailing")"#,
        r#"(json-parse "\"unterminated")"#,
        r#"(json-parse "\"bad\\xescape\"")"#,
        r#"(json-parse "\"\\u12\"")"#,
        r#"(json-parse "\"\\u12GG\"")"#,
        r#"(json-parse "\"\\uD83D\"")"#,
        r#"(json-parse "\"\\uD83D\\u0041\"")"#,
        r#"(json-parse "\"\\uDC00\"")"#,
        r#"(json-parse (str "\"" (char->string (integer->char 10)) "\""))"#,
    ];

    let ctx = libs_ctx();
    ctx.env
        .set("*test-inf*".into(), Value::Float(f64::INFINITY));
    ctx.env.set("*test-nan*".into(), Value::Float(f64::NAN));

    let encode_error_cases = [
        r#"(json-stringify (hash-map "$reserved" 1))"#,
        r#"(json-stringify (hash-map :$reserved 1))"#,
        r#"(json-stringify (hash-map :a 1 "a" 2))"#,
        r#"(json-stringify (hash-map 42 "int-key"))"#,
        r#"(json-stringify *test-inf*)"#,
        r#"(json-stringify *test-nan*)"#,
        r#"(json-stringify (fn (x) x))"#,
    ];

    let mut batch = String::from(
        "(require [std/json :refer [json-stringify json-parse]])
         (defun expect-err (thunk) (try (do (thunk) false) (catch :any true)))
         (vector
",
    );
    for case in parse_error_cases.iter().chain(encode_error_cases.iter()) {
        batch.push_str(&format!(
            "  (expect-err (fn () {case}))
"
        ));
    }
    batch.push_str(
        ")
",
    );

    let res = bytecode::run_source(&ctx, "json-err-batch", &batch).expect("json error batch");
    let Value::Vector(flags) = res else {
        panic!("expected vector, got {res:?}");
    };
    for (idx, (case, flag)) in parse_error_cases
        .iter()
        .chain(encode_error_cases.iter())
        .zip(flags.iter())
        .enumerate()
    {
        assert_eq!(
            flag,
            &Value::Boolean(true),
            "case #{idx} ({case}) did not raise an error"
        );
    }

    // Pin exact condition tags on representative parse & encode failures.
    let parse_err = bytecode::run_source(&ctx, "json-parse-tag", r#"(json-parse "01")"#)
        .expect_err("leading zero must fail")
        .to_string();
    assert!(parse_err.contains("JsonParseError"), "got {parse_err}");
    let encode_err = bytecode::run_source(
        &ctx,
        "json-encode-tag",
        r#"(json-stringify (hash-map "$bad" 1))"#,
    )
    .expect_err("reserved $ key must fail")
    .to_string();
    assert!(encode_err.contains("JsonEncodeError"), "got {encode_err}");
}

#[cfg(feature = "json")]
#[test]
fn pure_zio_json_matches_rust_builtin_parity() {
    let program = r#"
(require [std/json :as zj])

(let ((fixture (hash-map :name "zio\n\"v1\""
                         :nums (vector 0 -7 3.5 (/ 2 5))
                         :flags (vector true false nil)
                         :kind :core
                         :sym 'alpha
                         :nested (hash-map :b "two" :a "one"))))
  (let ((zio-str  (zj/json-stringify fixture))
        (rust-str (json-stringify fixture)))
    (vector (= zio-str rust-str)
            (= (zj/json-parse zio-str) (json-parse rust-str))
            zio-str)))
"#;
    let val = eval_with_libs("json-parity", program).expect("json parity");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(
        items[0],
        Value::Boolean(true),
        "std/json and Rust builtins/json stringify diverged: {:?}",
        items[2]
    );
    assert_eq!(
        items[1],
        Value::Boolean(true),
        "std/json and Rust builtins/json parse diverged"
    );
}

// ── libs/std/src/archive.zio: ADR-045 validation & Effect injection ──────

#[test]
fn pure_zio_archive_defaults_and_entry_name_validation_matrix() {
    let program = r#"
(require [std/archive :refer [*default-max-entries* *default-max-entry-bytes*
                              *default-max-total-bytes* *default-max-compression-ratio*
                              default-limits make-entry validate-entry-name]])

(let ((lim (default-limits))
      (e1 (make-entry "res/a.txt" "hello"))
      (e2 (make-entry "snapshotX/ok" "not-reserved"))
      (e3 (make-entry "res/Mode" "case-a"))
      (e4 (make-entry "res/mode" "case-b")))
  (vector
    *default-max-entries*
    *default-max-entry-bytes*
    *default-max-total-bytes*
    *default-max-compression-ratio*
    (slot-value lim 'max-entries)
    (slot-value lim 'max-entry-bytes)
    (slot-value lim 'max-total-bytes)
    (slot-value lim 'max-compression-ratio)
    (slot-value e1 'name)
    (slot-value e1 'bytes)
    (validate-entry-name (slot-value e2 'name))
    (not (= (slot-value e3 'name) (slot-value e4 'name)))))
"#;
    let ctx = libs_ctx();
    let val = bytecode::run_source(&ctx, "archive-defaults", program).expect("archive defaults");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(items[0], Value::Integer(100_000));
    assert_eq!(items[1], Value::Integer(536_870_912));
    assert_eq!(items[2], Value::Integer(1_073_741_824));
    assert_eq!(items[3], Value::Integer(100));
    assert_eq!(items[4], Value::Integer(100_000));
    assert_eq!(items[5], Value::Integer(536_870_912));
    assert_eq!(items[6], Value::Integer(1_073_741_824));
    assert_eq!(items[7], Value::Integer(100));
    assert_eq!(items[8], Value::String("res/a.txt".into()));
    assert_eq!(items[9], Value::String("hello".into()));
    assert_eq!(items[10], Value::String("snapshotX/ok".into()));
    assert_eq!(items[11], Value::Boolean(true));

    let bad_names = [
        r#"123"#,
        r#""""#,
        r#""/abs.txt""#,
        r#""trailing/""#,
        r#""a\\b""#,
        r#""C:drive/x""#,
        r#""../escape.txt""#,
        r#""dir/../escape.txt""#,
        r#""a/./b""#,
        r#""a//b""#,
        r#""manifest.zio""#,
        r#""snapshot/graph.json""#,
        r#""hooks/01.zio""#,
        r#"(str "tab" (char->string (integer->char 9)) "name")"#,
        r#"(str "nl" (char->string (integer->char 10)) "name")"#,
        r#"(str "del" (char->string (integer->char 127)) "name")"#,
    ];

    let ctx = libs_ctx();
    let mut batch = String::from(
        "(require [std/archive :refer [validate-entry-name]])
         (defun expect-err (thunk) (try (do (thunk) false) (catch :any true)))
         (vector
",
    );
    for bad in &bad_names {
        batch.push_str(&format!(
            "  (expect-err (fn () (validate-entry-name {bad})))
"
        ));
    }
    batch.push_str(
        ")
",
    );

    let res = bytecode::run_source(&ctx, "archive-bad-batch", &batch).expect("archive bad batch");
    let Value::Vector(flags) = res else {
        panic!("expected vector, got {res:?}");
    };
    for (idx, (bad, flag)) in bad_names.iter().zip(flags.iter()).enumerate() {
        assert_eq!(
            flag,
            &Value::Boolean(true),
            "bad entry #{idx} ({bad}) was not rejected"
        );
    }

    // Pin exact ArchiveArgument condition tag.
    let arg_err = bytecode::run_source(
        &ctx,
        "archive-arg-tag",
        r#"(validate-entry-name "snapshot/graph.json")"#,
    )
    .expect_err("reserved name must fail")
    .to_string();
    assert!(arg_err.contains("ArchiveArgument"), "got {arg_err}");
}

#[test]
fn pure_zio_archive_effect_injection_and_polymorphic_handlers() {
    let program = r#"
(require [std/io :refer [IOEffect]])
(require [std/archive :refer [ArchiveEffect ZipPack ZipUnpack TarGzExtract Sha256Digest
                              ArchiveEntry ArchiveLimits
                              make-entry zip-pack zip-unpack tar-gz-extract sha256-hex]])

;; 1. Specific handlers intercepting each ArchiveEffect op and resuming
(def specific-res
  (handle
    (let ((e1 (make-entry "res/a.txt" "hello")))
      (let ((packed-default (zip-pack (vector e1)))
            (packed-nondet  (zip-pack (vector e1) :deterministic false))
            (unpacked-def   (zip-unpack "zip-bytes"))
            (unpacked-cust  (zip-unpack "zip-bytes"
                              :limits (make-instance ArchiveLimits
                                        :max-entries 4
                                        :max-entry-bytes 1024
                                        :max-total-bytes 4096
                                        :max-compression-ratio 10)))
            (tar-res        (tar-gz-extract "tgz-bytes"))
            (digest         (sha256-hex "hello")))
        (vector packed-default packed-nondet unpacked-def unpacked-cust tar-res digest)))
    (ZipPack (op)
      (resume (vector (length (slot-value op 'entries))
                      (slot-value op 'deterministic))))
    (ZipUnpack (op)
      (resume (slot-value (slot-value op 'limits) 'max-entries)))
    (TarGzExtract (op)
      (resume (vector (slot-value op 'bytes)
                      (slot-value (slot-value op 'limits) 'max-compression-ratio))))
    (Sha256Digest (op)
      (resume (str "sha256:" (slot-value op 'bytes))))))

;; 2. Polymorphic catch via ArchiveEffect and IOEffect superclasses
(def via-archive-effect
  (handle (sha256-hex "abc")
    (ArchiveEffect (op) (resume (class-name op)))))

(def via-io-effect
  (handle (zip-pack (vector))
    (IOEffect (op) (resume (class-name op)))))

;; 3. Handler can abort/decline with a typed error without resuming
(def declined-err
  (try
    (handle (zip-unpack "huge-blob")
      (ZipUnpack (op) (error 'ArchiveLimitError "exceeded max-total-bytes")))
    (catch :any :limit-hit)))

(vector specific-res via-archive-effect via-io-effect declined-err)
"#;
    let val = eval_with_libs("archive-effects", program).expect("archive effects");
    let Value::Vector(top) = val else {
        panic!("expected vector, got {val:?}");
    };
    let Value::Vector(specific) = &top[0] else {
        panic!("expected specific results vector, got {:?}", top[0]);
    };
    assert_eq!(
        specific[0],
        Value::Vector(std::sync::Arc::new(
            vec![Value::Integer(1), Value::Boolean(true)].into()
        ))
    );
    assert_eq!(
        specific[1],
        Value::Vector(std::sync::Arc::new(
            vec![Value::Integer(1), Value::Boolean(false)].into()
        ))
    );
    assert_eq!(specific[2], Value::Integer(100_000));
    assert_eq!(specific[3], Value::Integer(4));
    assert_eq!(
        specific[4],
        Value::Vector(std::sync::Arc::new(
            vec![Value::String("tgz-bytes".into()), Value::Integer(100)].into()
        ))
    );
    assert_eq!(specific[5], Value::String("sha256:hello".into()));
    assert_eq!(top[1], Value::Symbol("Sha256Digest".into()));
    assert_eq!(top[2], Value::Symbol("ZipPack".into()));
    assert_eq!(top[3], Value::Keyword("limit-hit".into()));
}

#[test]
fn pure_zio_archive_unhandled_effect_fails_closed() {
    let program = r#"
(require [std/archive :refer [sha256-hex]])
(sha256-hex "hello")
"#;
    let err = eval_with_libs("archive-unhandled", program)
        .expect_err("unhandled ArchiveEffect must fail closed");
    assert!(
        err.contains("Sha256Digest") || err.contains("unhandled"),
        "unexpected error for unhandled archive effect: {err}"
    );
}

#[test]
fn libs_and_toolchain_physical_separation_and_unidirectional_layers() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let libs = root.join("libs");
    let toolchain = root.join("toolchain");

    // Toolchain modules live under toolchain/, not libs/; libs/zio merged into libs/std.
    assert!(
        !libs.join("pkg").exists(),
        "libs/pkg must be relocated to toolchain/pkg"
    );
    assert!(
        !libs.join("plugins").exists(),
        "libs/plugins must be relocated to toolchain/plugins"
    );
    assert!(
        !libs.join("zio").exists(),
        "libs/zio must be merged into unified libs/std"
    );
    assert!(toolchain.join("pkg/src/manifest.zio").is_file());
    assert!(toolchain.join("plugins/src/procs.zio").is_file());
    for pkg in ["std", "zdb", "rill", "numa", "interop"] {
        assert!(
            libs.join(pkg).join("package.zio").is_file(),
            "libs/{pkg}/package.zio must exist"
        );
    }

    // Enforce unidirectional layering:
    //   libs/std/* cannot require zdb/*, numa/*, rill/*, interop/*, pkg/*, plugins/*
    let check_dir = |dir: &std::path::Path, forbidden: &[&str]| {
        if !dir.exists() {
            return;
        }
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).expect("read dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("zio") {
                    let src = std::fs::read_to_string(&path).expect("read zio");
                    for line in src.lines() {
                        let trimmed = line.trim();
                        if trimmed.starts_with(';') {
                            continue;
                        }
                        if trimmed.contains("require") {
                            for bad in forbidden {
                                assert!(
                                    !trimmed.contains(bad),
                                    "{} violates unidirectional layer boundary by referencing {}: {}",
                                    path.display(),
                                    bad,
                                    trimmed
                                );
                            }
                        }
                    }
                }
            }
        }
    };

    check_dir(
        &libs.join("std/src"),
        &["zdb/", "numa/", "rill/", "interop/", "pkg/", "plugins/"],
    );
}

#[test]
fn official_v01_batteries_and_stability_matrix_contract() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root")
        .to_path_buf();

    let readme = std::fs::read_to_string(root.join("libs/README.md"))
        .expect("libs/README.md must document the standard and official libraries");
    for required in [
        "std/io",
        "std/proc",
        "std/http",
        "std/json",
        "std/archive",
        "std/persistent",
        "std/pipeline",
        "zdb/datalog",
        "zdb/entity",
        "zdb/orm",
    ] {
        assert!(
            readme.contains(required),
            "libs/README.md missing library entry: {required}"
        );
    }

    let batteries = [
        ("libs/std/src/io.zio", "(module std/io"),
        ("libs/std/src/proc.zio", "(module std/proc"),
        ("libs/std/src/http.zio", "(module std/http"),
        ("libs/std/src/json.zio", "(module std/json"),
        ("libs/std/src/archive.zio", "(module std/archive"),
        ("libs/std/src/persistent.zio", "(module std/persistent"),
        ("libs/std/src/pipeline.zio", "(module std/pipeline"),
        ("libs/zdb/src/datalog.zio", "(module zdb/datalog"),
        ("libs/zdb/src/entity.zio", "(module zdb/entity"),
        ("libs/zdb/src/orm.zio", "(module zdb/orm"),
        (
            "libs/zdb/src/adapters/sqlite.zio",
            "(module zdb/adapters/sqlite",
        ),
        (
            "libs/zdb/src/adapters/postgres.zio",
            "(module zdb/adapters/postgres",
        ),
    ];
    for (rel, module_head) in batteries {
        let src =
            std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(
            src.contains(module_head),
            "{rel} must declare `{module_head}`"
        );
        for line in src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with(';') {
                continue;
            }
            for retired in ["(error!", "(signal-condition!", "(defpackage", "(reexport"] {
                assert!(
                    !trimmed.contains(retired),
                    "{rel} still contains retired form `{retired}`: {trimmed}"
                );
            }
        }
    }
}
