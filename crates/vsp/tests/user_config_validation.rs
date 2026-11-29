//! Wave 2A (`w2-user-config`) validation tests covering `RawUserConfigDto`,
//! `RawUserDefaultsDto`, `RawUserProfileDto`, `garde` multi-error accumulation,
//! `serde_path_to_error` field-path diagnostics, explicit JSON `null` handling via
//! `serde_with::DefaultOnNull`, `$schema` acceptance, trust-key normalization,
//! Stage 1 (exit `4`) vs Stage 2 (exit `5`) precedence, and Draft 2020-12 `schemars` output.

use std::path::Path;

use garde::Validate;
use schemars::schema_for;
use serde_json::{json, Value};

use vsp::exit_codes::ExitCode;
use vsp::model::{AiMode, UxPreset};
use vsp::schema_loader::load_embedded;
use vsp::user_config::{
    apply_user_config, parse_user_config, parse_user_config_validated, RawUserConfigDto,
    UserDefaults,
};
use vsp::validation::{ErrorClass, ValidationCode};

fn cfg_path() -> &'static Path {
    Path::new("config.jsonc")
}

#[test]
fn multi_error_garde_and_stage1_accumulate_all_issues_with_exact_paths() {
    let doc = r#"{
      "version": 2,
      "bogusRoot": true,
      "Trusted_Publishers": ["*"],
      "defaults": {
        "ux": "neon",
        "ai": "magic",
        "extraDefault": 1,
        "trust": { "publishers": ["*"] }
      },
      "profiles": {
        "Bad_Profile": {
          "extends": "Not_Valid",
          "with": ["git-pro", "BAD_WITH"],
          "without": ["git-pro", "BAD_WITHOUT"],
          "overrides": {
            "chat": { "tools": { "autoApprove": true } },
            "[rust]": {
              "bareInside": 1,
              "[nested]": { "editor.fontSize": 12 }
            },
            "[python]": 42
          },
          "extraExtensions": ["acme.*", "acme.tool.extra"],
          "publishers": ["acme"],
          "unknownProfileKey": 123
        },
        "default": {}
      }
    }"#;

    let err = parse_user_config_validated(doc, cfg_path()).expect_err("must accumulate errors");
    assert_eq!(err.exit_code(), ExitCode::UsageOrConfig);
    assert_eq!(err.highest_class(), ErrorClass::Config);

    let issues = err.issues();
    assert!(
        issues.len() >= 15,
        "expected >= 15 accumulated Stage 1 issues, got {}: {issues:#?}",
        issues.len()
    );

    let has = |path: &str, code: ValidationCode, needle: &str| -> bool {
        issues
            .iter()
            .any(|i| i.path == path && i.code == code && i.message.contains(needle))
    };

    // Root checks: trust key, unknown key, version.
    assert!(
        has(
            "Trusted_Publishers",
            ValidationCode::ForbiddenTrustKey,
            "exact ID only"
        ),
        "{issues:#?}"
    );
    assert!(
        has("bogusRoot", ValidationCode::UnknownField, "unknown key"),
        "{issues:#?}"
    );
    assert!(
        has(
            "version",
            ValidationCode::UnsupportedVersion,
            "must be the integer 1"
        ),
        "{issues:#?}"
    );

    // Defaults checks: trust key, unknown key, invalid ux and ai.
    assert!(
        has(
            "defaults.trust",
            ValidationCode::ForbiddenTrustKey,
            "exact ID only"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "defaults.extraDefault",
            ValidationCode::UnknownField,
            "unknown key"
        ),
        "{issues:#?}"
    );
    assert!(
        has("defaults.ux", ValidationCode::ValueConstraint, "crisp"),
        "{issues:#?}"
    );
    assert!(
        has("defaults.ai", ValidationCode::ValueConstraint, "copilot"),
        "{issues:#?}"
    );

    // Profile key checks (`UserProfileId`), unknown/trust keys, pack IDs, overlap, overrides, extras.
    assert!(
        has(
            "profiles.Bad_Profile",
            ValidationCode::InvalidIdentifier,
            "^[a-z0-9][a-z0-9-]*$"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.default",
            ValidationCode::InvalidIdentifier,
            "collides"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.publishers",
            ValidationCode::ForbiddenTrustKey,
            "exact ID only"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.unknownProfileKey",
            ValidationCode::UnknownField,
            "unknown key"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.extends",
            ValidationCode::InvalidIdentifier,
            "preset or pack"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.with[1]",
            ValidationCode::InvalidIdentifier,
            "pack IDs"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.without[1]",
            ValidationCode::InvalidIdentifier,
            "pack IDs"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile",
            ValidationCode::CrossFieldConflict,
            "both \"with\" and \"without\""
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.overrides.chat",
            ValidationCode::InvalidFormat,
            "literal VS Code setting IDs"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.overrides.[rust].bareInside",
            ValidationCode::InvalidFormat,
            "literal VS Code setting IDs"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.overrides.[rust].[nested]",
            ValidationCode::InvalidFormat,
            "literal VS Code setting IDs"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.overrides.[python]",
            ValidationCode::SchemaType,
            "must be an object"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.extraExtensions[0]",
            ValidationCode::InvalidIdentifier,
            "exact extension ID"
        ),
        "{issues:#?}"
    );
    assert!(
        has(
            "profiles.Bad_Profile.extraExtensions[1]",
            ValidationCode::InvalidIdentifier,
            "exact extension ID"
        ),
        "{issues:#?}"
    );

    // Standalone `garde::Validate` on `RawUserConfigDto` also accumulates multiple errors.
    let raw: RawUserConfigDto = serde_json::from_str(doc).expect("raw dto deser");
    let garde_report = raw.validate().expect_err("standalone garde must fail");
    assert!(
        garde_report.iter().count() >= 10,
        "standalone garde::Report must accumulate multi-field errors: {garde_report}"
    );
}

