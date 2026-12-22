use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn send(w: &mut impl Write, v: Value) {
    let body = serde_json::to_vec(&v).unwrap();
    write!(w, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
    w.write_all(&body).unwrap();
    w.flush().unwrap();
}
fn recv(r: &mut impl BufRead) -> Value {
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert!(r.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(n) = line.strip_prefix("Content-Length: ") {
            length = n.trim().parse().unwrap();
        }
    }
    let mut bytes = vec![0; length];
    r.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
#[test]
fn real_stdio_edits_shadowing_unicode_modules_and_no_effects() {
    let root = std::env::temp_dir().join(format!("zio-lsp-contract-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    // The server answers with canonicalized paths; on macOS the temp dir
    // is reached through a symlink (/var → /private/var), so the test
    // must compare against the same canonical form it expects back.
    let root = root.canonicalize().unwrap();
    let canary = root.join("should-not-exist");
    std::fs::write(
        root.join("math.zio"),
        "(module math (export [twice]))\n(defun twice (x) (+ x x))\n(def private 1)",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_zio-lsp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":format!("file://{}",root.display())}}),
    );
    assert_eq!(
        recv(&mut r)["result"]["capabilities"]["positionEncoding"],
        "utf-16"
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    );
    let uri = format!("file://{}/main.zio", root.display());
    let text = format!(
        "(require [math :refer [twice]])\r\n(def x 1)\r\n(let* ((x 2)) (+ x (twice x)))\r\n; 中文😀\r\n(spit \"{}\" \"bad\")\r\n(defmacro evil () (spit \"{}\" \"bad\"))\r\n(evil)\r\n",
        canary.display(),
        canary.display()
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"zio","version":1,"text":text}}}),
    );
    assert_eq!(recv(&mut r)["params"]["diagnostics"], json!([]));
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":2,"method":"textDocument/definition","params":{"textDocument":{"uri":uri},"position":{"line":2,"character":17}}}),
    );
    let local = recv(&mut r);
    assert_eq!(
        local["result"][0]["range"]["start"],
        json!({"line":2,"character":8})
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":3,"method":"textDocument/references","params":{"textDocument":{"uri":uri},"position":{"line":2,"character":17},"context":{"includeDeclaration":true}}}),
    );
    let refs = recv(&mut r);
    assert_eq!(refs["result"].as_array().unwrap().len(), 3);
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":4,"method":"textDocument/definition","params":{"textDocument":{"uri":uri},"position":{"line":2,"character":20}}}),
    );
    assert_eq!(
        recv(&mut r)["result"][0]["uri"],
        format!("file://{}/math.zio", root.display())
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"; 中文😀\r\n(def x 1)\r\n(let* ((x 3)) x)\r\n\"中😀\" ]"}]}}),
    );
    let bad = recv(&mut r);
    assert_eq!(bad["params"]["version"], 2);
    assert_eq!(
        bad["params"]["diagnostics"][0]["range"]["start"],
        json!({"line":3,"character":6})
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":3},"contentChanges":[{"range":{"start":{"line":3,"character":6},"end":{"line":3,"character":7}},"text":""}]}}),
    );
    assert_eq!(recv(&mut r)["params"]["diagnostics"], json!([]));
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":5,"method":"textDocument/definition","params":{"textDocument":{"uri":uri},"position":{"line":2,"character":14}}}),
    );
    assert_eq!(
        recv(&mut r)["result"][0]["range"]["start"],
        json!({"line":2,"character":8})
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}}),
    );
    assert_eq!(recv(&mut r)["params"]["diagnostics"], json!([]));
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":6,"method":"shutdown","params":null}),
    );
    assert_eq!(recv(&mut r)["result"], Value::Null);
    send(&mut w, json!({"jsonrpc":"2.0","method":"exit"}));
    assert!(child.wait().unwrap().success());
    assert!(!canary.exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// ADR-098: only a legal `/`-path module registers and answers an
/// import. A retired dotted spelling, a header whose name is not a
/// legal path, a headerless file and an empty path segment resolve to
/// nothing — no cross-file jump.
#[test]
fn retired_and_headerless_module_names_never_resolve_across_files() {
    let root = std::env::temp_dir().join(format!("zio-lsp-retired-{}", std::process::id()));
    std::fs::create_dir_all(root.join("legacy")).unwrap();
    let root = root.canonicalize().unwrap();
    // A legal `/`-path header: it registers and answers its own path.
    std::fs::write(
        root.join("legacy/math.zio"),
        "(module legacy/math (export [legacy]))\n(defun legacy () 1)",
    )
    .unwrap();
    // A retired dotted header and a retired keyword header: the files
    // exist, but neither name is a legal path, so neither registers.
    std::fs::write(
        root.join("legacy/dotted.zio"),
        "(module legacy.dotted (export [dotted]))\n(defun dotted () 2)",
    )
    .unwrap();
    std::fs::write(
        root.join("legacy/keyword.zio"),
        "(module :legacy/keyword (export [keyword]))\n(defun keyword () 3)",
    )
    .unwrap();
    // A headerless file is a script: it exports nothing.
    std::fs::write(root.join("plain.zio"), "(def x 1)").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_zio-lsp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":format!("file://{}",root.display())}}),
    );
    recv(&mut r);
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    );
    let uri = format!("file://{}/main.zio", root.display());
    let text = "(require [legacy/math :refer [legacy]])\n(require [legacy/dotted :refer [dotted]])\n(require [legacy.dotted :refer [dotted2]])\n(require [:legacy/keyword :refer [keyword]])\n(require [plain :refer [x]])\n(require [app//util :refer [util]])\n(legacy)\n(dotted)\n(dotted2)\n(keyword)\n(x)\n(util)\n";
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"zio","version":1,"text":text}}}),
    );
    assert_eq!(recv(&mut r)["params"]["diagnostics"], json!([]));
    // The legal `/`-path import resolves, so the negatives below are
    // specific to their shapes and not to a broken lookup.
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":2,"method":"textDocument/definition","params":{"textDocument":{"uri":uri},"position":{"line":6,"character":1}}}),
    );
    assert_eq!(
        recv(&mut r)["result"][0]["uri"],
        format!("file://{}/legacy/math.zio", root.display())
    );
    for (id, line) in [(3, 7), (4, 8), (5, 9), (6, 10), (7, 11)] {
        send(
            &mut w,
            json!({"jsonrpc":"2.0","id":id,"method":"textDocument/definition","params":{"textDocument":{"uri":uri},"position":{"line":line,"character":1}}}),
        );
        assert_eq!(
            recv(&mut r)["result"],
            json!([]),
            "line {line} must not resolve across files"
        );
    }
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":5,"method":"shutdown","params":null}),
    );
    recv(&mut r);
    send(&mut w, json!({"jsonrpc":"2.0","method":"exit"}));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(root).unwrap();
}

