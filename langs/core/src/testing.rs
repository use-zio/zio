//! Shared test-only helpers: the minimal test reader used by unit tests
//! across this crate (`#[cfg(test)]` — compiled out of production builds).
//!
//! This is the single copy of the test mini reader (tokenizer, reader,
//! atom parser) that previously lived verbatim in `eval.rs`,
//! `special/control.rs`, and `special/letloop.rs`. It keeps the `eval.rs`
//! version, the most complete of the three copies (backquote/unquote
//! branches included). It is intentionally a minimal fixture — extending
//! its lexical coverage would change test semantics and is out of scope
//! here (docs/plan/history/audit-remediation.md R3, audit I-4).

use crate::error::ReaderError;
use crate::sexp::Sexp;

/// Tokenize `input` into mini-reader tokens (test fixture).
pub(crate) fn test_tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            '(' | ')' | '[' | ']' | '{' | '}' | '\'' => {
                tokens.push(c.to_string());
                chars.next();
            }
            // Mirror the real lexer: backquote and unquote are their
            // own tokens, with `,@` kept together.
            '`' => {
                tokens.push("`".to_string());
                chars.next();
            }
            // ADR-052: `,`/`,@` are the unquote prefixes.
            ',' => {
                chars.next();
                if chars.peek() == Some(&'@') {
                    chars.next();
                    tokens.push(",@".to_string());
                } else {
                    tokens.push(",".to_string());
                }
            }
            '"' => {
                let mut s = String::new();
                s.push(chars.next().unwrap());
                while let Some(&c) = chars.peek() {
                    match c {
                        '\\' => {
                            s.push(chars.next().unwrap());
                            if let Some(nc) = chars.next() {
                                s.push(nc);
                            }
                        }
                        '"' => {
                            s.push(chars.next().unwrap());
                            break;
                        }
                        _ => {
                            s.push(chars.next().unwrap());
                        }
                    }
                }
                tokens.push(s);
            }
            _ if c.is_whitespace() => {
                chars.next();
            }
            ';' => {
                while let Some(c) = chars.next() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => {
                let mut atom = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || "()[]{}'\",".contains(c) || c == ';' {
                        break;
                    }
                    atom.push(chars.next().unwrap());
                }
                if !atom.is_empty() {
                    tokens.push(atom);
                }
            }
        }
    }
    tokens
}

/// Read one S-expression from the token stream, returning it together
/// with "more tokens remain" (test fixture).
pub(crate) fn test_read_tokens(
    tokens: &mut std::iter::Peekable<std::vec::IntoIter<String>>,
) -> Result<(Sexp, bool), ReaderError> {
    let mut stack: Vec<(String, im::Vector<Sexp>)> = Vec::new();
    while let Some(token) = tokens.next() {
        match token.as_str() {
            "'" => {
                let (inner, _) = test_read_tokens(tokens)?;
                let quoted =
                    Sexp::List(im::vector![Sexp::Symbol("quote".into(), None), inner], None);
                if let Some(parent) = stack.last_mut() {
                    parent.1.push_back(quoted);
                } else {
                    return Ok((quoted, tokens.peek().is_some()));
                }
            }
            "`" | "," | ",@" => {
                let (inner, _) = test_read_tokens(tokens)?;
                let form = match token.as_str() {
                    "`" => "quasiquote",
                    "," => "unquote",
                    _ => "unquote-splicing",
                };
                let wrapped = Sexp::List(im::vector![Sexp::Symbol(form.into(), None), inner], None);
                if let Some(parent) = stack.last_mut() {
                    parent.1.push_back(wrapped);
                } else {
                    return Ok((wrapped, tokens.peek().is_some()));
                }
            }
            "(" | "[" | "{" => {
                stack.push((token, im::Vector::new()));
            }
            ")" | "]" | "}" => {
                let (open, items) = stack
                    .pop()
                    .ok_or_else(|| ReaderError::UnexpectedToken(token.clone()))?;
                if (open == "(" && token != ")")
                    || (open == "[" && token != "]")
                    || (open == "{" && token != "}")
                {
                    return Err(ReaderError::UnexpectedToken(token));
                }
                let val = match open.as_str() {
                    "(" => Sexp::List(items, None),
                    "[" => Sexp::Vector(items, None),
                    "{" => {
                        if items.len() % 2 != 0 {
                            return Err(ReaderError::OddMapElements);
                        }
                        let mut map = im::HashMap::new();
                        let mut iter = items.into_iter();
                        while let Some(key) = iter.next() {
                            let val = iter.next().unwrap();
                            map.insert(key, val);
                        }
                        Sexp::Map(map, None)
                    }
                    _ => unreachable!(),
                };
                if let Some(parent) = stack.last_mut() {
                    parent.1.push_back(val);
                } else {
                    return Ok((val, tokens.peek().is_some()));
                }
            }
            _ => {
                let val = test_parse_atom(&token);
                if let Some(parent) = stack.last_mut() {
                    parent.1.push_back(val);
                } else {
                    return Ok((val, tokens.peek().is_some()));
                }
            }
        }
    }
    if !stack.is_empty() {
        Err(ReaderError::UnexpectedEOF)
    } else {
        Ok((Sexp::Nil, false))
    }
}

/// Parse a single token into an atom (test fixture).
pub(crate) fn test_parse_atom(token: &str) -> Sexp {
    if token.starts_with('"') && token.ends_with('"') && token.len() >= 2 {
        let s = &token[1..token.len() - 1];
        let mut unescaped = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(nc) = chars.next() {
                    match nc {
                        'n' => unescaped.push('\n'),
                        'r' => unescaped.push('\r'),
                        't' => unescaped.push('\t'),
                        '\\' => unescaped.push('\\'),
                        '"' => unescaped.push('"'),
                        _ => unescaped.push(nc),
                    }
                }
            } else {
                unescaped.push(c);
            }
        }
        Sexp::String(unescaped, None)
    } else if token.starts_with(':') {
        Sexp::Keyword(token.strip_prefix(':').unwrap_or(token).to_string(), None)
    } else {
        match token {
            "nil" => Sexp::Nil,
            "true" => Sexp::Boolean(true),
            "false" => Sexp::Boolean(false),
            _ => {
                if let Ok(i) = token.parse::<i64>() {
                    Sexp::Integer(i, None)
                } else if let Ok(f) = token.parse::<f64>() {
                    Sexp::Float(f, None)
                } else {
                    Sexp::Symbol(token.to_string(), None)
                }
            }
        }
    }
}
