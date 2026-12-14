use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use zio_core::reader::lexer::{Token, tokenize};
use zio_core::span::SourceMap;

pub const MAX_SOURCE: usize = 1024 * 1024;
const MAX_TOKENS: usize = 100_000;
const MAX_DEPTH: usize = 128;
#[derive(Clone, Debug)]
pub struct Node {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub children: Vec<Node>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub uri: String,
    pub start: usize,
    pub end: usize,
}
#[derive(Clone)]
pub struct Binding {
    pub name: String,
    pub target: Target,
    pub scope: usize,
    pub visible: usize,
    pub kind: u32,
    pub detail: String,
}
#[derive(Clone)]
pub struct Reference {
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub scope: usize,
    pub target: Option<Target>,
}
#[derive(Clone)]
pub struct Scope {
    pub parent: Option<usize>,
    pub start: usize,
    pub end: usize,
}
#[derive(Clone)]
pub struct Import {
    pub module: String,
    pub alias: Option<String>,
    /// The `:refer` selection. `None` lands no bare name — only the
    /// qualified prefixes resolve; `Some` lands the named selection.
    pub names: Option<Vec<String>>,
    /// `:refer :all` — every export lands as a bare name.
    pub refer_all: bool,
    pub exclude: Vec<String>,
    pub rename: Vec<(String, String)>,
    pub scope: usize,
    pub start: usize,
}
pub struct Analysis {
    pub bindings: Vec<Binding>,
    pub references: Vec<Reference>,
    pub scopes: Vec<Scope>,
    pub modules: BTreeMap<String, BTreeMap<String, Target>>,
    pub imports: Vec<Import>,
    pub diagnostics: Vec<Value>,
    pub tokens: Vec<Token>,
}
pub fn position(source: &str, offset: usize) -> Value {
    let offset = offset.min(source.len());
    let mut end = offset;
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &source[..end];
    let line = prefix.bytes().filter(|b| *b == b'\n').count();
    let start = prefix.rfind('\n').map_or(0, |n| n + 1);
    json!({"line":line,"character":source[start..end].encode_utf16().count()})
}
pub fn offset(source: &str, pos: &Value) -> Option<usize> {
    let line = pos["line"].as_u64()? as usize;
    let character = pos["character"].as_u64()? as usize;
    let start = if line == 0 {
        0
    } else {
        source.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let mut units = 0;
    for (index, c) in source[start..].char_indices() {
        if units == character {
            return Some(start + index);
        }
        if c == '\n' || c == '\r' {
            return None;
        }
        units += c.len_utf16();
        if units > character {
            return None;
        }
    }
    (units == character).then_some(source.len())
}
pub fn range(source: &str, start: usize, end: usize) -> Value {
    json!({"start":position(source,start),"end":position(source,end)})
}
fn diagnostic(source: &str, start: usize, end: usize, message: String) -> Value {
    json!({"range":range(source,start,end),"severity":1,"source":"zio","message":message})
}
fn tree(tokens: &[Token], index: &mut usize, depth: usize) -> Option<Node> {
    if depth > MAX_DEPTH {
        return None;
    }
    let token = tokens.get(*index)?;
    *index += 1;
    let mut node = Node {
        text: token.text.clone(),
        start: token.start.0,
        end: token.end().0,
        children: Vec::new(),
    };
    if node.text == "'" || node.text == "#" {
        if let Some(child) = tree(tokens, index, depth + 1) {
            node.end = child.end;
            node.children.push(child);
        }
    } else if matches!(node.text.as_str(), "(" | "[" | "{") {
        let close = match node.text.as_str() {
            "(" => ")",
            "[" => "]",
            _ => "}",
        };
        while let Some(next) = tokens.get(*index) {
            if next.text == close {
                node.end = next.end().0;
                *index += 1;
                break;
            }
            if matches!(next.text.as_str(), ")" | "]" | "}") {
                break;
            }
            let before = *index;
            if let Some(child) = tree(tokens, index, depth + 1) {
                node.end = child.end;
                node.children.push(child);
            }
            if *index == before {
                break;
            }
        }
    }
    Some(node)
}
fn symbol(n: &Node) -> bool {
    n.children.is_empty()
        && !n.text.is_empty()
        && !matches!(
            n.text.as_str(),
            "nil" | "true" | "false" | "&" | "." | "(" | ")" | "[" | "]" | "{" | "}" | "'" | "#"
        )
        && !n.text.starts_with([':', '"', '\\'])
        && n.text.parse::<f64>().is_err()
}
fn name(n: &Node) -> String {
    n.text.trim_start_matches(':').to_string()
}
impl Analysis {
    pub fn new(uri: &str, source: &str) -> Self {
        let mut a = Self {
            bindings: Vec::new(),
            references: Vec::new(),
            scopes: vec![Scope {
                parent: None,
                start: 0,
                end: source.len(),
            }],

            modules: BTreeMap::new(),
            imports: Vec::new(),
            diagnostics: Vec::new(),
            tokens: Vec::new(),
        };
        if source.len() > MAX_SOURCE {
            a.diagnostics.push(diagnostic(
                source,
                0,
                0,
                "Document exceeds 1 MiB analysis limit".into(),
            ));
            return a;
        }
        a.tokens = tokenize(source);
        let mut nesting = 0usize;
        let mut too_deep = false;
        let mut quotes = 0usize;
        for token in &a.tokens {
            if matches!(token.text.as_str(), "(" | "[" | "{") {
                nesting += 1;
            } else if matches!(token.text.as_str(), ")" | "]" | "}") {
                nesting = nesting.saturating_sub(1);
            }
            if token.text == "'" {
                quotes += 1;
            } else {
                quotes = 0;
            }
            if nesting + quotes > MAX_DEPTH {
                too_deep = true;
                break;
            }
        }
        if a.tokens.len() > MAX_TOKENS || too_deep {
            a.diagnostics.push(diagnostic(
                source,
                0,
                0,
                "Source exceeds token or nesting analysis limit".into(),
            ));
            return a;
        }
        // A fresh map per revision: no append-only source registry or evaluator exists in this service.
        if let Err(error) = zio_core::syntax::inspect_source(&SourceMap::new(), uri, source) {
            let (start, end) = error
                .span()
                .map_or((source.len(), source.len()), |s| (s.start.0, s.end.0));
            a.diagnostics
                .push(diagnostic(source, start, end, error.to_string()));
        }
        let mut index = 0;
        let mut nodes = Vec::new();
        while index < a.tokens.len() {
            let before = index;
            if let Some(n) = tree(&a.tokens, &mut index, 0) {
                nodes.push(n);
            }
            if index == before {
                break;
            }
        }
        // ADR-098: the first literal form of an importable file is the module
        // header — `(module M (require [path :as a :refer [x]]) (export [...]))`.
        // Its clauses declare imports and the export surface; the body is the
        // sibling top-level forms that follow it. A headerless file is a
        // script: it declares no module and exports nothing.
        let mut module_scope = 0;
        let mut body: &[Node] = &nodes;
        let mut header_exports = BTreeSet::new();
        let mut module_name = None;
        if let Some(header) = nodes
            .first()
            .filter(|n| n.text == "(" && n.children.first().is_some_and(|h| h.text == "module"))
        {
            let c = &header.children;
            // The raw spelling, not the keyword-stripped one: the `:name`
            // spelling is retired and must not register a module.
            module_name = c.get(1).map(|n| n.text.clone());
            module_scope = a.scope(0, header);
            body = &nodes[1..];
            for clause in c.iter().skip(2) {
                if clause.text != "(" {
                    continue;
                }
                let head = clause
                    .children
                    .first()
                    .map(|n| n.text.as_str())
                    .unwrap_or("");
                match head {
                    "export" => {
                        if let Some(payload) = clause.children.get(1) {
                            for x in &payload.children {
                                header_exports.insert(name(x));
                            }
                        }
                    }
                    "require" => {
                        for spec in clause.children.iter().skip(1) {
                            if spec.text == "[" || spec.text == "(" {
                                a.import_spec(spec, module_scope, header.start);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        a.predeclare(uri, body, module_scope);
        for n in body {
            a.walk(uri, n, module_scope);
        }
        // Only a legal ADR-098 `/`-path registers a module: a dotted or
        // otherwise malformed name is refused by the runtime, so it must
        // not answer another file's import either.
        if let Some(module) = module_name.filter(|m| is_module_path(m)) {
            let exports = a.exported(module_scope, &header_exports);
            a.modules.insert(module, exports);
        }
        a.resolve();
        a
    }
    fn scope(&mut self, parent: usize, n: &Node) -> usize {
        let id = self.scopes.len();
        self.scopes.push(Scope {
            parent: Some(parent),
            start: n.start,
            end: n.end,
        });
        id
    }
    fn bind(
        &mut self,
        uri: &str,
        n: &Node,
        scope: usize,
        visible: usize,
        kind: u32,
        detail: String,
    ) {
        if !symbol(n) {
            return;
        }
        if self
            .bindings
            .iter()
            .any(|b| b.target.start == n.start && b.target.uri == uri)
        {
            return;
        }
        self.bindings.push(Binding {
            name: n.text.clone(),
            target: Target {
                uri: uri.into(),
                start: n.start,
                end: n.end,
            },
            scope,
            visible,
            kind,
            detail,
        });
    }
    fn predeclare(&mut self, uri: &str, nodes: &[Node], scope: usize) {
        for n in nodes {
            if n.text != "(" {
                continue;
            }
            let c = &n.children;
            let head = c.first().map(|n| n.text.as_str()).unwrap_or("");
            if matches!(
                head,
                "def" | "defun" | "defmacro" | "defclass" | "defgeneric"
            ) {
                if let Some(name) = c.get(1) {
                    let kind = if matches!(head, "defun" | "defmacro" | "defgeneric") {
                        12
                    } else if head == "defclass" {
                        5
                    } else {
                        13
                    };
                    self.bind(
                        uri,
                        name,
                        scope,
                        0,
                        kind,
                        format!(
                            "({} {})",
                            head,
                            c.iter()
                                .skip(1)
                                .take(2)
                                .map(display)
                                .collect::<Vec<_>>()
                                .join(" ")
                        ),
                    );
                }
            }
            if head == "do" {
                self.predeclare(uri, &c[1..], scope);
            }
        }
    }
    /// Record one `[path :as a :refer [x]]` require spec (ADR-098 header
    /// clause or a script's top-level require) as an import for resolution.
    /// A path that is not a legal ADR-098 `/`-path is refused by the
    /// runtime, so it resolves to nothing here either.
    fn import_spec(&mut self, spec: &Node, scope: usize, start: usize) {
        let c = &spec.children;
        let Some(path) = c.first() else {
            return;
        };
        // The raw spelling: the `:name` and dotted forms are retired and
        // resolve to nothing.
        let module = path.text.clone();
        if !is_module_path(&module) {
            return;
        }
        let mut import = Import {
            module,
            alias: None,
            names: None,
            refer_all: false,
            exclude: Vec::new(),
            rename: Vec::new(),
            scope,
            start,
        };
        let mut i = 1;
        while i + 1 < c.len() {
            match c[i].text.as_str() {
                ":as" => import.alias = Some(c[i + 1].text.clone()),
                ":refer" => {
                    if c[i + 1].text == ":all" {
                        import.refer_all = true;
                    } else {
                        import.names = Some(c[i + 1].children.iter().map(name).collect());
                    }
                }
                ":exclude" => {
                    import.exclude = c[i + 1].children.iter().map(name).collect();
                }
                ":rename" => {
                    for pair in &c[i + 1].children {
                        if pair.text == "(" && pair.children.len() == 2 {
                            import
                                .rename
                                .push((name(&pair.children[0]), name(&pair.children[1])));
                        }
                    }
                }
                _ => {}
            }
            i += 2;
        }
        self.imports.push(import);
    }
    fn walk(&mut self, uri: &str, n: &Node, scope: usize) {
        if n.text == "'" {
            return;
        }
        if n.text == "#" {
            if let Some(c) = n.children.first() {
                for child in &c.children {
                    self.walk(uri, child, scope);
                }
            }
            return;
        }
        if n.text == "(" && !n.children.is_empty() {
            let c = &n.children;
            let head = c[0].text.as_str();
            match head {
                "quote" | "syntax-rules" => return,
                "module" => {
                    // ADR-098: the module header is the file's first literal
                    // form and carries no body; the body is the sibling top
                    // level forms after it. A module form reached here is not
                    // a header — the runtime rejects it; analysis ignores it.
                    return;
                }
                "require" => {
                    // Script top level: `(require [path :as a :refer [x]])`.
                    for spec in c.iter().skip(1) {
                        if spec.text == "[" || spec.text == "(" {
                            self.import_spec(spec, scope, n.start);
                        }
                    }
                    return;
                }
                "export" => return,
                "def" => {
                    if let Some(x) = c.get(2) {
                        self.walk(uri, x, scope);
                    }
                    return;
                }
                "fn" | "defun" | "defmacro" => {
                    let parameter = if head == "fn" { 1 } else { 2 };
                    let inner = self.scope(scope, n);
                    let branches = c.get(parameter).is_some_and(|p| {
                        p.text == "(" && p.children.first().is_some_and(|b| b.text == "(")
                    });
                    if branches {
                        for branch in c.iter().skip(parameter) {
                            if branch.text != "(" {
                                continue;
                            }
                            if let Some(params) = branch.children.first() {
                                for p in &params.children {
                                    self.bind(uri, p, inner, 0, 13, "parameter".into());
                                }
                            }
                            if branch.children.len() > 1 {
                                self.predeclare(uri, &branch.children[1..], inner);
                                for body in branch.children.iter().skip(1) {
                                    self.walk(uri, body, inner);
                                }
                            }
                        }
                        return;
                    }
                    if let Some(params) = c.get(parameter) {
                        for p in &params.children {
                            self.bind(uri, p, inner, 0, 13, "parameter".into());
                        }
                    }
                    if parameter + 1 < c.len() {
                        self.predeclare(uri, &c[parameter + 1..], inner);
                        for body in &c[parameter + 1..] {
                            self.walk(uri, body, inner);
                        }
                    }
                    return;
                }
                "let" | "let*" | "loop" => {
                    let inner = self.scope(scope, n);
                    if let Some(bindings) = c.get(1) {
                        let b = &bindings.children;
                        let pairs: Vec<(&Node, &Node)> = if bindings.text == "("
                            && b.iter().all(|n| n.text == "(" && n.children.len() == 2)
                        {
                            b.iter().map(|p| (&p.children[0], &p.children[1])).collect()
                        } else {
                            b.as_chunks::<2>()
                                .0
                                .iter()
                                .map(|p| (&p[0], &p[1]))
                                .collect()
                        };
                        for (binding, init) in pairs {
                            self.walk(uri, init, if head == "let*" { inner } else { scope });
                            self.bind(
                                uri,
                                binding,
                                inner,
                                if head == "let*" {
                                    init.end
                                } else {
                                    bindings.end
                                },
                                13,
                                "lexical binding".into(),
                            );
                        }
                    }
                    for body in c.iter().skip(2) {
                        self.walk(uri, body, inner);
                    }
                    return;
                }
                "catch" => {
                    let inner = self.scope(scope, n);
                    if let Some(binding) = c.get(2) {
                        self.bind(uri, binding, inner, 0, 13, "condition".into());
                    }
                    for body in c.iter().skip(3) {
                        self.walk(uri, body, inner);
                    }
                    return;
                }
                _ => {}
            }
        }
        if symbol(n) {
            self.references.push(Reference {
                name: n.text.clone(),
                start: n.start,
                end: n.end,
                scope,
                target: None,
            });
        }
        for c in &n.children {
            self.walk(uri, c, scope);
        }
    }
    fn exported(&self, scope: usize, names: &BTreeSet<String>) -> BTreeMap<String, Target> {
        self.bindings
            .iter()
            .filter(|b| b.scope == scope && names.contains(&b.name))
            .map(|b| (b.name.clone(), b.target.clone()))
            .collect()
    }
    pub fn resolve(&mut self) {
        for r in &mut self.references {
            r.target = None;
            let mut scope = Some(r.scope);
            while let Some(s) = scope {
                if let Some(b) = self
                    .bindings
                    .iter()
                    .rev()
                    .find(|b| b.scope == s && b.name == r.name && b.visible <= r.start)
                {
                    r.target = Some(b.target.clone());
                    break;
                }
                scope = self.scopes[s].parent;
            }
        }
    }

    /// Install one require spec's bindings (R-MOD-13): the `:refer`
    /// selection (names, or `:refer :all`) minus `:exclude`, each mapped
    /// through `:rename`, lands as a bare name; the module's own path and
    /// the `:as` alias register qualified prefixes for EVERY export, so
    /// `app/util/helper` resolves whether or not `:refer` named it.
    pub fn import(&mut self, import: &Import, exports: &BTreeMap<String, Target>) {
        let selected: Vec<String> = if import.refer_all {
            exports
                .keys()
                .filter(|name| !import.exclude.contains(name))
                .cloned()
                .collect()
        } else {
            match &import.names {
                Some(names) => names
                    .iter()
                    .filter(|name| !import.exclude.contains(name))
                    .cloned()
                    .collect(),
                None => Vec::new(),
            }
        };
        for source in selected {
            let Some(target) = exports.get(&source) else {
                continue;
            };
            let landing = import
                .rename
                .iter()
                .find(|(from, _)| from == &source)
                .map(|(_, to)| to.clone())
                .unwrap_or_else(|| source.clone());
            self.bindings.push(Binding {
                name: landing,
                target: target.clone(),
                scope: import.scope,
                visible: import.start,
                kind: 12,
                detail: format!("export from {}", import.module),
            });
        }
        for (name, target) in exports {
            for prefix in [Some(&import.module), import.alias.as_ref()] {
                let Some(prefix) = prefix else { continue };
                self.bindings.push(Binding {
                    name: format!("{}/{}", prefix, name),
                    target: target.clone(),
                    scope: import.scope,
                    visible: import.start,
                    kind: 12,
                    detail: format!("export from {}", import.module),
                });
            }
        }
    }
}
fn display(n: &Node) -> String {
    if n.children.is_empty() {
        n.text.clone()
    } else {
        format!(
            "{}{}{}",
            n.text,
            n.children.iter().map(display).collect::<Vec<_>>().join(" "),
            match n.text.as_str() {
                "(" => ")",
                "[" => "]",
                "{" => "}",
                _ => "",
            }
        )
    }
}
/// Whether `name` is a legal ADR-098 module path: a `/`-separated path
/// whose segments are plain names. The dotted spelling, the keyword
/// spelling, an empty segment and any other retired shape are refused,
/// so a malformed or retired name never reaches another file.
pub fn is_module_path(name: &str) -> bool {
    !name.is_empty()
        && name.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        })
}