/// ADR-011 / ADR-013 / ADR-016: structured diagnostic codes & hints,
/// retired form checks, sealed class static validation & hover detail,
/// deftest document symbols, and updated completion surface.
#[test]
fn adr_diagnostics_sealed_classes_deftest_and_completions() {
    let root = std::env::temp_dir().join(format!("zio-lsp-adr-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_zio-lsp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":format!("file://{}",root.display())}}),
    );
    recv(&mut r);
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    );

    let uri = format!("file://{}/adr.zio", root.display());
    let text = concat!(
        "(defclass Point () ((x :initarg :x)) (:sealed true))\n",
        "(defclass BadSub (Point) ())\n",
        "(defclass BadMeta () () (:sealed true) (:metaclass CustomMeta))\n",
        "(defclass BadFlag () () (:sealed 42))\n",
        "(deftest point-test (expect true))\n",
        "(error! \"boom\")\n",
        "(defpackage legacy)\n",
        "sealed-\n",
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"zio","version":1,"text":text}}}),
    );
    let diag_msg = recv(&mut r);
    let diags = diag_msg["params"]["diagnostics"].as_array().unwrap();
    assert_eq!(
        diags.len(),
        5,
        "expected 5 static diagnostics, got {diags:?}"
    );
    for d in diags {
        assert_eq!(d["code"], "ZIO-E004", "missing ADR-013 code in {d:?}");
        assert!(
            d["data"]["hint"].as_str().is_some_and(|h| !h.is_empty()),
            "missing hint in {d:?}"
        );
    }
    let messages: Vec<&str> = diags.iter().filter_map(|d| d["message"].as_str()).collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("cannot subclass sealed class `Point`"))
    );
    assert!(messages.iter().any(|m| m.contains("custom `:metaclass`")));
    assert!(
        messages
            .iter()
            .any(|m| m.contains("`:sealed` option must be a boolean"))
    );
    assert!(messages.iter().any(|m| m.contains("retired form `error!`")));
    assert!(
        messages
            .iter()
            .any(|m| m.contains("retired form `defpackage`"))
    );

    // Hover on `Point` surfaces `:sealed` in detail.
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":2,"method":"textDocument/hover","params":{"textDocument":{"uri":uri},"position":{"line":0,"character":11}}}),
    );
    let hover = recv(&mut r);
    let hover_text = hover["result"]["contents"]["value"].as_str().unwrap_or("");
    assert!(
        hover_text.contains(":sealed"),
        "expected :sealed in hover, got: {hover_text}"
    );

    // `deftest` appears in documentSymbol.
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":3,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":uri}}}),
    );
    let symbols = recv(&mut r);
    let names: Vec<&str> = symbols["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        names.contains(&"point-test"),
        "expected deftest in symbols: {names:?}"
    );

    // Completion returns `sealed-class?` for `sealed-`.
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":4,"method":"textDocument/completion","params":{"textDocument":{"uri":uri},"position":{"line":7,"character":7}}}),
    );
    let comp = recv(&mut r);
    let labels: Vec<&str> = comp["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    assert!(
        labels.contains(&"sealed-class?"),
        "expected sealed-class? in completion: {labels:?}"
    );

    // Parse error carries ADR-013 code + hint.
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"(def x [1 2)"}]}}),
    );
    let parse_diag = recv(&mut r);
    let p0 = &parse_diag["params"]["diagnostics"][0];
    assert_eq!(p0["code"], "ZIO-E004");
    assert!(p0["data"]["hint"].as_str().is_some());

    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":5,"method":"shutdown","params":null}),
    );
    recv(&mut r);
    send(&mut w, json!({"jsonrpc":"2.0","method":"exit"}));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(root).unwrap();
}

