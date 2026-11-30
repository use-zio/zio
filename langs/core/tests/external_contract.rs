//! External-contract contracts (P3, ADR-046): the manifest's `:external`
//! entries are typed restricted data — kind enum, per-kind restricted
//! field tables, common fields, named rejections with the entry id and
//! the manifest path — and the deployment bindings file is restricted
//! Zio data whose ids must match declared contract entries.
//!
//! Declaration is not authorization: nothing here touches a provider.

use zio_core::bindings::{Binding, Bindings, Provider, parse_bindings, validate_bindings};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::image::ImageLimits;
use zio_core::image::zioge::{
    ExternalEntry, ExternalKind, SaveSpec, emit_manifest, open_zioge, parse_manifest, save_zioge,
};
use zio_core::value::Value;

fn limits() -> ImageLimits {
    ImageLimits::default()
}

fn contract_text(entries: &str) -> String {
    format!(
        "{{:schema 1 :format \"zioge\" :format-version 1 :kind \"env\" :runtime \"0.6.0\" :snapshot {{:path \"snapshot/graph.json\" :sha256 \"ab\" :nodes 0}} :contents [] :external [{entries}]}}"
    )
}

// ── Typed contract entries ───────────────────────────────────────

#[test]
fn every_kind_parses_with_its_restricted_fields() {
    let text = contract_text(
        r#"{:id "assets" :kind "archive" :required true
                      :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                      :max-bytes 1048576 :formats ["tar.gz"] :mount-point "/assets" :read-only true}
                    {:id "db-main" :kind "env" :required false :name "LOGICAL_DB" :type "string"
                      :default "localhost" :scope "run"}
                    {:id "api-key" :kind "secret" :purpose "upstream auth" :rotation "90d"}
                    {:id "signing" :kind "public-key" :purpose "release verify"
                      :identity "releases@example" :algorithm "ed25519" :rotation "1y"}
                    {:id "store" :kind "database" :driver "sqlite"
                      :permissions ["read"] :schema {:version "3"} :extensions []
                      :datasets [{:name "users" :rows 3}]}"#,
    );
    let entries = parse_external_text(&text);
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[0].kind, ExternalKind::Archive);
    assert_eq!(entries[0].id, "assets");
    assert!(entries[0].required);
    assert_eq!(entries[1].kind, ExternalKind::Env);
    assert!(!entries[1].required, ":required false survives");
    assert_eq!(entries[2].kind, ExternalKind::Secret);
    assert_eq!(entries[3].kind, ExternalKind::PublicKey);
    assert_eq!(entries[4].kind, ExternalKind::Database);
}

fn parse_external_text(manifest: &str) -> Vec<ExternalEntry> {
    let parsed = parse_manifest(manifest, "external contract").expect("manifest parses");
    parsed.external.expect(":external present")
}

