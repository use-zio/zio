//! Deployment bindings (ADR-046 决定 4): the image-out mapping from
//! external-contract ids to providers. The file is restricted Zio data
//! with the same strictness as `zio.pkg` / the zioge manifest — strings,
//! integers, booleans, vectors, keyword-keyed maps only, parsed without
//! evaluation. Sensitive values never live here: a binding names *where*
//! a resource comes from (an environment variable, a local file, a
//! connection target), never the resource's secret content itself.
//!
//! Shape (schema 1):
//!
//! ```text
//! (:schema 1
//!  :bindings {"db-main" {:provider "env" :ref "DB_URL"}
//!             "api-key"  {:provider "file" :ref "/run/secrets/key" :secret true}})
//! ```
//!
//! The provider enum is frozen; per-kind compatibility (an `env` contract
//! entry bound through the archive provider, say) is checked by
//! [`validate_bindings`] against the parsed contract entries, as is the
//! rule that every binding id corresponds to a declared contract entry.
//! Resolution API consumers (P4 CLI) parse this file and hand bindings to
//! the host provider layer; nothing here reads the environment or the
//! filesystem.

use std::collections::BTreeMap;

use crate::error::EvalError;
use crate::image::zioge::{ExternalEntry, ExternalKind, ZData, parse_zdata};

pub const BINDINGS_SCHEMA: i64 = 1;

/// The frozen provider enum. `env` names an environment variable, `file`
/// a local (protected) file, `public-key` a PEM/DER public-key or
/// certificate material file, `sqlite`/`postgres` a database connection
/// target, `embedded` a value carried inside the image itself (public
/// material only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Env,
    File,
    Embedded,
    Sqlite,
    Postgres,
    PublicKey,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Env => "env",
            Provider::File => "file",
            Provider::Embedded => "embedded",
            Provider::Sqlite => "sqlite",
            Provider::Postgres => "postgres",
            Provider::PublicKey => "public-key",
        }
    }

    fn parse(text: &str) -> Result<Self, EvalError> {
        match text {
            "env" => Ok(Provider::Env),
            "file" => Ok(Provider::File),
            "embedded" => Ok(Provider::Embedded),
            "sqlite" => Ok(Provider::Sqlite),
            "postgres" => Ok(Provider::Postgres),
            "public-key" => Ok(Provider::PublicKey),
            other => Err(EvalError::invalid_form(format!(
                "unknown provider {other:?} (allowed: env, file, embedded, sqlite, postgres, public-key)"
            ))),
        }
    }
}

/// One binding: which provider instance satisfies a contract entry, and
/// the provider-specific reference (variable name, path, connection
/// target). `secret` marks the referenced content as sensitive: providers
/// must keep it out of logs, errors and readiness records.
#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    pub provider: Provider,
    /// The provider's reference. Names a source; carries no secret value.
    pub reference: String,
    pub secret: bool,
}

/// A parsed bindings document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bindings {
    pub bindings: BTreeMap<String, Binding>,
}

impl Bindings {
    pub fn get(&self, id: &str) -> Option<&Binding> {
        self.bindings.get(id)
    }
}

const BINDING_KEYS: &[&str] = &["provider", "ref", "secret"];

/// Parse a bindings document: exactly one restricted-data literal, the
/// frozen shape, no evaluation. Unknown keys, unknown providers and shape
/// errors are named rejections carrying the binding id.
pub fn parse_bindings(text: &str, what: &str) -> Result<Bindings, EvalError> {
    let data = parse_zdata(text, what)?;
    let map = data.as_map().ok_or_else(|| {
        EvalError::invalid_form(format!("{what}: bindings must be a keyword map"))
    })?;
    for key in map.keys() {
        if key != "schema" && key != "bindings" {
            return Err(EvalError::invalid_form(format!(
                "{what}: unknown bindings key {key:?}"
            )));
        }
    }
    let schema = map
        .get("schema")
        .and_then(ZData::as_int)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :schema must be an integer")))?;
    if schema != BINDINGS_SCHEMA {
        return Err(EvalError::invalid_form(format!(
            "{what}: unsupported bindings schema {schema}; expected {BINDINGS_SCHEMA}"
        )));
    }
    let table = map.get("bindings").and_then(ZData::as_map).ok_or_else(|| {
        EvalError::invalid_form(format!("{what}: :bindings must be a keyword map"))
    })?;
    let mut bindings = BTreeMap::new();
    for (id, entry) in table {
        if id.is_empty() {
            return Err(EvalError::invalid_form(format!(
                "{what}: binding ids must be non-empty"
            )));
        }
        let path = format!("{what}: binding {id:?}");
        let entry_map = entry
            .as_map()
            .ok_or_else(|| EvalError::invalid_form(format!("{path} must be a keyword map")))?;
        for key in entry_map.keys() {
            if !BINDING_KEYS.contains(&key.as_str()) {
                return Err(EvalError::invalid_form(format!(
                    "{path}: unknown field :{key} (allowed: provider, ref, secret)"
                )));
            }
        }
        let provider_text = entry_map
            .get("provider")
            .and_then(ZData::as_str)
            .ok_or_else(|| EvalError::invalid_form(format!("{path}: :provider must be a string")))?
            .to_string();
        let provider = Provider::parse(&provider_text)
            .map_err(|error| EvalError::invalid_form(format!("{path}: {error}")))?;
        let reference = entry_map
            .get("ref")
            .and_then(ZData::as_str)
            .filter(|reference| !reference.is_empty())
            .ok_or_else(|| {
                EvalError::invalid_form(format!("{path}: :ref must be a non-empty string"))
            })?
            .to_string();
        let secret = match entry_map.get("secret") {
            Some(value) => value.as_bool().ok_or_else(|| {
                EvalError::invalid_form(format!("{path}: :secret must be a boolean"))
            })?,
            None => false,
        };
        bindings.insert(
            id.clone(),
            Binding {
                provider,
                reference,
                secret,
            },
        );
    }
    Ok(Bindings { bindings })
}