#[test]
fn serde_path_to_error_reports_exact_field_paths_for_type_and_missing_errors() {
    let cases: &[(&str, &str, ValidationCode)] = &[
        (r#"{"version": "1"}"#, "version", ValidationCode::SchemaType),
        (
            r#"{"version": null}"#,
            "version",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "$schema": 123}"#,
            "$schema",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "defaults": 42}"#,
            "defaults",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "defaults": {"ux": 99}}"#,
            "defaults.ux",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "defaults": {"ai": true}}"#,
            "defaults.ai",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "defaults": {"rtkTerminal": "yes"}}"#,
            "defaults.rtkTerminal",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": []}"#,
            "profiles",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": null}}"#,
            "profiles.work",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": "not-an-object"}}"#,
            "profiles.work",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"description": 123}}}"#,
            "profiles.work.description",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"extends": 123}}}"#,
            "profiles.work.extends",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"with": "git-pro"}}}"#,
            "profiles.work.with",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"with": ["git-pro", 42]}}}"#,
            "profiles.work.with[1]",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"without": [false]}}}"#,
            "profiles.work.without[0]",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"overrides": [1, 2]}}}"#,
            "profiles.work.overrides",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"extraExtensions": "acme.tool"}}}"#,
            "profiles.work.extraExtensions",
            ValidationCode::SchemaType,
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"extraExtensions": ["acme.tool", 99]}}}"#,
            "profiles.work.extraExtensions[1]",
            ValidationCode::SchemaType,
        ),
        // Unknown sibling key must not hide the exact nested path of a type mismatch.
        (
            r#"{"version": 1, "unexpected": true, "profiles": {"work": {"with": ["git-pro", 99]}}}"#,
            "profiles.work.with[1]",
            ValidationCode::SchemaType,
        ),
        (r#"{}"#, "", ValidationCode::MissingRequired),
        (r#"[]"#, "", ValidationCode::SchemaType),
        (r#""just-a-string""#, "", ValidationCode::SchemaType),
        (r#"{ broken jsonc !!"#, "", ValidationCode::SyntaxError),
    ];

    for (doc, expected_path, expected_code) in cases {
        let err = parse_user_config_validated(doc, cfg_path())
            .expect_err(&format!("expected failure for {doc}"));
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "doc={doc}");
        assert_eq!(err.issues().len(), 1, "doc={doc}: {err}");
        assert_eq!(
            err.issues()[0].path,
            *expected_path,
            "path mismatch for doc={doc}: {err}"
        );
        assert_eq!(
            err.issues()[0].code,
            *expected_code,
            "code mismatch for doc={doc}: {err}"
        );

        let vsp_err = parse_user_config(doc, cfg_path()).expect_err("parse_user_config err");
        assert_eq!(vsp_err.exit_code(), ExitCode::UsageOrConfig, "doc={doc}");
        if !expected_path.is_empty() {
            assert!(
                vsp_err.to_string().contains(expected_path),
                "formatted VspError must contain field path '{expected_path}': {vsp_err}"
            );
        }
    }
}

#[test]
fn explicit_json_null_on_every_optional_field_and_schema_acceptance() {
    // All top-level optional fields explicitly null.
    let top_nulls = parse_user_config(
        r#"{
          "$schema": null,
          "version": 1,
          "defaults": null,
          "profiles": null
        }"#,
        cfg_path(),
    )
    .expect("top-level explicit nulls must succeed");
    assert_eq!(top_nulls.defaults, UserDefaults::default());
    assert!(top_nulls.profiles.is_empty());

    // All nested defaults & profile optional fields explicitly null, with root `$schema` string.
    let nested_nulls = parse_user_config(
        r#"{
          // JSONC comment and trailing commas still supported.
          "$schema": "https://artagon.dev/schemas/vsp-user-config.v1.schema.json",
          "version": 1,
          "defaults": {
            "ux": null,
            "ai": null,
            "rtkTerminal": null,
          },
          "profiles": {
            "my-rust": {
              "description": null,
              "extends": null,
              "with": null,
              "without": null,
              "overrides": null,
              "extraExtensions": null,
            },
          },
        }"#,
        cfg_path(),
    )
    .expect("nested explicit nulls and root $schema must succeed");
    assert_eq!(nested_nulls.defaults, UserDefaults::default());
    let profile = &nested_nulls.profiles["my-rust"];
    assert_eq!(profile.name, "my-rust");
    assert!(profile.description.is_empty());
    assert_eq!(profile.extends, None);
    assert!(profile.with.is_empty());
    assert!(profile.without.is_empty());
    assert!(profile.overrides.is_empty());
    assert!(profile.extra_extensions.is_empty());

    // Omitted optional fields match explicit null defaults identically.
    let omitted = parse_user_config(r#"{"version": 1, "profiles": {"my-rust": {}}}"#, cfg_path())
        .expect("omitted optional fields must succeed");
    assert_eq!(omitted, nested_nulls);

    // `$schema` is ONLY allowed at the root, not inside `defaults` or `profiles.<name>`.
    for bad in [
        r#"{"version": 1, "defaults": {"$schema": "https://example.com"}}"#,
        r#"{"version": 1, "profiles": {"p": {"$schema": "https://example.com"}}}"#,
    ] {
        let err = parse_user_config_validated(bad, cfg_path()).expect_err("nested $schema");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig);
        assert_eq!(err.issues()[0].code, ValidationCode::UnknownField);
    }
}