#[test]
fn unknown_kind_is_a_named_rejection() {
    let text = contract_text(r#"{:id "x" :kind "filesystem" :required true}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("unknown external kind"), "{message}");
    assert!(message.contains("\"filesystem\""), "{message}");
    assert!(message.contains("m"), "{message}");
}

#[test]
fn missing_id_and_non_bool_required_are_named_rejections() {
    let text = contract_text(r#"{:kind "env" :name "X"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains("requires a non-empty string :id"),
        "{}",
        error
    );

    let text = contract_text(r#"{:id "x" :kind "env" :required "yes"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    let message = format!("{error}");
    assert!(message.contains(":required must be a boolean"), "{message}");
    assert!(message.contains("\"x\""), "{message}");
}

#[test]
fn unknown_fields_are_rejected_with_id_and_kind() {
    let text = contract_text(r#"{:id "db" :kind "env" :name "X" :host "nope"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("unknown field"), "{message}");
    assert!(message.contains(":host"), "{message}");
    assert!(message.contains("\"db\""), "{message}");
    assert!(message.contains("env"), "{message}");
}

#[test]
fn field_shape_errors_are_typed_per_kind() {
    // archive :max-bytes must be an integer.
    let text = contract_text(r#"{:id "a" :kind "archive" :max-bytes "big"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains(":max-bytes must be an integer"),
        "{}",
        error
    );

    // archive :formats must be a vector of strings.
    let text = contract_text(r#"{:id "a" :kind "archive" :formats "tar.gz"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains(":formats must be a vector of strings"),
        "{}",
        error
    );

    // database :schema must be a keyword map.
    let text = contract_text(r#"{:id "d" :kind "database" :driver "sqlite" :schema "v1"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains(":schema must be a keyword map"),
        "{}",
        error
    );

    // env :name must be a string.
    let text = contract_text(r#"{:id "e" :kind "env" :name 7}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains(":name must be a string"),
        "{}",
        error
    );

    // interface and requirements are maps when present.
    let text = contract_text(r#"{:id "e" :kind "env" :interface "jdbc"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    assert!(
        format!("{error}").contains(":interface must be a keyword map"),
        "{}",
        error
    );
}

#[test]
fn duplicate_ids_and_bad_shapes_are_named_rejections() {
    let text = contract_text(r#"{:id "x" :kind "env" :name "A"} {:id "x" :kind "env" :name "B"}"#);
    let error = zio_core::image::zioge::parse_manifest(&text, "m").unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("duplicate"), "{message}");
    assert!(message.contains("\"x\""), "{message}");

    // :external itself must be a vector.
    let text = "{:schema 1 :format \"zioge\" :format-version 1 :kind \"env\" :runtime \"0.6.0\" :snapshot {:path \"snapshot/graph.json\" :sha256 \"ab\" :nodes 0} :contents [] :external {:id \"x\"}}";
    let error = zio_core::image::zioge::parse_manifest(text, "m").unwrap_err();
    assert!(
        format!("{error}").contains(":external must be a vector"),
        "{}",
        error
    );
}

// ── Emit → parse fixed point ─────────────────────────────────────

#[test]
fn external_entries_round_trip_through_emit_and_parse() {
    let text = contract_text(
        r#"{:id "assets" :kind "archive" :sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                      :max-bytes 1024 :formats ["tar.gz"] :mount-point "/assets" :read-only true}
                    {:id "db-main" :kind "env" :required false :name "LOGICAL_DB" :type "string"}"#,
    );
    let parsed = parse_manifest(&text, "m").expect("parses");
    let entries = parsed.external.clone().expect("external");
    let emitted = emit_manifest(&parsed);
    let reparsed = parse_manifest(&emitted, "m2").expect("reparse");
    assert_eq!(reparsed, parsed, "emit→parse is a fixed point");
    assert_eq!(reparsed.external, Some(entries));
    assert_eq!(
        parse_manifest(&emit_manifest(&reparsed), "m3").unwrap(),
        reparsed
    );
}

// ── SaveSpec.external ────────────────────────────────────────────

#[test]
fn save_validates_the_external_entries_it_is_given() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1]").unwrap();

    let valid = vec![
        zio_core::image::zioge::parse_zdata(
            r#"{:id "db-main" :kind "env" :name "LOGICAL_DB" :type "string"}"#,
            "spec",
        )
        .expect("shaped entry"),
    ];
    let spec = SaveSpec {
        external: valid,
        ..SaveSpec::default()
    };
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root.clone())],
        &limits(),
        &spec,
    )
    .expect("save with external");
    let product = open_zioge(bytes, &limits(), "save").expect("open");
    let entries = product.manifest.external.expect("external survives save");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "db-main");
    assert_eq!(entries[0].kind, ExternalKind::Env);

    // A malformed entry is rejected at save time, not silently carried.
    let invalid = vec![
        zio_core::image::zioge::parse_zdata(
            r#"{:id "db-main" :kind "env" :name "X" :password "hunter2"}"#,
            "spec",
        )
        .expect("data parses"),
    ];
    let error = save_zioge(
        &ctx,
        &[("root".to_string(), Value::Nil)],
        &limits(),
        &SaveSpec {
            external: invalid,
            ..SaveSpec::default()
        },
    )
    .unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("unknown field"), "{message}");
    assert!(message.contains("zio image save"), "{message}");
}

// ── Bindings file ────────────────────────────────────────────────

fn one_env_entry() -> Vec<ExternalEntry> {
    vec![ExternalEntry {
        id: "db-main".into(),
        kind: ExternalKind::Env,
        required: true,
        interface: None,
        requirements: None,
        fields: [(
            "name".to_string(),
            zio_core::image::zioge::ZData::Str("LOGICAL_DB".into()),
        )]
        .into_iter()
        .collect(),
    }]
}

fn entries_for(entries: &[ExternalEntry]) -> Vec<ExternalEntry> {
    entries.to_vec()
}