/// Check a bindings document against parsed contract entries: every
/// binding id must correspond to a declared contract entry, and the
/// provider must be one the entry kind accepts. Required entries without
/// bindings are *not* an error here — a bindings file may bind a subset
/// (an optional entry legitimately has no binding); the resolver reports
/// the missing required resource at bind time.
pub fn validate_bindings(
    bindings: &Bindings,
    entries: &[ExternalEntry],
    what: &str,
) -> Result<(), EvalError> {
    for (id, binding) in &bindings.bindings {
        let entry = entries
            .iter()
            .find(|entry| &entry.id == id)
            .ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "{what}: binding {id:?} has no contract entry (declared: {})",
                    if entries.is_empty() {
                        "none".to_string()
                    } else {
                        entries
                            .iter()
                            .map(|entry| format!("{:?}", entry.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ))
            })?;
        let allowed: &[Provider] = match entry.kind {
            ExternalKind::Env => &[Provider::Env],
            ExternalKind::Archive => &[Provider::File],
            ExternalKind::Secret => &[Provider::Env, Provider::File],
            // 公钥/证书材料：专用 public-key provider（ref 指向 PEM/DER
            // 材料文件）。embedded（镜像内置公共内容）是 zioge.org 的
            // 方向，但装配面未交付前不冒称可用。
            ExternalKind::PublicKey => &[Provider::PublicKey],
            ExternalKind::Database => &[Provider::Sqlite, Provider::Postgres],
        };
        if !allowed.contains(&binding.provider) {
            return Err(EvalError::invalid_form(format!(
                "{what}: binding {id:?}: provider {:?} does not fit kind {:?} (allowed: {})",
                binding.provider.as_str(),
                entry.kind.as_str(),
                allowed
                    .iter()
                    .map(|provider| format!("{:?}", provider.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    Ok(())
}

/// Emit a bindings document, deterministic and reader-parseable. Keys are
/// sorted; the secret flag is only written when true.
pub fn emit_bindings(bindings: &Bindings) -> String {
    use crate::image::zioge::emit_zdata;
    let mut table = BTreeMap::new();
    for (id, binding) in &bindings.bindings {
        let mut entry = BTreeMap::new();
        entry.insert(
            "provider".to_string(),
            ZData::Str(binding.provider.as_str().to_string()),
        );
        entry.insert("ref".to_string(), ZData::Str(binding.reference.clone()));
        if binding.secret {
            entry.insert("secret".to_string(), ZData::Bool(true));
        }
        table.insert(id.clone(), ZData::Map(entry));
    }
    let mut document = BTreeMap::new();
    document.insert("schema".to_string(), ZData::Int(BINDINGS_SCHEMA));
    document.insert("bindings".to_string(), ZData::Map(table));
    format!(
        ";; Deployment bindings — restricted zio data; no secret values here.\n{}\n",
        emit_zdata(&ZData::Map(document), 0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_top_level_keys_are_rejected() {
        let error = parse_bindings("{:schema 1 :bindings {} :extra 1}", "b").unwrap_err();
        assert!(
            format!("{error}").contains("unknown bindings key"),
            "{error}"
        );
    }

    #[test]
    fn empty_ids_and_refs_are_rejected() {
        let error = parse_bindings(
            r#"{:schema 1 :bindings {"" {:provider "env" :ref "X"}}}"#,
            "b",
        )
        .unwrap_err();
        assert!(format!("{error}").contains("non-empty"), "{error}");
        let error = parse_bindings(
            r#"{:schema 1 :bindings {"db" {:provider "env" :ref ""}}}"#,
            "b",
        )
        .unwrap_err();
        assert!(
            format!("{error}").contains(":ref must be a non-empty string"),
            "{error}"
        );
    }
}
