//! Wave 1 foundation layer tests covering validated domain newtypes (`types`),
//! structured multi-error diagnostics (`validation`), `envconfig` runtime settings (`settings`),
//! Draft 2020-12 JSON Schema generation (`schemars`), and Marketplace API DTOs (`marketplace`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use garde::Validate;
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{serde_as, DefaultOnNull};

use vsp::exit_codes::ExitCode;
use vsp::marketplace::{
    ExtensionQueryRequest, ExtensionQueryResponse, ASSET_TYPE_VSIX_PACKAGE,
    DEFAULT_MARKETPLACE_API_URL, FLAGS_COMPAT_ALL_VERSIONS, FLAGS_COMPAT_LATEST,
    FLAGS_VSIX_VERSIONS,
};
use vsp::model::is_valid_module_id;
use vsp::policy::{is_valid_marketplace_vsix_url, is_valid_sha256_hex};
use vsp::provenance::format_unix_secs_rfc3339;
use vsp::settings::RuntimeSettings;
use vsp::types::{
    redact_url_userinfo, CleanSemver, ExactExtensionId, ExposeSecret, ExtensionId, HostPlatform,
    MarketplaceVsixUrl, PackId, ProfileLocationId, ProfileName, PublisherId, Rfc3339Timestamp,
    SafeRelPath, SecretString, SemverVersion, SettingOverrideKey, Sha256Hex, TargetPlatform,
    TypeErrorKind, UserProfileId, VsixDownloadUrl, MAX_USER_PROFILE_ID_LEN,
};
use vsp::validation::{
    deserialize_with_path, ErrorClass, FieldPath, PathSegment, ValidationAccumulator,
    ValidationCode, ValidationError, ValidationIssue,
};
use vsp::vscode::{validate_profile_name, MAX_PROFILE_NAME_LEN};
use vsp::vsix::{current_lock_platform, is_valid_extension_id_syntax};

// ---------------------------------------------------------------------------
// 1. All 17 Validated Newtypes: Matrix, Parity & Round-Trip Invariants
// ---------------------------------------------------------------------------