/// Cross-file ADR-011 D5 sealed class inheritance check and LSP codeAction
/// quick-fixes for retired forms.
#[test]
fn cross_file_sealed_subclass_and_code_actions() {
    let root = std::env::temp_dir().join(format!("zio-lsp-cross-sealed-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(
        root.join("geom.zio"),
        "(module geom (export [Point OpenShape]))\n(defclass Point () ((x :initarg :x)) (:sealed true))\n(defclass OpenShape () ())\n",
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_zio-lsp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":format!("file://{}",root.display())}}),
    );
    let init = recv(&mut r);
    assert_eq!(init["result"]["capabilities"]["codeActionProvider"], true);
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    );

    let uri = format!("file://{}/app.zio", root.display());
    let text = concat!(
        "(require [geom :as g :refer [Point OpenShape]])\n",
        "(defclass Sub1 (Point) ())\n",
        "(defclass Sub2 (g/Point) ())\n",
        "(defclass OkSub (OpenShape) ())\n",
        "(error! \"boom\")\n",
    );
    send(
        &mut w,
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"zio","version":1,"text":text}}}),
    );
    let diag_msg = recv(&mut r);
    let diags = diag_msg["params"]["diagnostics"].as_array().unwrap();
    assert_eq!(
        diags.len(),
        3,
        "expected 2 cross-file sealed + 1 retired form, got {diags:?}"
    );
    let msgs: Vec<&str> = diags.iter().filter_map(|d| d["message"].as_str()).collect();
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot subclass sealed class `Point`"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot subclass sealed class `g/Point`"))
    );
    assert!(msgs.iter().any(|m| m.contains("retired form `error!`")));

    // Request codeAction on line 4 (`(error! "boom")`).
    send(
        &mut w,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/codeAction",
            "params": {
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 4, "character": 1},
                    "end": {"line": 4, "character": 7}
                },
                "context": {"diagnostics": []}
            }
        }),
    );
    let actions = recv(&mut r);
    let arr = actions["result"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "expected 1 quickfix action, got {arr:?}");
    assert_eq!(arr[0]["kind"], "quickfix");
    assert_eq!(arr[0]["edit"]["changes"][&uri][0]["newText"], "error");

    send(
        &mut w,
        json!({"jsonrpc":"2.0","id":3,"method":"shutdown","params":null}),
    );
    recv(&mut r);
    send(&mut w, json!({"jsonrpc":"2.0","method":"exit"}));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(root).unwrap();
}
