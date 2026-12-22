use crate::span::BytePos;

/// ADR-090: what the raw foreign/DSL block probe decided about a `#` —
/// `No` is every token the probe did not claim.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RawBlock {
    #[default]
    No,
    /// A complete raw block: the lexeme `#tag…>#` is consumed without
    /// tokenizing its body, and the probe's one scan already located
    /// every part (see [`RawBlockParts`]).
    Body(Box<RawBlockParts>),
    /// The block opener reached EOF without its symmetric closer; the
    /// reader refuses with a typed error spanning to EOF.
    Unterminated,
}

/// Byte offsets of a complete raw block's parts, relative to the
/// token's start (the `#`). Recorded by the lexer's single body scan
/// so the reader decodes the node without re-deriving any boundary
/// and without materializing the lexeme's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBlockParts {
    /// The lexeme's byte length, from the `#` to the closing `#`.
    pub len: u32,
    /// Offset of the tag start (3 for `#!<tag...>`).
    pub tag_start: u32,
    /// Offset just past the tag (excluding optional `:delim`).
    pub tag_end: u32,
    /// Inner span of the parameter header `( … )` — the offsets of the
    /// first byte after `(` and of `)` itself; `None` without a header.
    pub params: Option<(u32, u32)>,
    /// Body byte range: after the opening `<` run, before the closer's
    /// last k carets.
    pub body: (u32, u32),
}

/// A token produced by the tokenizer, carrying its byte offset in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// The token's text. A raw foreign/DSL block carries none: its
    /// parts are located by [`RawBlockParts`] and read from the source
    /// directly, so a large body is never copied twice.
    pub text: String,
    pub start: BytePos,
    pub raw_block: RawBlock,
}

impl Token {
    pub fn new(text: String, start: BytePos) -> Self {
        Token {
            text,
            start,
            raw_block: RawBlock::No,
        }
    }

    /// Byte offset of the first byte after this token.
    pub fn end(&self) -> BytePos {
        let raw_len = match &self.raw_block {
            RawBlock::Body(parts) => parts.len as usize,
            _ => 0,
        };
        BytePos(self.start.0 + self.text.len() + raw_len)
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
                // ADR-001: line 1 col 1 `#!/...` (or `#! ` / `#!\t`) is a
                // Unix shebang comment, disjoint from `#!<tag>` and
                // `#!<tag>"..."`.
                if pos == 0
                    && input.starts_with("#!")
                    && matches!(
                        input.as_bytes().get(2),
                        Some(b'/') | Some(b' ') | Some(b'\t')
                    )
                {
                    while let Some(&(_, ch)) = chars.peek() {
                        chars.next();
                        if ch == '\n' {
                            break;
                        }
                    }
                    continue;
                }
                chars.next(); // consume the '#'
                // ADR-006: a `#!<tag[:delim] (params)?>...<!tag[:delim]>#`
                // raw foreign/DSL block claims `#` first; when the probe
                // declines, `#!<tag>"..."` and ordinary dispatch rules stay
                // in charge.
                match scan_raw_block(input, pos) {
                    Some(RawScan::Block { end, parts }) => {
                        while chars.peek().is_some_and(|&(p, _)| p < end) {
                            chars.next();
                        }
                        tokens.push(Token {
                            // The raw lexeme's text is never built: the
                            // scan located every part, and the reader
                            // reads them straight from the source.
                            text: String::new(),
                            start,
                            raw_block: RawBlock::Body(Box::new(parts)),
                        });
                    }
                    Some(RawScan::Unterminated) => {
                        while chars.next().is_some() {}
                        tokens.push(Token {
                            text: "#<".to_string(),
                            start,
                            raw_block: RawBlock::Unterminated,
                        });
                    }
                    None => {
                        // ADR-087 D6: a quoted foreign module
                        // specifier (`#js"…"`, `#py"…"`, `#c"…"`) is
                        // one opaque lexeme claimed before the
                        // ordinary dispatch split; an unterminated
                        // name still claims the rest so the reader
                        // refuses with the typed string error.
                        if let Some(end) = match scan_foreign_module(input, pos) {
                            Some(ForeignModuleScan::Complete { end }) => Some(end),
                            Some(ForeignModuleScan::Unterminated { end }) => Some(end),
                            None => None,
                        } {
                            while chars.peek().is_some_and(|&(p, _)| p < end) {
                                chars.next();
                            }
                            tokens.push(Token::new(input[start.0..end].to_string(), start));
                        } else {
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
                                            if c.is_whitespace()
                                                || "()[]{}'\",".contains(c)
                                                || c == ';'
                                            {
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
                                        } else if c == '#'
                                            && chars.peek().map(|&(_, n)| n) == Some('|')
                                        {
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
                                        if c.is_whitespace() || "()[]{}'\",".contains(c) || c == ';'
                                        {
                                            break;
                                        }
                                        atom.push(chars.next().unwrap().1);
                                    }
                                    tokens.push(Token::new(atom, start));
                                }
                            }
                        }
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
/// What [`scan_raw_block`] decided at a `#`.
pub(crate) enum RawScan {
    /// A complete block: the byte offset just past its closing `#`,
    /// plus the part offsets located during the same scan.
    Block { end: usize, parts: RawBlockParts },
    /// The opener ran to EOF without its closer; the lexer consumes
    /// the rest and the reader refuses with a typed error.
    Unterminated,
}

/// The raw foreign/DSL block lexeme that starts at the `#` at byte
/// `hash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawLexeme {
    /// A complete block: the byte length of the whole lexeme, from the
    /// `#` to the closing `#`.
    Complete(usize),
    /// The opener ran to EOF without its closer.
    Unterminated,
}

/// ADR-090: the raw foreign/DSL block lexeme at the `#` at byte
/// `hash`, or `None` when that `#` does not start a block. The scan is
/// the reader's own probe, so every consumer of the raw syntax — the
/// reader, the formatter — agrees on where a block ends.
pub fn raw_lexeme(input: &str, hash: usize) -> Option<RawLexeme> {
    match scan_raw_block(input, hash)? {
        RawScan::Block { end, .. } => Some(RawLexeme::Complete(end - hash)),
        RawScan::Unterminated => Some(RawLexeme::Unterminated),
    }
}

/// ADR-087 D6: what [`scan_foreign_module`] decided at a `#`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignModuleScan {
    /// A complete specifier: the byte offset just past the closing
    /// quote of the name.
    Complete { end: usize },
    /// The name's opening quote never closed; the lexer consumes the
    /// rest and the reader refuses with the ordinary string error.
    Unterminated { end: usize },
}