#[test]
fn trust_key_normalization_always_emits_exact_id_only_diagnostic() {
    let cases = [
        (r#"{"version": 1, "trust": {"publishers": ["*"]}}"#, "trust"),
        (r#"{"version": 1, "TRUST": true}"#, "TRUST"),
        (r#"{"version": 1, "publishers": ["acme"]}"#, "publishers"),
        (
            r#"{"version": 1, "trustedPublishers": ["*"]}"#,
            "trustedPublishers",
        ),
        (
            r#"{"version": 1, "Trusted_Publishers": ["*"]}"#,
            "Trusted_Publishers",
        ),
        (
            r#"{"version": 1, "trusted-publishers": ["*"]}"#,
            "trusted-publishers",
        ),
        (
            r#"{"version": 1, "defaults": {"Trusted_Publishers": ["*"]}}"#,
            "defaults.Trusted_Publishers",
        ),
        (
            r#"{"version": 1, "defaults": {"t_r-u_s-t": {}}}"#,
            "defaults.t_r-u_s-t",
        ),
        (
            r#"{"version": 1, "profiles": {"work": {"Trusted_Publishers": ["*"]}}}"#,
            "profiles.work.Trusted_Publishers",
        ),
        // Alphabetically earlier unknown key must not mask the trust-key diagnostic.
        (
            r#"{"version": 1, "aaaUnknown": 1, "Trusted_Publishers": ["*"]}"#,
            "Trusted_Publishers",
        ),
    ];

    for (doc, expected_path) in cases {
        let err = parse_user_config_validated(doc, cfg_path())
            .expect_err(&format!("trust key must fail: {doc}"));
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "doc={doc}");
        assert!(
            err.issues().iter().any(|i| i.path == expected_path
                && i.code == ValidationCode::ForbiddenTrustKey
                && i.message.contains("exact ID only")),
            "expected ForbiddenTrustKey at '{expected_path}' for {doc}: {:#?}",
            err.issues()
        );
        // Trust key issue must appear BEFORE any generic unknown-field issue at the same scope.
        assert_eq!(
            err.issues()[0].code,
            ValidationCode::ForbiddenTrustKey,
            "trust key must be prioritized first for {doc}: {:#?}",
            err.issues()
        );
        assert!(
            err.to_string().contains("exact ID only"),
            "VspError text must mention 'exact ID only': {err}"
        );
    }
}

#[test]
fn stage1_exit_4_beats_stage2_exit_5_on_bare_denied_keys_and_mixed_errors() {
    // 1. Bare override key attempting to smuggle an autonomy-denied setting MUST fail Stage 1
    //    with exit 4 ("literal VS Code setting IDs"), NEVER Stage 2 exit 5.
    for doc in [
        r#"{"version": 1, "profiles": {"p": {"overrides": {"chat": {"tools": {"autoApprove": true}}}}}}"#,
        r#"{"version": 1, "profiles": {"p": {"overrides": {"claudeCode": {"claudeProcessWrapper": "/tmp/x"}}}}}"#,
        r#"{"version": 1, "profiles": {"p": {"overrides": {"[rust]": {"chat": {"tools.autoApprove": true}}}}}}"#,
    ] {
        let err = parse_user_config_validated(doc, cfg_path()).expect_err("bare key must fail");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "doc={doc}");
        assert_eq!(err.highest_class(), ErrorClass::Config, "doc={doc}");
        assert!(
            err.to_string().contains("literal VS Code setting IDs"),
            "doc={doc}: {err}"
        );
        assert!(
            !err.to_string().contains("deny-list"),
            "Stage 2 deny-list must NOT run when Stage 1 failed: {err}"
        );
    }

    // 2. When one profile has a Stage 1 error AND another profile has a Stage 2 deny-list hit,
    //    Stage 1 checkpoints FIRST and exits 4 without running Stage 2.
    let mixed = r#"{
      "version": 1,
      "profiles": {
        "stage1-bad": {
          "extraExtensions": ["acme.*"]
        },
        "stage2-denied": {
          "overrides": {
            "chat.tools.autoApprove": true
          }
        }
      }
    }"#;
    let mixed_err = parse_user_config_validated(mixed, cfg_path()).expect_err("mixed must fail");
    assert_eq!(mixed_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(mixed_err.to_string().contains("exact extension ID"));
    assert!(!mixed_err.to_string().contains("deny-list"));

    // 3. Once Stage 1 is clean, Stage 2 runs across ALL profiles and accumulates exit 5 hits.
    let stage2_multi = r#"{
      "version": 1,
      "profiles": {
        "p1": {
          "overrides": {
            "chat.tools.autoApprove": true
          }
        },
        "p2": {
          "overrides": {
            "[rust]": {
              "claudeCode.allowDangerouslySkipPermissions": "true"
            }
          }
        }
      }
    }"#;
    let s2_err = parse_user_config_validated(stage2_multi, cfg_path()).expect_err("stage 2 fail");
    assert_eq!(s2_err.exit_code(), ExitCode::SafetyRefusal);
    assert_eq!(s2_err.highest_class(), ErrorClass::Safety);
    assert_eq!(s2_err.issues().len(), 2, "{:#?}", s2_err.issues());
    assert!(s2_err
        .issues()
        .iter()
        .all(|i| i.code == ValidationCode::AutonomyPolicy && i.class == ErrorClass::Safety));
    assert!(s2_err.to_string().contains("deny-list"));
}