#[test]
fn extension_id_and_exact_extension_id_dot_rule_and_parity() {
    // Valid ExtensionId cases (including case-normalization and multi-dot name).
    for (raw, expected, expected_pub, expected_name) in [
        (
            "rust-lang.rust-analyzer",
            "rust-lang.rust-analyzer",
            "rust-lang",
            "rust-analyzer",
        ),
        (
            "MS-Python.Python",
            "ms-python.python",
            "ms-python",
            "python",
        ),
        ("a.b", "a.b", "a", "b"),
        ("0pub.9_name-1", "0pub.9_name-1", "0pub", "9_name-1"),
        (
            "pub.name.with.dots",
            "pub.name.with.dots",
            "pub",
            "name.with.dots",
        ),
    ] {
        assert!(is_valid_extension_id_syntax(raw), "legacy parity for {raw}");
        let id = ExtensionId::try_new(raw).expect("valid ExtensionId");
        assert_eq!(id.as_str(), expected);
        assert_eq!(id.publisher(), expected_pub);
        assert_eq!(id.name(), expected_name);
        assert_eq!(id.to_string(), expected);
        assert_eq!(
            serde_json::to_string(&id).expect("ser"),
            format!("\"{expected}\"")
        );

        // Borrow<str> zero-clone lookup in BTreeMap.
        let mut map = BTreeMap::new();
        map.insert(id, 42u8);
        assert_eq!(map.get(expected), Some(&42));
    }

    // Strict lowercase rejects uppercase letters.
    assert!(ExtensionId::parse_strict_lowercase("rust-lang.rust-analyzer").is_ok());
    assert!(ExtensionId::parse_strict_lowercase("Rust-Lang.rust-analyzer").is_err());

    // Multi-dot IDs are accepted by ExtensionId but rejected by ExactExtensionId.
    assert!(ExtensionId::try_new("pub.name.extra").is_ok());
    let multi_dot_err = ExactExtensionId::try_new("pub.name.extra").expect_err("multi-dot");
    assert_eq!(multi_dot_err.kind(), TypeErrorKind::InvalidExactExtensionId);
    assert_eq!(multi_dot_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(multi_dot_err.to_string().contains("exact extension ID"));

    // Valid ExactExtensionId cases.
    let exact = ExactExtensionId::try_new("Anthropic.Claude-Code").expect("exact");
    assert_eq!(exact.as_str(), "anthropic.claude-code");
    assert_eq!(exact.publisher(), "anthropic");
    assert_eq!(exact.name(), "claude-code");

    // Invalid matrix for both ExtensionId and ExactExtensionId.
    for bad in [
        "",
        "publisher",
        "publisher.",
        ".name",
        "pub..name",
        "pub.a..b",
        "-pub.name",
        "pub.-name",
        "pub.*",
        "*",
        "pub.name with space",
        "pub/name",
        "İ.foo",
    ] {
        assert!(
            !is_valid_extension_id_syntax(bad),
            "legacy parity for {bad:?}"
        );
        assert!(
            ExtensionId::try_new(bad).is_err(),
            "ExtensionId must reject {bad:?}"
        );
        assert!(
            ExactExtensionId::try_new(bad).is_err(),
            "ExactExtensionId must reject {bad:?}"
        );
    }
}

#[test]
fn publisher_pack_and_user_profile_id_matrices() {
    // PublisherId strict lowercase vs normalized.
    for ok in ["a", "rust-lang", "ms_vscode", "0abc", "anthropic"] {
        let p = PublisherId::try_new(ok).expect("valid publisher");
        assert_eq!(p.as_str(), ok);
    }
    for bad in ["", "Upper", "-lead", "_lead", "has.dot", "has space", "a/b"] {
        assert!(
            PublisherId::try_new(bad).is_err(),
            "PublisherId reject {bad:?}"
        );
    }
    assert_eq!(
        PublisherId::parse_normalized("  Rust-Lang  ")
            .expect("norm")
            .as_str(),
        "rust-lang"
    );

    // Every publisher in the real embedded catalog passes PublisherId.
    let catalog = vsp::schema_loader::load_embedded().expect("embedded catalog");
    for pub_name in &catalog.publishers.publishers {
        assert!(
            PublisherId::try_new(pub_name).is_ok(),
            "embedded catalog publisher '{pub_name}' must be valid PublisherId"
        );
    }

    // PackId parity with is_valid_module_id + parse_on_disk forbidding "default".
    for ok in ["a", "core-editor", "0-test", "rust", "default"] {
        assert!(is_valid_module_id(ok));
        assert_eq!(PackId::try_new(ok).expect("pack").as_str(), ok);
    }
    for bad in [
        "",
        "-leading",
        "UpperCase",
        "under_score",
        "../escape",
        "a.b",
    ] {
        assert!(!is_valid_module_id(bad));
        assert!(PackId::try_new(bad).is_err());
    }
    assert!(PackId::parse_on_disk("rust").is_ok());
    let default_pack_err = PackId::parse_on_disk("default").expect_err("forbid default on disk");
    assert_eq!(default_pack_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(default_pack_err.to_string().contains("default"));

    // UserProfileId: <= 64 bytes, forbids "default".
    let max_64 = "a".repeat(MAX_USER_PROFILE_ID_LEN);
    let over_65 = "a".repeat(MAX_USER_PROFILE_ID_LEN + 1);
    assert!(UserProfileId::try_new(&max_64).is_ok());
    assert!(UserProfileId::try_new(&over_65).is_err());
    assert!(UserProfileId::try_new("my-work-1").is_ok());
    let def_err = UserProfileId::try_new("default").expect_err("forbid default");
    assert_eq!(def_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(def_err.to_string().contains("collides"));
    assert!(UserProfileId::try_new("Bad_Name").is_err());
}

#[test]
fn profile_name_and_location_id_and_sha256_and_safe_rel_path_matrices() {
    // ProfileName: spaces & "default" allowed; unsafe names -> exit 5 SafetyRefusal.
    for ok in ["default", "rust", "My Profile", "java-spring", "a.b_c"] {
        assert!(validate_profile_name(ok).is_ok());
        let pn = ProfileName::try_new(ok).expect("valid ProfileName");
        assert_eq!(pn.as_str(), ok);
        assert_eq!(pn.is_default(), ok == "default");
    }
    let exact_128 = "a".repeat(MAX_PROFILE_NAME_LEN);
    let over_129 = "a".repeat(MAX_PROFILE_NAME_LEN + 1);
    assert!(ProfileName::try_new(&exact_128).is_ok());

    for bad in [
        "",
        "-p",
        "--install-extension=evil.backdoor",
        "a/b",
        "a\\b",
        "..",
        "a..b",
        "new\nline",
        "nul\0byte",
        "tab\tname",
        "del\x7fname",
        over_129.as_str(),
    ] {
        assert!(validate_profile_name(bad).is_err());
        let err = ProfileName::try_new(bad).expect_err("unsafe ProfileName");
        assert_eq!(err.kind(), TypeErrorKind::UnsafeProfileName);
        assert!(err.is_safety_refusal());
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
        assert_eq!(
            err.clone().into_vsp_error().exit_code(),
            ExitCode::SafetyRefusal
        );
        assert!(
            err.to_string().contains("unsafe VS Code profile name"),
            "{err}"
        );
    }

    // ProfileLocationId: ^[A-Za-z0-9_-]+$
    for ok in ["abc123", "A_b-9", "-1f2e3d4c"] {
        assert_eq!(ProfileLocationId::try_new(ok).expect("loc").as_str(), ok);
    }
    for bad in ["", "a/b", "a..b", "a b", "a.b", "loc\n"] {
        assert!(ProfileLocationId::try_new(bad).is_err());
    }

    // Sha256Hex: 64 lowercase hex chars.
    let valid_sha = "0123456789abcdef".repeat(4);
    let upper_sha = "0123456789ABCDEF".repeat(4);
    assert!(is_valid_sha256_hex(&valid_sha));
    assert_eq!(
        Sha256Hex::try_new(&valid_sha).expect("sha").as_str(),
        valid_sha
    );
    assert!(Sha256Hex::try_new(&upper_sha).is_err());
    assert_eq!(
        Sha256Hex::parse_normalized(&upper_sha)
            .expect("norm sha")
            .as_str(),
        valid_sha
    );
    for bad in ["", "abc", &"0".repeat(63), &"0".repeat(65), &"g".repeat(64)] {
        assert!(!is_valid_sha256_hex(bad));
        assert!(Sha256Hex::try_new(bad).is_err());
    }

    // SafeRelPath: traversal & absolute paths -> exit 5 SafetyRefusal.
    for ok in [
        "packs/rust.jsonc",
        "packs/rtk-terminal/scripts/zsh/.zshrc",
        "vsp.lock.json",
    ] {
        let p = SafeRelPath::try_new(ok).expect("safe rel path");
        assert_eq!(p.as_str(), ok);
        assert_eq!(p.as_path(), Path::new(ok));
    }
    for bad in [
        "",
        "/etc/passwd",
        "../escape.jsonc",
        "packs/../escape.jsonc",
        "packs/./rust.jsonc",
        "packs//rust.jsonc",
        "packs/",
        "packs\\rust.jsonc",
        "packs/a\0b",
    ] {
        let err = SafeRelPath::try_new(bad).expect_err("unsafe rel path");
        assert_eq!(err.kind(), TypeErrorKind::UnsafeRelPath);
        assert!(err.is_safety_refusal());
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
    }
}

#[test]
fn vsix_urls_and_secret_redaction_close_userinfo_leak() {
    // SecretString redacts Debug and exposes only via ExposeSecret.
    let secret = SecretString::from("super-secret-token-42".to_string());
    let dbg = format!("{secret:?}");
    assert!(
        !dbg.contains("super-secret-token-42"),
        "secret leaked in Debug: {dbg}"
    );
    assert!(
        dbg.contains("REDACTED"),
        "Debug must indicate redaction: {dbg}"
    );
    assert_eq!(secret.expose_secret(), "super-secret-token-42");

    // redact_url_userinfo strips credentials across valid and malformed URLs.
    assert_eq!(
        redact_url_userinfo("https://alice:hunter2@marketplace.visualstudio.com/a.vsix"),
        "https://marketplace.visualstudio.com/a.vsix"
    );
    assert_eq!(
        redact_url_userinfo("https://onlytoken@evil.example/a.vsix"),
        "https://evil.example/a.vsix"
    );
    assert_eq!(
        redact_url_userinfo("https://:justpass@evil.example/a.vsix"),
        "https://evil.example/a.vsix"
    );
    let malformed_redacted = redact_url_userinfo("https://alice:hunter2@bad host/a.vsix");
    assert!(!malformed_redacted.contains("alice"));
    assert!(!malformed_redacted.contains("hunter2"));
    assert_eq!(malformed_redacted, "https://bad host/a.vsix");
    // Query '@' is untouched when no userinfo is present.
    assert_eq!(
        redact_url_userinfo("https://marketplace.visualstudio.com/a.vsix?tag=a@b"),
        "https://marketplace.visualstudio.com/a.vsix?tag=a@b"
    );

    // MarketplaceVsixUrl valid matrix.
    for ok in [
        "https://marketplace.visualstudio.com/_apis/public/gallery/publishers/a/vsextensions/b/1.0.0/vspackage",
        "https://anthropic.gallerycdn.vsassets.io/extensions/anthropic/claude-code/1.0.0/1/Microsoft.VisualStudio.Services.VSIXPackage",
        "https://ms-python.gallery.vsassets.io/extensions/ms-python/python/1.0.0/1/pkg",
    ] {
        assert!(is_valid_marketplace_vsix_url(ok));
        let u = MarketplaceVsixUrl::parse(ok).expect("valid MarketplaceVsixUrl");
        assert_eq!(u.as_str(), ok);
        assert_eq!(u.as_url().scheme(), "https");
        let dl: VsixDownloadUrl = u.into();
        assert_eq!(dl.as_str(), ok);
        assert!(!dl.is_file_scheme());
    }

    // MarketplaceVsixUrl rejects userinfo AND never leaks the secret password in errors!
    let userinfo_url = "https://alice:topsecretpw@marketplace.visualstudio.com/pkg.vsix";
    let err = MarketplaceVsixUrl::parse(userinfo_url).expect_err("must reject userinfo");
    assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
    assert!(
        !err.to_string().contains("topsecretpw"),
        "password leaked: {err}"
    );
    assert!(!err.to_string().contains("alice"), "username leaked: {err}");
    assert!(err.to_string().contains("userinfo"), "{err}");

    // Also verify whitespace/backslash + userinfo never leaks the secret.
    let ws_userinfo = "https://alice:topsecretpw@marketplace.visualstudio.com/bad path.vsix";
    let ws_err = MarketplaceVsixUrl::parse(ws_userinfo).expect_err("must reject ws");
    assert_eq!(ws_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(
        !ws_err.to_string().contains("topsecretpw"),
        "password leaked: {ws_err}"
    );

    // Strict rejection matrix for MarketplaceVsixUrl.
    for bad in [
        "http://marketplace.visualstudio.com/pkg.vsix",
        "https://evil.example/pkg.vsix",
        "https://.gallery.vsassets.io/pkg.vsix",
        "https://gallery.vsassets.io/pkg.vsix",
        "https://127.0.0.1/pkg.vsix",
        "https://marketplace.visualstudio.com?spoof=1",
        "https://marketplace.visualstudio.com\\pkg.vsix",
        "http://localhost:8080/pkg.vsix",
        "file:///tmp/pkg.vsix",
        "not-a-url",
    ] {
        assert!(
            !is_valid_marketplace_vsix_url(bad),
            "legacy parity for {bad}"
        );
        let err = MarketplaceVsixUrl::parse(bad).expect_err("must reject");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal, "{bad}");
    }

    // VsixDownloadUrl allows loopback http and hostless file:// ONLY when allow_test_urls = true.
    for test_ok in [
        "http://localhost:8080/pkg.vsix",
        "http://127.0.0.1:9000/pkg.vsix",
        "http://[::1]:9000/pkg.vsix",
        "file:///tmp/fixture.vsix",
    ] {
        assert!(VsixDownloadUrl::parse(test_ok, false).is_err());
        let dl = VsixDownloadUrl::parse(test_ok, true).expect("test URL allowed");
        assert_eq!(dl.as_str(), test_ok);
    }
    let file_dl = VsixDownloadUrl::parse("file:///tmp/fixture.vsix", true).expect("file");
    assert!(file_dl.is_file_scheme());
    assert_eq!(file_dl.file_path_str(), Some("/tmp/fixture.vsix"));

    // Non-loopback http and file:// with host remain refused even in test mode.
    for test_bad in [
        "http://192.168.1.1/pkg.vsix",
        "http://evil.example/pkg.vsix",
        "file://evil.example/tmp/fixture.vsix",
        "http://user:pw@localhost:8080/pkg.vsix",
    ] {
        let err = VsixDownloadUrl::parse(test_bad, true).expect_err("must refuse");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
        assert!(!err.to_string().contains("pw"));
    }
}

#[test]
fn semver_override_key_platforms_and_rfc3339_timestamp_matrices() {
    // SemverVersion: strict semver + semantic ordering.
    let v1 = SemverVersion::parse("1.2.0").expect("v1");
    let v2 = SemverVersion::parse("1.10.0").expect("v2");
    assert!(v2 > v1, "semantic ordering must rank 1.10.0 > 1.2.0");
    assert_eq!(v1.as_str(), "1.2.0");
    assert!(SemverVersion::parse("1.2.3-rc.1+build.5").is_ok());
    for bad in ["", "1.2", "v1.2.3", "not-semver"] {
        assert!(SemverVersion::parse(bad).is_err(), "reject {bad:?}");
    }

    // CleanSemver: strips leading 'v', '-prerelease', '+build', whitespace -> major.minor.patch.
    assert_eq!(
        CleanSemver::parse("1.147.0").expect("c1").to_string(),
        "1.147.0"
    );
    assert_eq!(
        CleanSemver::parse(" v1.147.0-insider ")
            .expect("c2")
            .to_string(),
        "1.147.0"
    );
    assert_eq!(
        CleanSemver::parse("1.99.2+abcdef").expect("c3").to_string(),
        "1.99.2"
    );
    let parsed_from_str: CleanSemver = "v1.100.3-rc.1".parse().expect("FromStr");
    assert_eq!(
        (
            parsed_from_str.major(),
            parsed_from_str.minor(),
            parsed_from_str.patch()
        ),
        (1, 100, 3)
    );
    for bad in ["", "1.99", "abc", "v-1.0.0"] {
        let err = CleanSemver::parse(bad).expect_err("reject");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig);
        assert!(err.to_string().contains("invalid VS Code semver version"));
    }

    // SettingOverrideKey: Dotted vs LanguageBlock.
    assert_eq!(
        SettingOverrideKey::parse("editor.fontSize").expect("dotted"),
        SettingOverrideKey::Dotted("editor.fontSize".to_string())
    );
    assert_eq!(
        SettingOverrideKey::parse("[rust]").expect("lang"),
        SettingOverrideKey::LanguageBlock("[rust]".to_string())
    );
    assert!(SettingOverrideKey::parse_dotted_only("editor.fontSize").is_ok());
    assert!(SettingOverrideKey::parse_dotted_only("[rust]").is_err());
    for bad in ["", "chat", "[]", ".leading", "trailing.", "a..b", "a. b"] {
        let err = SettingOverrideKey::parse(bad).expect_err("reject bare/malformed key");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig);
        assert!(err.to_string().contains("literal VS Code setting IDs"));
    }

    // HostPlatform (5 variants, rejects "universal") & TargetPlatform (6 variants).
    assert_eq!(HostPlatform::ALL.len(), 5);
    assert_eq!(TargetPlatform::ALL.len(), 6);
    assert!(HostPlatform::parse("universal").is_err());
    assert!(HostPlatform::parse_ascii_ci("UNIVERSAL").is_err());
    assert!(serde_json::from_str::<HostPlatform>("\"universal\"").is_err());
    assert!(HostPlatform::try_from(TargetPlatform::Universal).is_err());

    for host in HostPlatform::ALL {
        let s = host.as_str();
        assert_eq!(HostPlatform::parse(s).expect("parse"), host);
        assert_eq!(
            HostPlatform::parse_ascii_ci(&s.to_ascii_uppercase()).expect("ci"),
            host
        );
        let json_str = serde_json::to_string(&host).expect("ser");
        assert_eq!(json_str, format!("\"{s}\""));
        assert_eq!(
            serde_json::from_str::<HostPlatform>(&json_str).expect("de"),
            host
        );

        let target: TargetPlatform = host.into();
        assert!(!target.is_universal());
        assert_eq!(HostPlatform::try_from(target).expect("try_from"), host);
    }

    let univ: TargetPlatform = serde_json::from_str("\"universal\"").expect("de universal");
    assert_eq!(univ, TargetPlatform::Universal);
    assert!(univ.is_universal());
    assert_eq!(serde_json::to_string(&univ).expect("ser"), "\"universal\"");
    assert_eq!(TargetPlatform::current().as_str(), current_lock_platform());

    // Rfc3339Timestamp: exact byte parity with provenance & lockfile formatting.
    for epoch in [0u64, 1_700_000_000, 1_795_801_721] {
        let ts = Rfc3339Timestamp::from_unix_secs(i64::try_from(epoch).expect("i64"))
            .expect("from_unix_secs");
        assert_eq!(ts.to_rfc3339_utc_secs(), format_unix_secs_rfc3339(epoch));
    }
    let parsed_offset = Rfc3339Timestamp::parse("2026-11-27T12:48:41.987654-05:00").expect("parse");
    assert_eq!(parsed_offset.to_rfc3339_utc_secs(), "2026-11-27T17:48:41Z");
    assert_eq!(
        serde_json::to_string(&parsed_offset).expect("ser"),
        "\"2026-11-27T17:48:41Z\""
    );
    let now_s = Rfc3339Timestamp::now_utc().to_rfc3339_utc_secs();
    assert_eq!(
        now_s.len(),
        20,
        "must be exact YYYY-MM-DDTHH:MM:SSZ: {now_s}"
    );
    assert!(now_s.ends_with('Z'));
    assert!(Rfc3339Timestamp::parse(&now_s).is_ok());

    for bad in [
        "",
        "2026-13-01T00:00:00Z",
        "2026-02-29T00:00:00Z",
        "not-a-timestamp",
    ] {
        assert!(Rfc3339Timestamp::parse(bad).is_err(), "reject {bad:?}");
    }
}

// ---------------------------------------------------------------------------
// 2. Validation Diagnostics: garde::Report, serde_path_to_error & Precedence
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct SampleCtx;

fn check_pack_syntax(val: &str, _ctx: &SampleCtx) -> garde::Result {
    PackId::try_new(val)
        .map(|_| ())
        .map_err(|err| garde::Error::new(err.to_string()))
}

#[serde_as]
#[derive(Debug, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[garde(context(SampleCtx))]
struct SampleRawPackDto {
    #[garde(range(min = 2, max = 2))]
    version: u32,
    #[garde(custom(check_pack_syntax))]
    id: String,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(inner(custom(check_pack_syntax)))]
    requires: Vec<String>,
}

