//! REPL history contract (ADR-053 决定 4, 2026-11-22).
//!
//! The CLI REPL carries the CL history feature under Lisp-1-safe spellings:
//! `*1`/`*2`/`*3` shift only on successful evaluation (CL's `*`/`**`/`***`
//! spellings are arithmetic natives in a Lisp-1, so the Clojure precedent
//! carries the feature), and `*e` records the latest error message
//! without shifting the value history. Slots start as `nil`.
//!
//! Everything runs against the real binary through a piped stdin, the
//! same discipline as image_lifecycle_contract.

use std::io::Write;
use std::process::{Command, Stdio};

/// Feed `inputs` to one REPL process, then read every output line.
fn repl_lines(inputs: &[&str]) -> Vec<String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
        .env_remove("ZIO_PATH")
        .env_remove("ZIO_HOME")
        .env("RUST_MIN_STACK", "134217728")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zio-cli");
    {
        let stdin = child.stdin.as_mut().expect("piped stdin");
        for input in inputs {
            writeln!(stdin, "{input}").expect("write input");
        }
        // EOF ends the read loop.
    }
    let output = child.wait_with_output().expect("repl run");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The values the REPL printed: the `zio> ` prompt has no newline, so a
/// one-line result rides the same line as its prompt — strip the prefix
/// and keep only prompted lines (pretty-printed compounds span lines;
/// the assertions below use one-line results only).
fn value_lines(all: &[String]) -> Vec<String> {
    all.iter()
        // An error turn's prompt re-accumulates on the same stdout line
        // ("zio> zio> 6"): strip every prefix, then keep non-empty values.
        .filter_map(|l| {
            let stripped = l.trim_start_matches("zio> ");
            if stripped.is_empty() || stripped == l {
                None
            } else {
                Some(stripped.to_owned())
            }
        })
        .collect()
}

#[test]
fn history_shifts_on_success_and_holds_on_error() {
    // Turn-by-turn trace (every successful evaluation shifts):
    //  (+ 1 2)=3        → *1=3
    //  (* 2 *1)=6       → *1=6, *2=3
    //  (error "boom")   → error, *e="boom", NO shift
    //  *1               → 6 (a successful evaluation of the old *1)
    //  (- *1 1)=5       → *1=5, *2=6, *3=3
    //  (str-contains? *e "boom")=true → *1=true, *2=5, *3=6
    //  *2               → 5 → *1=5, *2=true, *3=5
    //  (list *1 *2 *3)  → (5 true 5)
    let lines = value_lines(&repl_lines(&[
        "(+ 1 2)",
        "(* 2 *1)", // *1 is the 3 from the last turn
        "(error \"boom\")",
        "*1", // unchanged by the error: still (* 2 *1)'s 6
        "(- *1 1)",
        "(str-contains? *e \"boom\")",
        "*2",
        "(list *1 *2 *3)",
    ]));
    assert_eq!(lines.first().map(String::as_str), Some("3"), "+ 1 2");
    assert_eq!(lines.get(1).map(String::as_str), Some("6"), "(* 2 *1)");
    assert_eq!(
        lines.get(2).map(String::as_str),
        Some("6"),
        "error must not shift *1"
    );
    assert_eq!(lines.get(3).map(String::as_str), Some("5"), "(- *1 1)");
    assert_eq!(
        lines.get(4).map(String::as_str),
        Some("true"),
        "*e records the boom message"
    );
    assert_eq!(lines.get(5).map(String::as_str), Some("5"), "*2 value");
    assert_eq!(
        lines.get(6).map(String::as_str),
        Some("(5 true 5)"),
        "history list itself"
    );
}

#[test]
fn history_slots_start_as_nil() {
    let lines = value_lines(&repl_lines(&["*1", "*2", "*e"]));
    assert_eq!(
        lines.first().map(String::as_str),
        Some("nil"),
        "*1 predefines nil"
    );
    assert_eq!(lines.get(1).map(String::as_str), Some("nil"));
    assert_eq!(lines.get(2).map(String::as_str), Some("nil"));
}

#[test]
fn dotted_and_rational_read_in_repl() {
    // The REPL rides the same reader as scripts: ADR-053 literal syntax
    // works turn by turn.
    let lines = value_lines(&repl_lines(&[
        "(cons 1 2)",
        "(car '(a . b))",
        "(/ 3 2)",
        "(* *1 2)", // (* 3/2 2) — the rational from *1
    ]));
    assert_eq!(lines.first().map(String::as_str), Some("(1 . 2)"));
    assert_eq!(lines.get(1).map(String::as_str), Some("a"));
    assert_eq!(lines.get(2).map(String::as_str), Some("3/2"));
    assert_eq!(lines.get(3).map(String::as_str), Some("3"), "(* 3/2 2)");
}