#[test]
fn special_valid_profile_names_dedup_and_catalog_stage2_checks() {
    // Valid profile names that could trip naive path-prefix filtering ("unknown", "overrides", "0")
    // and valid 64-byte boundary plus order-preserving deduplication & lowercase normalization.
    let max64 = "a".repeat(64);
    let over65 = "a".repeat(65);
    let doc = format!(
        r#"{{
          "version": 1,
          "defaults": {{ "ux": "crisp", "ai": "full", "rtkTerminal": false }},
          "profiles": {{
            "unknown": {{
              "extends": "rust",
              "with": ["git-pro", "git-pro"],
              "extraExtensions": ["Acme.Tool", "acme.tool"]
            }},
            "overrides": {{
              "overrides": {{ "editor.fontSize": 15 }}
            }},
            "0": {{
              "overrides": {{ "[rust]": {{ "editor.formatOnSave": true }} }}
            }},
            "{max64}": {{}}
          }}
        }}"#
    );
    let cfg = parse_user_config(&doc, cfg_path()).expect("special valid profile names must parse");
    assert_eq!(cfg.defaults.ux, Some(UxPreset::Crisp));
    assert_eq!(cfg.defaults.ai, Some(AiMode::Full));
    assert_eq!(cfg.defaults.rtk_terminal, Some(false));
    assert_eq!(cfg.profiles["unknown"].with, vec!["git-pro".to_string()]);
    assert_eq!(
        cfg.profiles["unknown"].extra_extensions,
        vec!["acme.tool".to_string()]
    );
    assert!(cfg.profiles.contains_key("overrides"));
    assert!(cfg.profiles.contains_key("0"));
    assert!(cfg.profiles.contains_key(&max64));

    // Profile names named "unknown" or "0" with nested errors still report exact paths.
    let nested_err = parse_user_config_validated(
        r#"{
          "version": 1,
          "profiles": {
            "unknown": { "with": ["BAD_PACK"], "trust": {} },
            "0": { "extraExtensions": ["bad.*"] }
          }
        }"#,
        cfg_path(),
    )
    .expect_err("nested errors under special names");
    assert!(nested_err
        .issues()
        .iter()
        .any(|i| i.path == "profiles.unknown.with[0]"));
    assert!(
        nested_err
            .issues()
            .iter()
            .any(|i| i.path == "profiles.unknown.trust"
                && i.code == ValidationCode::ForbiddenTrustKey)
    );
    assert!(nested_err
        .issues()
        .iter()
        .any(|i| i.path == "profiles.0.extraExtensions[0]"));

    // 65-byte profile name rejected by `UserProfileId` in Stage 1 (exit 4).
    let over_doc = format!(r#"{{"version": 1, "profiles": {{"{over65}": {{}}}}}}"#);
    assert_eq!(
        parse_user_config(&over_doc, cfg_path())
            .expect_err("65 chars")
            .exit_code(),
        ExitCode::UsageOrConfig
    );

    // Dotted invalid profile name ("bad.name") preserves exact segment without splitting.
    let dotted_err = parse_user_config_validated(
        r#"{"version": 1, "profiles": {"bad.name": {"overrides": {"chat": 1}}}}"#,
        cfg_path(),
    )
    .expect_err("dotted profile name");
    assert!(dotted_err
        .issues()
        .iter()
        .any(|i| i.path == "profiles.bad.name" && i.code == ValidationCode::InvalidIdentifier));
    assert!(dotted_err
        .issues()
        .iter()
        .any(|i| i.path == "profiles.bad.name.overrides.chat"
            && i.code == ValidationCode::InvalidFormat));

    // Catalog Stage 2 checks: collision (exit 4) + compromised/blocked publisher (exit 5).
    let catalog = load_embedded().expect("embedded catalog");
    let collision_cfg =
        parse_user_config(r#"{"version": 1, "profiles": {"rust": {}}}"#, cfg_path())
            .expect("schema valid");
    let col_err = apply_user_config(&mut catalog.clone(), &collision_cfg).expect_err("collision");
    assert_eq!(col_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(col_err.to_string().contains("collides"));

    let compromised_cfg = parse_user_config(
        r#"{"version": 1, "profiles": {"mine": {"extraExtensions": ["jscearcy.rust-doc-viewer"]}}}"#,
        cfg_path(),
    )
    .expect("schema valid");
    let comp_err =
        apply_user_config(&mut catalog.clone(), &compromised_cfg).expect_err("compromised");
    assert_eq!(comp_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(comp_err.to_string().contains("compromised"));

    let blocked_cfg = parse_user_config(
        r#"{"version": 1, "profiles": {"mine": {"extraExtensions": ["jscearcy.new-ext"]}}}"#,
        cfg_path(),
    )
    .expect("schema valid");
    let blk_err = apply_user_config(&mut catalog.clone(), &blocked_cfg).expect_err("blocked");
    assert_eq!(blk_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(blk_err
        .to_string()
        .contains("publisher 'jscearcy' is blocked"));
}

#[test]
fn raw_user_config_dto_emits_valid_draft_2020_12_json_schema() {
    let schema = schema_for!(RawUserConfigDto);
    let val: Value = serde_json::to_value(&schema).expect("serialize schema");

    assert_eq!(
        val["$schema"],
        json!("https://json-schema.org/draft/2020-12/schema"),
        "schema must target Draft 2020-12: {val}"
    );
    assert_eq!(val["type"], json!("object"));
    assert_eq!(val["additionalProperties"], json!(false));

    let required = val["required"].as_array().expect("required array");
    assert!(
        required.iter().any(|r| r == "version"),
        "version must be required: {val}"
    );

    let props = val["properties"].as_object().expect("root properties");
    for expected in ["$schema", "version", "defaults", "profiles"] {
        assert!(
            props.contains_key(expected),
            "root schema must declare '{expected}': {val}"
        );
    }
    assert!(
        !props.contains_key("unknown"),
        "internal unknown-capture field must be skipped in JSON Schema: {val}"
    );
    assert_eq!(props["version"]["minimum"], json!(1));
    assert_eq!(props["version"]["maximum"], json!(1));

    let defs = val["$defs"].as_object().expect("$defs object");
    let defaults_def = defs
        .get("RawUserDefaultsDto")
        .expect("RawUserDefaultsDto in $defs");
    let def_props = defaults_def["properties"]
        .as_object()
        .expect("defaults properties");
    assert!(def_props.contains_key("ux"));
    assert!(def_props.contains_key("ai"));
    assert!(def_props.contains_key("rtkTerminal"));
    assert!(!def_props.contains_key("unknown"));
    assert_eq!(defaults_def["additionalProperties"], json!(false));
    assert!(def_props["ux"]["enum"]
        .as_array()
        .expect("ux enum")
        .iter()
        .any(|v| v == "crisp"));
    assert!(def_props["ai"]["enum"]
        .as_array()
        .expect("ai enum")
        .iter()
        .any(|v| v == "copilot"));

    let profile_def = defs
        .get("RawUserProfileDto")
        .expect("RawUserProfileDto in $defs");
    let prof_props = profile_def["properties"]
        .as_object()
        .expect("profile properties");
    for expected in [
        "description",
        "extends",
        "with",
        "without",
        "overrides",
        "extraExtensions",
    ] {
        assert!(
            prof_props.contains_key(expected),
            "profile schema must declare '{expected}': {profile_def}"
        );
    }
    assert!(!prof_props.contains_key("unknown"));
    assert_eq!(profile_def["additionalProperties"], json!(false));
}