#[test]
fn validation_accumulator_garde_bridge_precedence_and_staged_checkpoint() {
    // ErrorClass strict total ordering: Safety(5) > Config(4) > Operational(1).
    assert!(ErrorClass::Safety > ErrorClass::Config);
    assert!(ErrorClass::Config > ErrorClass::Operational);
    assert_eq!(ErrorClass::Safety.exit_code(), ExitCode::SafetyRefusal);
    assert_eq!(ErrorClass::Config.exit_code(), ExitCode::UsageOrConfig);
    assert_eq!(ErrorClass::Operational.exit_code(), ExitCode::Operational);

    // Multi-error garde::Report bridged into ValidationAccumulator.
    let bad_dto: SampleRawPackDto = serde_json::from_value(json!({
        "version": 9,
        "id": "BAD_ID",
        "requires": ["core-editor", "Also_Bad"]
    }))
    .expect("raw dto deser");
    let report = bad_dto
        .validate_with(&SampleCtx)
        .expect_err("must fail garde");

    let mut acc = ValidationAccumulator::new("packs/bad.jsonc");
    acc.extend_garde(report, ValidationCode::ValueConstraint, ErrorClass::Config);
    assert_eq!(
        acc.len(),
        3,
        "expected 3 accumulated garde errors: {:?}",
        acc.issues()
    );
    assert!(acc.issues().iter().any(|i| i.path == "version"));
    assert!(acc.issues().iter().any(|i| i.path == "id"));
    assert!(acc.issues().iter().any(|i| i.path == "requires[1]"));

    // Staged checkpoint fails Stage 1 (exit 4) before Stage 2 safety checks run.
    let stage1_err = acc.checkpoint_vsp().expect_err("stage 1 must stop early");
    assert_eq!(stage1_err.exit_code(), ExitCode::UsageOrConfig);

    // Adding an Operational(1) error still keeps Config(4).
    acc.push(
        FieldPath::from_key("meta"),
        ValidationCode::SyntaxError,
        ErrorClass::Operational,
        "minor op issue",
    );
    assert_eq!(
        acc.checkpoint().expect_err("err").exit_code(),
        ExitCode::UsageOrConfig
    );

    // Adding a Safety(5) type error promotes precedence to Safety(5) > Config(4) > Operational(1).
    let unsafe_url_err = MarketplaceVsixUrl::parse("http://evil.example/a.vsix").expect_err("url");
    acc.push_type_error(
        FieldPath::root()
            .with_key("targets")
            .with_key("darwin-arm64")
            .with_key("vsixUrl"),
        unsafe_url_err,
    );
    let final_err = acc.finish().expect_err("must fail");
    assert_eq!(final_err.highest_class(), ErrorClass::Safety);
    assert_eq!(final_err.exit_code(), ExitCode::SafetyRefusal);
    let vsp_err = final_err.into_vsp_error();
    assert_eq!(vsp_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(vsp_err.to_string().contains("targets.darwin-arm64.vsixUrl"));

    // Operational-only error stays exit 1.
    let op_only = ValidationError::single(ValidationIssue {
        source: "file.json".to_string(),
        path: FieldPath::root(),
        code: ValidationCode::SyntaxError,
        class: ErrorClass::Operational,
        message: "bad json".to_string(),
    });
    assert_eq!(op_only.into_vsp_error().exit_code(), ExitCode::Operational);
}

#[test]
fn serde_path_to_error_and_default_on_null_capture_exact_field_paths() {
    // Explicit null on DefaultOnNull field succeeds and defaults to empty Vec.
    let null_doc = json!({
        "version": 2,
        "id": "rust",
        "requires": null
    });
    let ok: SampleRawPackDto =
        deserialize_with_path(null_doc, "packs/rust.jsonc", ErrorClass::Config)
            .expect("explicit null allowed via DefaultOnNull");
    assert!(ok.requires.is_empty());

    // Omitted key also succeeds because #[serde(default)] is paired with DefaultOnNull.
    let omitted_doc = json!({
        "version": 2,
        "id": "rust"
    });
    let ok2: SampleRawPackDto =
        deserialize_with_path(omitted_doc, "packs/rust.jsonc", ErrorClass::Config)
            .expect("omitted key allowed via serde(default)");
    assert!(ok2.requires.is_empty());

    // Type mismatch inside array reports exact path `requires[1]`.
    let bad_type = json!({
        "version": 2,
        "id": "rust",
        "requires": ["core-editor", 123]
    });
    let err = deserialize_with_path::<SampleRawPackDto, _>(
        bad_type,
        "packs/rust.jsonc",
        ErrorClass::Config,
    )
    .expect_err("type error");
    assert_eq!(err.issues().len(), 1);
    assert_eq!(err.issues()[0].path, "requires[1]");
    assert_eq!(
        err.issues()[0].path.segments(),
        &[
            PathSegment::Key("requires".to_string()),
            PathSegment::Index(1)
        ]
    );
    assert_eq!(err.issues()[0].code, ValidationCode::SchemaType);

    // Unknown field rejected by deny_unknown_fields reports ValidationCode::UnknownField.
    let unknown = json!({
        "version": 2,
        "id": "rust",
        "unexpectedKey": true
    });
    let err_u = deserialize_with_path::<SampleRawPackDto, _>(
        unknown,
        "packs/rust.jsonc",
        ErrorClass::Config,
    )
    .expect_err("unknown field");
    assert_eq!(err_u.issues()[0].code, ValidationCode::UnknownField);
    assert_eq!(err_u.exit_code(), ExitCode::UsageOrConfig);
}

// ---------------------------------------------------------------------------
// 3. RuntimeSettings (envconfig): All 21 Env Vars & Precedence Matrix
// ---------------------------------------------------------------------------

fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

#[test]
fn runtime_settings_defaults_and_all_21_env_vars_precedence() {
    // Empty map matches RuntimeSettings::default() with safe non-zero timeouts.
    let empty = RuntimeSettings::from_map(&HashMap::new());
    assert_eq!(empty, RuntimeSettings::default());
    assert_eq!(empty.code_timeout, Duration::from_secs(120));
    assert_eq!(empty.lock_timeout, Duration::from_secs(10));
    assert_eq!(
        empty.effective_marketplace_api_url(),
        DEFAULT_MARKETPLACE_API_URL
    );
    assert!(!empty.no_color);
    assert!(!empty.compat_vspcli);
    assert!(!empty.allow_unlocked);
    assert!(!empty.bypass_pins);
    assert!(!empty.allow_test_pin_urls);
    assert!(!empty.trust_unknown_publisher);
    assert_eq!(empty.test_vscode_running_hook, None);
    assert_eq!(empty.effective_home_dir(), PathBuf::from("/"));
    assert_eq!(empty.trusted_xdg_config_home(), None);

    // Populate all 21 environment variables simultaneously.
    let full = RuntimeSettings::from_map(&env_map(&[
        ("VSPCLI_ROOT", "  /opt/vsp-catalog  "),
        ("ARTAGON_VSCODE_PINS_FILE", " /tmp/pins.json "),
        ("HOME", "/Users/dev"),
        ("XDG_CONFIG_HOME", "/custom/config/"),
        ("XDG_STATE_HOME", "/custom/state///"),
        ("XDG_CACHE_HOME", "/custom/cache/"),
        ("XDG_BIN_HOME", "/custom/bin/"),
        ("VSCODE_USER_DATA_DIR", "/data/vscode/"),
        ("VSCODE_USER_DIR", "/data/vscode/User/"),
        ("VSCODE_VSIX_CACHE_DIR", " /tmp/vsix-cache "),
        ("VSP_CODE_TIMEOUT_SECS", "45"),
        ("VSP_CODE_TIMEOUT_MS", "250"),
        ("VSP_LOCK_TIMEOUT_MS", "1500"),
        (
            "VSP_MARKETPLACE_API_URL",
            "https://user:secretpw@127.0.0.1:8443/query",
        ),
        ("VSP_COMPAT_VSPCLI", "1"),
        ("NO_COLOR", ""),
        ("ARTAGON_VSCODE_ALLOW_UNLOCKED", "1"),
        ("ARTAGON_VSCODE_BYPASS_PINS", "1"),
        ("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1"),
        ("ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER", "1"),
        ("ARTAGON_VSCODE_TEST_RUNNING", "1"),
    ]));

    assert_eq!(
        full.catalog_root_override,
        Some(PathBuf::from("/opt/vsp-catalog"))
    );
    assert_eq!(
        full.pins_file_override,
        Some(PathBuf::from("/tmp/pins.json"))
    );
    assert_eq!(full.home_dir, Some(PathBuf::from("/Users/dev")));
    assert_eq!(
        full.effective_xdg_config_home(),
        PathBuf::from("/custom/config")
    );
    assert_eq!(
        full.trusted_xdg_config_home(),
        Some(PathBuf::from("/custom/config"))
    );
    assert_eq!(
        full.effective_xdg_state_home(),
        PathBuf::from("/custom/state")
    );
    assert_eq!(
        full.effective_xdg_cache_home(),
        PathBuf::from("/custom/cache")
    );
    assert_eq!(full.effective_xdg_bin_home(), PathBuf::from("/custom/bin"));
    assert_eq!(
        full.vscode_user_data_dir,
        Some(PathBuf::from("/data/vscode"))
    );
    assert_eq!(
        full.vscode_user_dir,
        Some(PathBuf::from("/data/vscode/User"))
    );
    assert_eq!(
        full.effective_vsix_cache_dir(None),
        PathBuf::from("/tmp/vsix-cache")
    );
    assert_eq!(
        full.effective_vsix_cache_dir(Some(Path::new("/explicit"))),
        PathBuf::from("/explicit")
    );
    // VSP_CODE_TIMEOUT_SECS takes precedence over VSP_CODE_TIMEOUT_MS.
    assert_eq!(full.code_timeout, Duration::from_secs(45));
    assert_eq!(full.lock_timeout, Duration::from_millis(1500));
    assert!(full.compat_vspcli);
    // NO_COLOR="" (present, empty) MUST enable no_color.
    assert!(full.no_color);
    assert!(full.allow_unlocked);
    assert!(full.bypass_pins);
    assert!(full.unlocked_bypass_active(false));
    assert!(full.allow_test_pin_urls);
    assert!(full.trust_unknown_publisher);
    assert_eq!(full.test_vscode_running_hook, Some(true));

    // Debug output redacts userinfo in VSP_MARKETPLACE_API_URL.
    let dbg = format!("{full:?}");
    assert!(
        !dbg.contains("secretpw"),
        "password leaked in RuntimeSettings Debug: {dbg}"
    );
}

#[test]
fn runtime_settings_fail_closed_security_flags_timeouts_and_relative_xdg() {
    // Non-"1" values ("true", "yes", "1 ", "0") MUST stay false on fail-closed flags.
    let non_one = RuntimeSettings::from_map(&env_map(&[
        ("VSP_COMPAT_VSPCLI", "true"),
        ("ARTAGON_VSCODE_ALLOW_UNLOCKED", "true"),
        ("ARTAGON_VSCODE_BYPASS_PINS", "yes"),
        ("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1 "),
        ("ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER", "TRUE"),
        ("ARTAGON_VSCODE_TEST_RUNNING", "0"),
    ]));
    assert!(!non_one.compat_vspcli);
    assert!(!non_one.allow_unlocked);
    assert!(!non_one.bypass_pins);
    assert!(!non_one.unlocked_bypass_active(false));
    assert!(non_one.unlocked_bypass_active(true));
    assert!(!non_one.allow_test_pin_urls);
    assert!(!non_one.trust_unknown_publisher);
    assert_eq!(non_one.test_vscode_running_hook, Some(false));

    // Non-"0"/"1" ARTAGON_VSCODE_TEST_RUNNING yields None (falls through to OS process scan).
    let invalid_hook =
        RuntimeSettings::from_map(&env_map(&[("ARTAGON_VSCODE_TEST_RUNNING", "true")]));
    assert_eq!(invalid_hook.test_vscode_running_hook, None);

    // Malformed or zero VSP_CODE_TIMEOUT_SECS falls through to VSP_CODE_TIMEOUT_MS, then 120s.
    let fallback_to_ms = RuntimeSettings::from_map(&env_map(&[
        ("VSP_CODE_TIMEOUT_SECS", "abc"),
        ("VSP_CODE_TIMEOUT_MS", "350"),
    ]));
    assert_eq!(fallback_to_ms.code_timeout, Duration::from_millis(350));

    let zero_secs_to_default = RuntimeSettings::from_map(&env_map(&[
        ("VSP_CODE_TIMEOUT_SECS", "0"),
        ("VSP_CODE_TIMEOUT_MS", "0"),
        ("VSP_LOCK_TIMEOUT_MS", "not-a-number"),
    ]));
    assert_eq!(zero_secs_to_default.code_timeout, Duration::from_secs(120));
    assert_eq!(zero_secs_to_default.lock_timeout, Duration::from_secs(10));

    // VSP_LOCK_TIMEOUT_MS=0 is explicitly accepted (storage.rs parity).
    let zero_lock = RuntimeSettings::from_map(&env_map(&[("VSP_LOCK_TIMEOUT_MS", "0")]));
    assert_eq!(zero_lock.lock_timeout, Duration::from_millis(0));

    // Relative XDG_* paths are ignored; relative HOME yields trusted_xdg_config_home() == None.
    let rel = RuntimeSettings::from_map(&env_map(&[
        ("HOME", "relative/home"),
        ("XDG_CONFIG_HOME", "rel/config"),
        ("XDG_STATE_HOME", "rel/state"),
        ("XDG_CACHE_HOME", "rel/cache"),
        ("XDG_BIN_HOME", "rel/bin"),
    ]));
    assert_eq!(rel.xdg_config_home, None);
    assert_eq!(rel.trusted_xdg_config_home(), None);
    assert_eq!(
        rel.effective_xdg_config_home(),
        PathBuf::from("relative/home/.config")
    );
    assert_eq!(
        rel.effective_xdg_state_home(),
        PathBuf::from("relative/home/.local/state")
    );
    assert_eq!(
        rel.effective_vsix_cache_dir(None),
        PathBuf::from("relative/home/.cache/vsp/vsix")
    );
    assert_eq!(
        rel.effective_xdg_bin_home(),
        PathBuf::from("relative/home/.local/bin")
    );
}

// ---------------------------------------------------------------------------
// 4. Draft 2020-12 JSON Schema (`schemars` 1) Snapshot Assertions
// ---------------------------------------------------------------------------

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SchemaProbeModel {
    pack_id: PackId,
    user_profile: UserProfileId,
    sha256: Sha256Hex,
    vsix_url: MarketplaceVsixUrl,
    verified_at: Rfc3339Timestamp,
    host: HostPlatform,
    target: TargetPlatform,
}

#[test]
fn schemars_emits_draft_2020_12_schemas_with_exact_constraints() {
    let pack_schema = serde_json::to_value(schema_for!(PackId)).expect("pack schema");
    assert_eq!(
        pack_schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(pack_schema["type"], "string");
    assert_eq!(pack_schema["pattern"], "^[a-z0-9][a-z0-9-]*$");

    let sha_schema = serde_json::to_value(schema_for!(Sha256Hex)).expect("sha schema");
    assert_eq!(sha_schema["type"], "string");
    assert_eq!(sha_schema["pattern"], "^[0-9a-f]{64}$");
    assert_eq!(sha_schema["minLength"], 64);
    assert_eq!(sha_schema["maxLength"], 64);

    let up_schema = serde_json::to_value(schema_for!(UserProfileId)).expect("up schema");
    assert_eq!(up_schema["maxLength"], 64);

    let ts_schema = serde_json::to_value(schema_for!(Rfc3339Timestamp)).expect("ts schema");
    assert_eq!(ts_schema["type"], "string");
    assert_eq!(ts_schema["format"], "date-time");

    let host_schema = serde_json::to_value(schema_for!(HostPlatform)).expect("host schema");
    let host_variants: Vec<&str> = if let Some(arr) = host_schema["enum"].as_array() {
        arr.iter().filter_map(serde_json::Value::as_str).collect()
    } else {
        host_schema["oneOf"]
            .as_array()
            .expect("oneOf array for documented enum")
            .iter()
            .filter_map(|item| item["const"].as_str())
            .collect()
    };
    assert_eq!(
        host_variants,
        vec![
            "darwin-arm64",
            "darwin-x64",
            "linux-arm64",
            "linux-x64",
            "win32-x64"
        ]
    );
    assert!(!host_variants.contains(&"universal"));

    let target_schema = serde_json::to_value(schema_for!(TargetPlatform)).expect("target schema");
    let target_variants: Vec<&str> = if let Some(arr) = target_schema["enum"].as_array() {
        arr.iter().filter_map(serde_json::Value::as_str).collect()
    } else {
        target_schema["oneOf"]
            .as_array()
            .expect("oneOf array for documented enum")
            .iter()
            .filter_map(|item| item["const"].as_str())
            .collect()
    };
    assert_eq!(target_variants.len(), 6);
    assert!(target_variants.contains(&"universal"));

    // Sanity-check all remaining newtype schemas emit Draft 2020-12 string schemas.
    for (name, schema) in [
        (
            "ExtensionId",
            serde_json::to_value(schema_for!(ExtensionId)).expect("ext"),
        ),
        (
            "ExactExtensionId",
            serde_json::to_value(schema_for!(ExactExtensionId)).expect("exact"),
        ),
        (
            "PublisherId",
            serde_json::to_value(schema_for!(PublisherId)).expect("pub"),
        ),
        (
            "ProfileName",
            serde_json::to_value(schema_for!(ProfileName)).expect("pn"),
        ),
        (
            "ProfileLocationId",
            serde_json::to_value(schema_for!(ProfileLocationId)).expect("loc"),
        ),
        (
            "SafeRelPath",
            serde_json::to_value(schema_for!(SafeRelPath)).expect("rel"),
        ),
        (
            "MarketplaceVsixUrl",
            serde_json::to_value(schema_for!(MarketplaceVsixUrl)).expect("murl"),
        ),
        (
            "VsixDownloadUrl",
            serde_json::to_value(schema_for!(VsixDownloadUrl)).expect("dlurl"),
        ),
        (
            "SemverVersion",
            serde_json::to_value(schema_for!(SemverVersion)).expect("sv"),
        ),
        (
            "CleanSemver",
            serde_json::to_value(schema_for!(CleanSemver)).expect("cs"),
        ),
        (
            "SettingOverrideKey",
            serde_json::to_value(schema_for!(SettingOverrideKey)).expect("sok"),
        ),
    ] {
        assert_eq!(
            schema["$schema"], "https://json-schema.org/draft/2020-12/schema",
            "{name} must emit Draft 2020-12"
        );
        assert_eq!(schema["type"], "string", "{name} must have type string");
    }

    let composite = serde_json::to_value(schema_for!(SchemaProbeModel)).expect("composite");
    assert_eq!(
        composite["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert!(composite["properties"]["packId"].is_object());
    assert!(composite["properties"]["verifiedAt"].is_object());
    assert!(composite["$defs"]["Sha256Hex"].is_object());

    // Composite Raw DTO using serde_with::DefaultOnNull also produces valid Draft 2020-12 schema.
    let raw_pack_schema =
        serde_json::to_value(schema_for!(SampleRawPackDto)).expect("raw pack schema");
    assert_eq!(
        raw_pack_schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(raw_pack_schema["additionalProperties"], false);
}

// ---------------------------------------------------------------------------
// 5. Marketplace Gallery API DTOs: Extra-Field Tolerance & Missing-Field Exit 7
// ---------------------------------------------------------------------------

#[test]
fn marketplace_dtos_request_shape_extra_fields_and_fail_closed_exit_7() {
    // Request payloads match vsix.rs & dev_ops.rs byte-for-byte in JSON structure.
    let vsix_req = ExtensionQueryRequest::for_vsix_versions("rust-lang.rust-analyzer");
    let vsix_val = serde_json::to_value(&vsix_req).expect("ser vsix req");
    assert_eq!(
        vsix_val,
        json!({
            "filters": [{
                "criteria": [{ "filterType": 7, "value": "rust-lang.rust-analyzer" }],
                "pageNumber": 1,
                "pageSize": 1
            }],
            "assetTypes": [ASSET_TYPE_VSIX_PACKAGE],
            "flags": FLAGS_VSIX_VERSIONS
        })
    );

    let ids = vec!["a.b".to_string(), "c.d".to_string()];
    let compat_req = ExtensionQueryRequest::for_compat_batch(&ids, FLAGS_COMPAT_LATEST);
    let compat_val = serde_json::to_value(&compat_req).expect("ser compat req");
    assert_eq!(compat_val["flags"], FLAGS_COMPAT_LATEST);
    assert_eq!(compat_val["filters"][0]["pageSize"], 100);
    assert_eq!(compat_val["assetTypes"], json!([]));
    assert_eq!(
        ExtensionQueryRequest::for_compat_batch(&ids, FLAGS_COMPAT_ALL_VERSIONS).flags,
        17
    );

    // Forward-compatible response with extra Microsoft fields + null arrays/values.
    let resp_json = json!({
        "results": [{
            "resultMetadata": [{ "metadataType": "ResultCount", "metadataItems": [] }],
            "extensions": [{
                "publisher": {
                    "publisherId": "uuid-ignored",
                    "publisherName": "rust-lang",
                    "displayName": "rust-lang"
                },
                "extensionName": "rust-analyzer",
                "statistics": [{ "statisticName": "install", "value": 999999.0 }],
                "unknownFutureField": { "nested": true },
                "versions": [
                    {
                        "version": "0.4.2000",
                        "targetPlatform": "darwin-arm64",
                        "lastUpdated": "2026-11-27T00:00:00Z",
                        "properties": [
                            { "key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true" },
                            { "key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.95.0" },
                            { "key": "NullableProp", "value": null }
                        ],
                        "files": null
                    },
                    {
                        "version": "0.3.1999",
                        "targetPlatform": "universal",
                        "properties": [
                            { "key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.85.0" }
                        ],
                        "files": [
                            {
                                "assetType": ASSET_TYPE_VSIX_PACKAGE,
                                "source": "https://rust-lang.gallerycdn.vsassets.io/extensions/rust-lang/rust-analyzer/0.3.1999/1/Microsoft.VisualStudio.Services.VSIXPackage",
                                "extraAssetField": 123
                            }
                        ]
                    }
                ]
            }]
        }]
    });

    let parsed: ExtensionQueryResponse =
        serde_json::from_value(resp_json).expect("forward-compatible parse");
    let versions = parsed
        .first_extension_versions("rust-lang.rust-analyzer")
        .expect("versions");
    assert_eq!(versions.len(), 2);
    assert!(versions[0].is_prerelease());
    assert!(versions[0].files.is_empty());
    assert!(!versions[1].is_prerelease());
    assert_eq!(versions[1].trimmed_version(), Some("0.3.1999"));
    assert_eq!(versions[1].trimmed_target_platform(), Some("universal"));
    assert!(versions[1].vsix_package_url().is_some());

    // pick_compat_version selects the stable version over prerelease.
    let ext = parsed
        .find_extension("RUST-LANG.rust-analyzer")
        .expect("find")
        .expect("present");
    assert_eq!(ext.full_id().as_deref(), Some("rust-lang.rust-analyzer"));
    let selected = ext
        .pick_compat_version("rust-lang.rust-analyzer")
        .expect("compat")
        .expect("some");
    assert_eq!(selected.version, "0.3.1999");
    assert_eq!(selected.engine, "^1.85.0");
    assert!(!selected.prerelease);

    // Missing `results` -> exit 7 IncompleteObservation.
    let no_results: ExtensionQueryResponse = serde_json::from_value(json!({})).expect("de");
    assert_eq!(
        no_results
            .first_result_extensions()
            .expect_err("no results")
            .exit_code(),
        ExitCode::IncompleteObservation
    );

    // Missing `extensions` -> exit 7.
    let no_exts: ExtensionQueryResponse =
        serde_json::from_value(json!({ "results": [{}] })).expect("de");
    assert_eq!(
        no_exts
            .first_result_extensions()
            .expect_err("no exts")
            .exit_code(),
        ExitCode::IncompleteObservation
    );

    // Missing `versions` -> exit 7 for VSIX query.
    let no_vers: ExtensionQueryResponse = serde_json::from_value(json!({
        "results": [{
            "extensions": [{
                "publisher": { "publisherName": "pub" },
                "extensionName": "ext"
            }]
        }]
    }))
    .expect("de");
    assert_eq!(
        no_vers
            .first_extension_versions("pub.ext")
            .expect_err("no vers")
            .exit_code(),
        ExitCode::IncompleteObservation
    );

    // Missing `Microsoft.VisualStudio.Code.Engine` -> exit 7 IncompleteObservation.
    let missing_engine: ExtensionQueryResponse = serde_json::from_value(json!({
        "results": [{
            "extensions": [{
                "publisher": { "publisherName": "pub" },
                "extensionName": "ext",
                "versions": [{
                    "version": "1.0.0",
                    "properties": []
                }]
            }]
        }]
    }))
    .expect("de");
    let ext_missing_eng = missing_engine
        .find_extension("pub.ext")
        .expect("find")
        .expect("present");
    let eng_err = ext_missing_eng
        .pick_compat_version("pub.ext")
        .expect_err("missing Engine must fail closed with exit 7");
    assert_eq!(eng_err.exit_code(), ExitCode::IncompleteObservation);
    assert!(eng_err
        .to_string()
        .contains("Microsoft.VisualStudio.Code.Engine"));

    // Missing `version` string -> exit 7 IncompleteObservation.
    let missing_ver: ExtensionQueryResponse = serde_json::from_value(json!({
        "results": [{
            "extensions": [{
                "publisher": { "publisherName": "pub" },
                "extensionName": "ext",
                "versions": [{
                    "properties": [
                        { "key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.90.0" }
                    ]
                }]
            }]
        }]
    }))
    .expect("de");
    let ver_err = missing_ver
        .find_extension("pub.ext")
        .expect("find")
        .expect("present")
        .pick_compat_version("pub.ext")
        .expect_err("missing version must fail closed with exit 7");
    assert_eq!(ver_err.exit_code(), ExitCode::IncompleteObservation);
}