#[test]
fn bindings_parse_their_frozen_shape() {
    let bindings = parse_bindings(
        r#"{:schema 1 :bindings {"db-main" {:provider "env" :ref "DB_URL"}}}"#,
        "b",
    )
    .expect("bindings parse");
    assert_eq!(bindings.bindings.len(), 1);
    let binding = bindings.bindings.get("db-main").expect("db-main");
    assert_eq!(binding.provider, Provider::Env);
    assert_eq!(binding.reference, "DB_URL");
    assert!(!binding.secret, "secret defaults to false");

    // secret flag, and the restricted provider enum.
    let bindings = parse_bindings(
        r#"{:schema 1 :bindings {"api-key" {:provider "file" :ref "/run/secrets/key" :secret true}}}"#,
        "b",
    )
    .expect("bindings parse");
    let binding = bindings.bindings.get("api-key").expect("api-key");
    assert_eq!(binding.provider, Provider::File);
    assert!(binding.secret);

    // Unknown binding-level fields are rejected.
    let error = parse_bindings(
        r#"{:schema 1 :bindings {"db" {:provider "env" :ref "X" :host "nope"}}}"#,
        "b",
    )
    .unwrap_err();
    assert!(format!("{error}").contains("unknown field"), "{}", error);

    // Unknown provider values are rejected with the allowed set.
    let error = parse_bindings(
        r#"{:schema 1 :bindings {"db" {:provider "magic" :ref "X"}}}"#,
        "b",
    )
    .unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("unknown provider"), "{message}");
    assert!(message.contains("\"magic\""), "{message}");

    // Shape errors: schema, bindings map, entry map, ref type.
    let error = parse_bindings("{:schema 2 :bindings {}}", "b").unwrap_err();
    assert!(
        format!("{error}").contains("unsupported bindings schema"),
        "{}",
        error
    );
    let error = parse_bindings("{:schema 1 :bindings []}", "b").unwrap_err();
    assert!(
        format!("{error}").contains(":bindings must be a keyword map"),
        "{}",
        error
    );
    let error = parse_bindings(r#"{:schema 1 :bindings {"db" "env"}}"#, "b").unwrap_err();
    assert!(
        format!("{error}").contains("must be a keyword map"),
        "{}",
        error
    );
    let error =
        parse_bindings(r#"{:schema 1 :bindings {"db" {:provider "env"}}}"#, "b").unwrap_err();
    assert!(
        format!("{error}").contains(":ref must be a non-empty string"),
        "{}",
        error
    );
}

#[test]
fn bindings_must_match_declared_contract_ids() {
    let entries = one_env_entry();
    // A binding for an undeclared id is rejected.
    let bindings = Bindings {
        bindings: [(
            "other".to_string(),
            Binding {
                provider: Provider::Env,
                reference: "X".into(),
                secret: false,
            },
        )]
        .into_iter()
        .collect(),
    };
    let error = validate_bindings(&bindings, &entries_for(&entries), "bind").unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("no contract entry"), "{message}");
    assert!(message.contains("\"other\""), "{message}");

    // A matching binding passes; provider/kind agreement is checked.
    let bindings = Bindings {
        bindings: [(
            "db-main".to_string(),
            Binding {
                provider: Provider::Env,
                reference: "DB_URL".into(),
                secret: false,
            },
        )]
        .into_iter()
        .collect(),
    };
    validate_bindings(&bindings, &entries_for(&entries), "bind").expect("matches");

    // A env-kind entry bound through the archive provider is a mismatch.
    let bindings = Bindings {
        bindings: [(
            "db-main".to_string(),
            Binding {
                provider: Provider::File,
                reference: "x.tar.gz".into(),
                secret: false,
            },
        )]
        .into_iter()
        .collect(),
    };
    let error = validate_bindings(&bindings, &entries_for(&entries), "bind").unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("provider"), "{message}");
    assert!(message.contains("\"db-main\""), "{message}");
}

#[test]
fn public_key_entries_bind_through_the_public_key_provider_only() {
    let entries = vec![ExternalEntry {
        id: "signing".into(),
        kind: ExternalKind::PublicKey,
        required: true,
        interface: None,
        requirements: None,
        fields: [
            (
                "purpose".to_string(),
                zio_core::image::zioge::ZData::Str("release verify".into()),
            ),
            (
                "identity".to_string(),
                zio_core::image::zioge::ZData::Str("ab".repeat(32)),
            ),
            (
                "algorithm".to_string(),
                zio_core::image::zioge::ZData::Str("ed25519".into()),
            ),
        ]
        .into_iter()
        .collect(),
    }];

    // 专用 public-key provider（ref 指向 PEM/DER 材料）。
    let bindings = Bindings {
        bindings: [(
            "signing".to_string(),
            Binding {
                provider: Provider::PublicKey,
                reference: "/etc/trusted/release.pem".into(),
                secret: false,
            },
        )]
        .into_iter()
        .collect(),
    };
    validate_bindings(&bindings, &entries_for(&entries), "bind").expect("matches");

    // 通用 file provider 不服务公钥契约——来源机制冻结为专用名。
    let bindings = Bindings {
        bindings: [(
            "signing".to_string(),
            Binding {
                provider: Provider::File,
                reference: "/etc/trusted/release.pem".into(),
                secret: false,
            },
        )]
        .into_iter()
        .collect(),
    };
    let error = validate_bindings(&bindings, &entries_for(&entries), "bind").unwrap_err();
    let message = format!("{error}");
    assert!(
        message.contains("provider") && message.contains("public-key"),
        "{message}"
    );

    // 值域：public-key 在 provider 枚举里可解析（emit→parse 稳定）。
    let parsed = parse_bindings(
        r#"{:schema 1 :bindings {"signing" {:provider "public-key" :ref "/etc/trusted/release.pem"}}}"#,
        "b",
    )
    .expect("public-key provider parses");
    assert_eq!(parsed.get("signing").unwrap().provider, Provider::PublicKey);
}

#[test]
fn bindings_round_trip_and_reparse() {
    let bindings = parse_bindings(
        r#"{:schema 1 :bindings {"db-main" {:provider "env" :ref "DB_URL"}
                                "api-key" {:provider "file" :ref "/run/secrets/k" :secret true}}}"#,
        "b",
    )
    .expect("parse");
    let emitted = zio_core::bindings::emit_bindings(&bindings);
    let reparsed = parse_bindings(&emitted, "b2").expect("reparse");
    assert_eq!(reparsed, bindings, "bindings emit→parse is a fixed point");
}