/// ADR-006/ADR-020: probe a quoted foreign module specifier at the `#`
/// at byte `hash`, or `None` when that `#` does not start one. Shape:
/// `#!<tag>"<name>"` with any valid tag `[A-Za-z][A-Za-z0-9_-]*` (no
/// hardcoded ecosystem whitelist in the reader) and an ordinary
/// escape-aware string literal. The scan is one shared pass: the reader
/// and the formatter agree on where the lexeme ends.
pub fn scan_foreign_module(input: &str, hash: usize) -> Option<ForeignModuleScan> {
    let bytes = input.as_bytes();
    if bytes.get(hash) != Some(&b'#') || bytes.get(hash + 1) != Some(&b'!') {
        return None;
    }
    let mut i = hash + 2;
    if !bytes.get(i).is_some_and(|b: &u8| b.is_ascii_alphabetic()) {
        return None;
    }
    i += 1;
    while matches!(
        bytes.get(i),
        Some(b) if b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_'
    ) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'"' => return Some(ForeignModuleScan::Complete { end: j + 1 }),
            _ => j += 1,
        }
    }
    Some(ForeignModuleScan::Unterminated { end: bytes.len() })
}
/// ADR-006: probe a raw foreign/DSL block at the `#` at byte `hash`.
/// Shape: `#!<tag[:delim] (params)?>...<!tag[:delim]>#`.
/// - `tag`: `[A-Za-z][A-Za-z0-9_-]*`
/// - optional `:delim`: `[A-Za-z0-9_-]+` (pure lexical delimiter suffix)
/// - optional `(params)`: plain atoms, no nesting, preceded by optional whitespace
/// - opener closes with `>`, body ends at the FIRST matching `<!tag[:delim]>#`.
fn scan_raw_block(input: &str, hash: usize) -> Option<RawScan> {
    let bytes = input.as_bytes();
    if bytes.get(hash) != Some(&b'#')
        || bytes.get(hash + 1) != Some(&b'!')
        || bytes.get(hash + 2) != Some(&b'<')
    {
        return None;
    }
    let tag_start = hash + 3;
    let mut i = tag_start;
    // tag: `[A-Za-z][A-Za-z0-9_-]*`
    if !bytes.get(i).is_some_and(|b: &u8| b.is_ascii_alphabetic()) {
        return None;
    }
    i += 1;
    while matches!(
        bytes.get(i),
        Some(b) if b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_'
    ) {
        i += 1;
    }
    let tag_end = i;
    // Optional `:delim` lexical suffix: `[A-Za-z0-9_-]+`
    let mut closer_suffix_end = tag_end;
    if bytes.get(i) == Some(&b':') {
        let delim_start = i + 1;
        let mut d = delim_start;
        while matches!(
            bytes.get(d),
            Some(b) if b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_'
        ) {
            d += 1;
        }
        if d == delim_start {
            return None;
        }
        closer_suffix_end = d;
        i = d;
    }
    let closer = format!("<!{}>#", &input[tag_start..closer_suffix_end]);
    let closer_bytes = closer.as_bytes();

    // Optional whitespace + `(params)` header before `>`
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        i += 1;
    }
    let mut params_inner: Option<(usize, usize)> = None;
    if bytes.get(i) == Some(&b'(') {
        let open = i;
        i += 1;
        loop {
            match bytes.get(i)? {
                b')' => {
                    params_inner = Some((open + 1, i));
                    i += 1;
                    break;
                }
                b'(' | b'[' | b']' | b'{' | b'}' | b'\'' | b'`' | b'"' | b'<' | b'>' | b','
                | b';' | b'#' => return None,
                _ => i += 1,
            }
        }
        while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            i += 1;
        }
    }
    if bytes.get(i) != Some(&b'>') {
        return None;
    }
    let body_start = i + 1;
    if let Some(rel_close) = input[body_start..].find(&closer) {
        let body_end = body_start + rel_close;
        let end = body_end + closer_bytes.len();
        let rel = |n: usize| (n - hash) as u32;
        return Some(RawScan::Block {
            end,
            parts: RawBlockParts {
                tag_start: rel(tag_start),
                tag_end: rel(tag_end),
                len: rel(end),
                params: params_inner.map(|(s, e)| (rel(s), rel(e))),
                body: (rel(body_start), rel(body_end)),
            },
        });
    }
    Some(RawScan::Unterminated)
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
