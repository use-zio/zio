//! ADR-098 source-unit reading for the CLI: the bundle dependency scan
//! and the REPL's module gate.
//!
//! The forms are read once and classified by the core source-unit rule
//! (`module::scan_source_unit`), so the CLI keeps no second grammar: a
//! module's dependency edges are its header `require` clause, a
//! script's are its top-level `require` forms.

use std::collections::BTreeSet;

use zio_core::error::EvalError;
use zio_core::module::{ModuleDeclaration, SourceUnit, scan_source_unit};
use zio_core::sexp::Sexp;

pub use zio_core::module::is_module_header_form as is_module_form;

/// One source file, read once and classified.
pub struct SourceFile {
    pub forms: Vec<Sexp>,
    pub unit: SourceUnit,
}

/// Read a source file and classify it through the core source-unit rule.
pub fn read(source: &str, label: &str) -> Result<SourceFile, EvalError> {
    let forms = zio_core::reader::reader::read_program(source)
        .map_err(|error| EvalError::custom(format!("cannot read {label}: {error}")))?;
    let unit = scan_source_unit(&forms)
        .map_err(|error| EvalError::invalid_form(format!("{label}: {error}")))?;
    Ok(SourceFile { forms, unit })
}

impl SourceFile {
    /// The declared module header, when the file opens with one.
    pub fn module(&self) -> Option<&ModuleDeclaration> {
        self.unit.module.as_ref()
    }

    /// The module paths this file declares as dependency edges: the
    /// header `require` and `reexport` clauses for a module, the top-level `require`
    /// forms for a script. A foreign dependency is pinned by the lock
    /// file, not by the bundle's module set, so it is not an edge.
    pub fn dependencies(&self, label: &str) -> Result<BTreeSet<String>, EvalError> {
        let mut paths = BTreeSet::new();
        if let Some(decl) = self.module() {
            for spec in &decl.header.requires {
                if spec.foreign.is_none() {
                    paths.insert(spec.path.clone());
                }
            }
            paths.extend(decl.header.reexports.iter().map(|spec| spec.path.clone()));
            return Ok(paths);
        }
        for form in &self.forms {
            collect_script_require(form, label, &mut paths)?;
        }
        Ok(paths)
    }
}

/// Collect the module path a top-level script `(require …)` form names,
/// through the language's own spec parser.
///
/// ADR-098 决定 2: a script's top-level require carries ONE
/// `[path :as alias :refer [names]]` spec — the shape the module header
/// uses. The retired flat spelling (`(require app/util :as u)`) and a
/// require with extra arguments are refused here exactly as the
/// runtime's `do_require` refuses them: the build never accepts a
/// dependency edge the runtime would refuse to install.
fn collect_script_require(
    form: &Sexp,
    label: &str,
    paths: &mut BTreeSet<String>,
) -> Result<(), EvalError> {
    let Sexp::List(items, _) = form else {
        return Ok(());
    };
    if !matches!(items.front(), Some(Sexp::Symbol(head, _)) if head == "require") {
        return Ok(());
    }
    let args: Vec<Sexp> = items.iter().skip(1).cloned().collect();
    let spec = zio_core::module::parse_require_args(&args)
        .map_err(|error| EvalError::invalid_form(format!("{label}: {error}")))?;
    if spec.foreign.is_none() {
        paths.insert(spec.path);
    }
    Ok(())
}
