use crate::span::BytePos;

/// A token produced by the tokenizer, carrying its byte offset in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub text: String,
    pub start: BytePos,
}

impl Token {
    pub fn new(text: String, start: BytePos) -> Self {
        Token { text, start }
    }

    /// Byte offset of the first byte after this token.
    pub fn end(&self) -> BytePos {
        BytePos(self.start.0 + self.text.len())
    }
}

/// Tokenize the input string into a sequence of tokens with byte positions.
pub fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some(&(pos, c)) = chars.peek() {
        let start = BytePos(pos);
        match c {
            '(' | ')' | '[' | ']' | '{' | '}' | '\'' => {
                tokens.push(Token::new(c.to_string(), start));
                chars.next();
            }
            // Quasiquote: `x → (quasiquote x)
            '`' => {
                tokens.push(Token::new("`".to_string(), start));
                chars.next();
            }
            // Unquote (ADR-052): ,x → (unquote x), ,@x → (unquote-splicing
            // x). The `~`/`~@` spellings are retired — a lone `~` is an
            // ordinary symbol character now.
            ',' => {
                chars.next();
                if chars.peek().map(|&(_, c)| c) == Some('@') {
                    chars.next();
                    tokens.push(Token::new(",@".to_string(), start));
                } else {
                    tokens.push(Token::new(",".to_string(), start));
                }
            }
            // Dispatch macro: the reader owns the dispatch decision
            // (ADR-034). `#` splits off only before a known dispatch
            // character; any other continuation is atomized here and
            // refused by the reader as an unknown dispatch. ADR-037 adds
            // `#|` to the known set: a block comment is scanned here and
            // consumed with whitespace status.
            '#' => {
                chars.next(); // consume the '#'
                match chars.peek().map(|&(_, c)| c) {
                    Some('(') | Some('{') | Some('\\') | Some('\'') | Some('"') => {
                        // Emit '#' as a separate token, the reader handles the dispatch
                        tokens.push(Token::new("#".to_string(), start));
                    }
                    // ADR-053: the complex dispatch `#C(` joins the known
                    // set — but only when a paren follows. An unknown
                    // dispatch like `#car` stays ONE token, so its error
                    // names the whole thing (ADR-034).
                    Some('C') | Some('c') | Some('F') | Some('f') => {
                        // ADR-070: `#f(inf)` joins the known set the same
                        // way `#C(` does — the letter splits only when a
                        // paren follows; `#foo` still atomizes whole.
                        let mut lookahead = chars.clone();
                        lookahead.next(); // the C/c or F/f
                        let followed_by_paren =
                            lookahead.peek().map(|&(_, c)| c) == Some('(');
                        if followed_by_paren {
                            tokens.push(Token::new("#".to_string(), start));
                        } else {
                            let mut atom = "#".to_string();
                            while let Some(&(_, c)) = chars.peek() {
                                if c.is_whitespace() || "()[]{}'\",".contains(c) || c == ';' {
                                    break;
                                }
                                atom.push(chars.next().unwrap().1);
                            }
                            tokens.push(Token::new(atom, start));
                        }
                    }
                    Some('|') => {
                        // ADR-037 block comment `#| … |#`, nestable. A
                        // comment that terminates emits nothing (whitespace
                        // status); one that runs to EOF surfaces as a `#|`
                        // marker token the reader refuses as unterminated.
                        chars.next(); // consume the '|'
                        let mut depth = 1usize;
                        let mut terminated = false;
                        while let Some((_, c)) = chars.next() {
                            if c == '|' && chars.peek().map(|&(_, n)| n) == Some('#') {
                                chars.next();
                                depth -= 1;
                                if depth == 0 {
                                    terminated = true;
                                    break;
                                }
                            } else if c == '#' && chars.peek().map(|&(_, n)| n) == Some('|') {
                                chars.next();
                                depth += 1;
                            }
                        }
                        if !terminated {
                            tokens.push(Token::new("#|".to_string(), start));
                        }
                    }
                    _ => {
                        let mut atom = "#".to_string();
                        while let Some(&(_, c)) = chars.peek() {
                            if c.is_whitespace() || "()[]{}'\",".contains(c) || c == ';' {
                                break;
                            }
                            atom.push(chars.next().unwrap().1);
                        }
                        tokens.push(Token::new(atom, start));
                    }
                }
            }
            '"' => {
                let mut s = String::new();
                s.push(chars.next().unwrap().1); // opening "
                while let Some(&(_, c)) = chars.peek() {
                    match c {
                        '\\' => {
                            s.push(chars.next().unwrap().1);
                            if let Some((_, next_c)) = chars.next() {
                                s.push(next_c);
                            }
                        }
                        '"' => {
                            s.push(chars.next().unwrap().1);
                            break;
                        }
                        _ => {
                            s.push(chars.next().unwrap().1);
                        }
                    }
                }
                tokens.push(Token::new(s, start));
            }
            _ if c.is_whitespace() => {
                chars.next();
            }
            ';' => {
                // Comment, skip until newline
                while let Some((_, c)) = chars.next() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '\\' => {
                // A character dispatch payload includes one delimiter scalar,
                // or a named character up to the next token boundary.
                let mut atom = String::from("\\");
                chars.next();
                if let Some(&(_, first)) = chars.peek() {
                    atom.push(chars.next().unwrap().1);
                    if !first.is_whitespace() && !"()[]{}'\";".contains(first) {
                        while let Some(&(_, next)) = chars.peek() {
                            if next.is_whitespace() || "()[]{}'\";".contains(next) {
                                break;
                            }
                            atom.push(chars.next().unwrap().1);
                        }
                    }
                }
                tokens.push(Token::new(atom, start));
            }
            _ => {
                let mut atom = String::new();
                while let Some(&(_, c)) = chars.peek() {
                    // `#` is not a boundary here (ADR-034): only a token
                    // whose first character is `#` goes through dispatch.
                    // `,` is the unquote prefix (ADR-052) — it terminates
                    // an atom instead of joining one.
                    if c.is_whitespace() || "()[]{}'\",".contains(c) || c == ';' {
                        break;
                    }
                    atom.push(chars.next().unwrap().1);
                }
                if !atom.is_empty() {
                    tokens.push(Token::new(atom, start));
                }
            }
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tokenize_empty() {
        assert!(tokenize("").is_empty());
        assert!(tokenize("   ").is_empty());
    }

    #[test]
    fn test_tokenize_parens() {
        let toks = tokenize("(a b)");
        assert_eq!(toks.len(), 4);
        assert_eq!(toks[0].text, "(");
        assert_eq!(toks[1].text, "a");
        assert_eq!(toks[2].text, "b");
        assert_eq!(toks[3].text, ")");
        // Byte positions
        assert_eq!(toks[0].start, BytePos(0));
        assert_eq!(toks[1].start, BytePos(1));
        assert_eq!(toks[2].start, BytePos(3));
        assert_eq!(toks[3].start, BytePos(4));
    }

    #[test]
    fn test_tokenize_vectors() {
        let toks = tokenize("[1 2]");
        assert_eq!(toks.len(), 4);
        assert_eq!(toks[0].text, "[");
        assert_eq!(toks[1].text, "1");
        assert_eq!(toks[2].text, "2");
        assert_eq!(toks[3].text, "]");
    }

    #[test]
    fn test_tokenize_maps() {
        let toks = tokenize("{:a 1}");
        assert_eq!(toks.len(), 4);
        assert_eq!(toks[0].text, "{");
        assert_eq!(toks[1].text, ":a");
        assert_eq!(toks[2].text, "1");
        assert_eq!(toks[3].text, "}");
    }

    #[test]
    fn test_tokenize_quote() {
        let toks = tokenize("'x");
        assert_eq!(toks.len(), 2);
        assert_eq!(toks[0].text, "'");
        assert_eq!(toks[1].text, "x");
    }

    #[test]
    fn test_tokenize_string() {
        let toks = tokenize(r#""hello world""#);
        assert_eq!(toks.len(), 1);
        assert_eq!(toks[0].text, r#""hello world""#);
    }

    #[test]
    fn test_tokenize_comment() {
        let toks = tokenize("a ; comment\n b");
        assert_eq!(toks.len(), 2);
        assert_eq!(toks[0].text, "a");
        assert_eq!(toks[1].text, "b");
    }

    #[test]
    fn test_tokenize_block_comment() {
        // ADR-037: a closed `#| … |#` has whitespace status — it emits no
        // token and nesting is counted, so inner `|#` does not close early.
        assert!(tokenize("#| comment |#").is_empty());
        assert_eq!(tokenize("#| a |# b").len(), 1);
        assert_eq!(tokenize("#| #| nested |# still |# x").len(), 1);
        assert_eq!(tokenize("#||# x").len(), 1);
        // Byte positions skip the comment.
        let toks = tokenize("#| x |# y");
        assert_eq!(toks.len(), 1);
        assert_eq!(toks[0].start, BytePos(8));
        // An unterminated comment surfaces as the `#|` marker token the
        // reader refuses; everything after it is comment body.
        let toks = tokenize("#| never closed");
        assert_eq!(toks.len(), 1);
        assert_eq!(toks[0].text, "#|");
        assert_eq!(toks[0].start, BytePos(0));
        // A block comment inside a line comment is comment text.
        assert!(tokenize("; #| not a block |#\nx").len() == 1);
    }

    #[test]
    fn test_tokenize_nested() {
        let toks = tokenize("(+ 1 (* 2 3))");
        assert_eq!(toks.len(), 9);
        let texts: Vec<&str> = toks.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, vec!["(", "+", "1", "(", "*", "2", "3", ")", ")"]);
    }

    #[test]
    fn test_tokenize_deep() {
        let mut input = String::new();
        for _ in 0..1000 {
            input.push('(');
        }
        input.push('1');
        for _ in 0..1000 {
            input.push(')');
        }
        let toks = tokenize(&input);
        assert_eq!(toks.len(), 2001);
        assert_eq!(toks[0].text, "(");
        assert_eq!(toks[1000].text, "1");
        assert_eq!(toks[2000].text, ")");
    }
}
