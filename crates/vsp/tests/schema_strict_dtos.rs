//! Wave 3 strict catalog/pack/preset/lockfile/legacy DTO validation, discriminated `LockEntry`
//! (Option A), Astra A16 unrepresentable-state guarantees, URL userinfo redaction, Draft 2020-12
//! JSON Schema generation (`schemars`), `PolicyViolation` Option A additive fields, and golden
//! 37-entry `SHA256SUMS` parity tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use schemars::schema_for;
use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::exit_codes::ExitCode;
use vsp::legacy_loader::load_pins_state;
use vsp::model::{
    ExtensionLifecycle, ExtensionRecord, ExtensionStatus, PinsLoadState, RawDetectSpecDto,
    ScopedOverrides, SettingScope, TypedJsonValue,
};
use vsp::policy::{check_vsix_url, validate_repository, PolicyViolation, ValidationReport};
use vsp::resolver::{build_dist, sha256_hex, to_canonical_json_string};
use vsp::schema_loader::{
    embedded_snapshot_files, load_embedded, load_embedded_schema, load_explicit_catalog_dir,
    load_from_snapshot, parse_lockfile_manifest_bytes, resolve_preset_or_toolchain, LockEntry,
    LockTargetDigest, PresetResolutionSource, RawExtensionsFile, RawLockfileDto, RawPackFile,
    RawPolicyFile, RawPresetsFile, Tier1Lock,
};
use vsp::types::{
    HostPlatform, MarketplaceVsixUrl, Rfc3339Timestamp, SemverVersion, Sha256Hex, TargetPlatform,
};
use vsp::validation::{ErrorClass, FieldPath, ValidationCode, ValidationIssue};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/vsp lives two levels below repo root")
        .to_path_buf()
}

fn clone_embedded_map() -> BTreeMap<String, Vec<u8>> {
    embedded_snapshot_files()
        .iter()
        .map(|&(k, v)| (k.to_string(), v.to_vec()))
        .collect()
}

fn strip_jsonc_to_value(bytes: &[u8]) -> Value {
    let text = std::str::from_utf8(bytes).expect("utf8");
    vsp::jsonc::parse_jsonc_value(text, "fixture").expect("parse jsonc")
}

// ---------------------------------------------------------------------------
// 1. Unknown-field rejection with exact `serde_path_to_error` paths (v2.2)
// ---------------------------------------------------------------------------

#[test]
fn v2_catalog_files_reject_unknown_fields_with_serde_path_to_error_paths() {
    // a) catalog/extensions.jsonc (top-level & nested extension entry)
    {
        let mut snap = clone_embedded_map();
        let mut doc = strip_jsonc_to_value(&snap["catalog/extensions.jsonc"]);
        doc["extensions"]["rust-lang.rust-analyzer"]["rogueField"] = json!(true);
        snap.insert(
            "catalog/extensions.jsonc".to_string(),
            serde_json::to_vec(&doc).expect("ser"),
        );
        let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
            .expect_err("unknown field in extensions.jsonc must fail");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "{msg}");
        assert!(msg.contains("extensions.rust-lang.rust-analyzer"), "{msg}");
    }

    // b) catalog/policy.jsonc (nested scope spec & autonomyDenyList)
    {
        let mut snap = clone_embedded_map();
        let mut doc = strip_jsonc_to_value(&snap["catalog/policy.jsonc"]);
        doc["scopes"]["telemetry.telemetryLevel"]["unexpectedFlag"] = json!(1);
        snap.insert(
            "catalog/policy.jsonc".to_string(),
            serde_json::to_vec(&doc).expect("ser"),
        );
        let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
            .expect_err("unknown field in policy.jsonc must fail");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "{msg}");
        assert!(msg.contains("scopes.telemetry.telemetryLevel"), "{msg}");
    }

    // c) packs/rust.jsonc (top-level & nested settings/detect)
    {
        let mut snap = clone_embedded_map();
        let mut doc = strip_jsonc_to_value(&snap["packs/rust.jsonc"]);
        doc["detect"]["rules"][0]["typoKey"] = json!("nope");
        snap.insert(
            "packs/rust.jsonc".to_string(),
            serde_json::to_vec(&doc).expect("ser"),
        );
        let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
            .expect_err("unknown field in packs/rust.jsonc must fail");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "{msg}");
        assert!(msg.contains("detect.rules[0]"), "{msg}");
    }

    // d) presets.jsonc (nested preset entry)
    {
        let mut snap = clone_embedded_map();
        let mut doc = strip_jsonc_to_value(&snap["presets.jsonc"]);
        doc["presets"]["rust"]["extraBogusKey"] = json!("bad");
        snap.insert(
            "presets.jsonc".to_string(),
            serde_json::to_vec(&doc).expect("ser"),
        );
        let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
            .expect_err("unknown field in presets.jsonc must fail");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "{msg}");
        assert!(msg.contains("presets.rust"), "{msg}");
    }

    // e) vsp.lock.json (nested lock entry & nested target digest)
    {
        let mut snap = clone_embedded_map();
        let mut doc: Value = serde_json::from_slice(&snap["vsp.lock.json"]).expect("parse lock");
        doc["extensions"]["editorconfig.editorconfig"]["targets"]["universal"]["rogueDigestKey"] =
            json!("bad");
        snap.insert(
            "vsp.lock.json".to_string(),
            serde_json::to_vec(&doc).expect("ser"),
        );
        let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
            .expect_err("unknown field in vsp.lock.json must fail");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "{msg}");
        assert!(
            msg.contains("extensions.editorconfig.editorconfig.targets.universal"),
            "{msg}"
        );
    }
}

#[test]
fn retired_legacy_catalog_fails_closed_and_pins_reject_unknown_fields() {
    // 1. Full retired v2 layout (`catalog/extensions.json` + `modules/` + `profiles/`, no `packs/`)
    //    must fail closed with UsageOrConfig (exit 4) naming the required `packs/` layout (D3).
    {
        let tmp = TempDir::new().expect("tmp");
        fs::create_dir_all(tmp.path().join("catalog")).expect("catalog");
        fs::create_dir_all(tmp.path().join("modules/capabilities/demo")).expect("module");
        fs::create_dir_all(tmp.path().join("profiles/demo")).expect("profile");
        fs::write(
            tmp.path().join("catalog/extensions.json"),
            r#"{"version":1,"extensions":{}}"#,
        )
        .expect("extensions");
        fs::write(
            tmp.path().join("modules/capabilities/demo/module.json"),
            r#"{"version":1,"id":"demo","kind":"capability"}"#,
        )
        .expect("module");
        fs::write(
            tmp.path().join("profiles/demo/profile.json"),
            r#"{"version":1,"name":"demo","modules":["demo"],"ux":"default"}"#,
        )
        .expect("profile");

        let err = load_explicit_catalog_dir(tmp.path())
            .expect_err("retired legacy catalog layout must fail closed");
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        let msg = err.to_string();
        assert!(msg.contains("retired legacy catalog layout"), "{msg}");
        assert!(msg.contains("packs/"), "{msg}");
        assert!(msg.contains("presets.jsonc"), "{msg}");
    }

    // 2. Partial retired legacy layouts (`modules/` only, `profiles/` only, or
    //    `catalog/extensions.json` only) also fail closed naming `packs/`.
    for marker in ["modules", "profiles", "catalog/extensions.json"] {
        let tmp = TempDir::new().expect("tmp");
        if marker.ends_with(".json") {
            fs::create_dir_all(tmp.path().join("catalog")).expect("mkdir catalog");
            fs::write(tmp.path().join(marker), r#"{"version":1,"extensions":{}}"#)
                .expect("write extensions");
        } else {
            fs::create_dir_all(tmp.path().join(marker)).expect("mkdir marker");
        }
        let err = load_explicit_catalog_dir(tmp.path()).expect_err(&format!(
            "partial legacy marker '{marker}' must fail closed"
        ));
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{marker}: {err}");
        let msg = err.to_string();
        assert!(
            msg.contains("retired") && msg.contains("packs/"),
            "{marker}: {msg}"
        );
    }

    // 2b. Mixed checkouts containing valid `packs/` markers alongside retired `modules/` or
    //     `profiles/` directories must also fail closed with UsageOrConfig (exit 4).
    for retired in ["modules", "profiles"] {
        let tmp = TempDir::new().expect("tmp");
        fs::create_dir_all(tmp.path().join("packs")).expect("mkdir packs");
        fs::create_dir_all(tmp.path().join("catalog")).expect("mkdir catalog");
        fs::create_dir_all(tmp.path().join(retired)).expect("mkdir retired");
        fs::write(tmp.path().join("presets.jsonc"), "{}").expect("write presets");
        fs::write(tmp.path().join("catalog/extensions.jsonc"), "{}").expect("write exts");
        fs::write(tmp.path().join("catalog/policy.jsonc"), "{}").expect("write policy");
        fs::write(tmp.path().join("vsp.lock.json"), "{}").expect("write lock");

        let err = load_explicit_catalog_dir(tmp.path()).expect_err(&format!(
            "mixed packs/ + {retired}/ catalog must fail closed"
        ));
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{retired}: {err}");
        let msg = err.to_string();
        assert!(
            msg.contains("retired")
                && msg.contains("packs/")
                && msg.contains("rm -rf modules profiles"),
            "{retired}: {msg}"
        );
    }

    // 3. Legacy extension-pins.json override (ARTAGON_VSCODE_PINS_FILE) still rejects unknown
    //    fields into PinsLoadState::Invalid.
    let tmp = TempDir::new().expect("tmp");
    let pins_path = tmp.path().join("extension-pins.json");
    fs::write(
        &pins_path,
        r#"{"version":1,"pins":{"a.b":{"version":"1.0.0","sha256":"","vsix_url":"","rogue":true}}}"#,
    )
    .expect("write pins");
    match load_pins_state(&pins_path) {
        PinsLoadState::Invalid { error, .. } => {
            assert!(error.contains("unknown field"), "{error}");
            assert!(error.contains("pins.a.b"), "{error}");
        }
        other => panic!("expected PinsLoadState::Invalid, got {other:?}"),
    }
}

#[test]
fn pack_nullable_fields_accept_explicit_json_null_via_default_on_null() {
    let mut snap = clone_embedded_map();
    let null_pack = json!({
        "version": 2,
        "id": "null-pack",
        "kind": "capability",
        "description": null,
        "requires": null,
        "defaultWith": null,
        "conflicts": null,
        "extensions": null,
        "settings": { "workspace": null, "profile": null },
        "tasks": null,
        "detect": null,
        "retireOnSwitch": null,
        "scripts": null
    });
    snap.insert(
        "packs/null-pack.jsonc".to_string(),
        serde_json::to_vec(&null_pack).expect("ser"),
    );
    let schema = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect("explicit JSON nulls on nullable pack fields must be accepted");
    let def = schema
        .catalog
        .modules
        .get("null-pack")
        .expect("null-pack loaded");
    assert!(def.workspace_settings.is_none());
    assert!(def.profile_settings.is_none());
    assert!(def.tasks_doc.is_none());
    assert!(def.manifest.detect.is_none());
}

// ---------------------------------------------------------------------------
// 2. Discriminated LockEntry, Astra A16 & Byte-for-Byte `vsp.lock.json` Identity
// ---------------------------------------------------------------------------

#[test]
fn shipped_vsp_lock_json_roundtrips_byte_for_byte_identical() {
    let lock_path = repo_root().join("vsp.lock.json");
    let original_bytes = fs::read(&lock_path).expect("read shipped vsp.lock.json");
    let original_str = std::str::from_utf8(&original_bytes).expect("utf8");

    let manifest =
        parse_lockfile_manifest_bytes(&original_bytes, "vsp.lock.json").expect("parse lockfile");
    assert_eq!(manifest.version, 2);
    assert_eq!(manifest.extensions.len(), 103);

    // 1. Direct serde_json pretty serialization + trailing newline matches byte-for-byte.
    let mut pretty = serde_json::to_string_pretty(&manifest).expect("pretty serialize");
    pretty.push('\n');
    assert_eq!(
        pretty, original_str,
        "LockfileManifest -> RawLockfileDto pretty JSON must match shipped vsp.lock.json byte-for-byte"
    );

    // 2. Canonical JSON serializer also matches byte-for-byte.
    let canonical = to_canonical_json_string(&manifest).expect("canonical serialize");
    assert_eq!(
        canonical, original_str,
        "to_canonical_json_string(&manifest) must match shipped vsp.lock.json byte-for-byte"
    );
}

#[test]
fn astra_a16_illegal_lock_states_rejected_and_unrepresentable_by_construction() {
    let sha = "a".repeat(64);
    let good_url = "https://marketplace.visualstudio.com/_apis/public/gallery/publishers/anthropic/vsextensions/claude-code/2.0.0/vspackage";

    // a) Platform-only (universal: false) with top-level sha256/vsixUrl -> exit 4.
    let mixed_flat = json!({
        "version": 2,
        "pinRequired": false,
        "platforms": ["darwin-arm64", "universal"],
        "extensions": {
            "anthropic.claude-code": {
                "tier": 1,
                "universal": false,
                "status": "verified",
                "version": "2.0.0",
                "sha256": sha,
                "vsixUrl": good_url,
                "targets": {
                    "darwin-arm64": { "sha256": sha, "vsixUrl": good_url }
                }
            }
        }
    });
    let err_flat =
        parse_lockfile_manifest_bytes(mixed_flat.to_string().as_bytes(), "vsp.lock.json")
            .expect_err("universal:false + top-level sha256/vsixUrl must fail");
    assert_eq!(err_flat.exit_code(), ExitCode::UsageOrConfig, "{err_flat}");
    assert!(
        err_flat
            .to_string()
            .contains("must not declare top-level sha256 or vsixUrl"),
        "{err_flat}"
    );

    // b) Platform-only (universal: false) with `"universal"` target -> exit 4.
    let univ_target = json!({
        "version": 2,
        "pinRequired": false,
        "platforms": ["darwin-arm64", "universal"],
        "extensions": {
            "anthropic.claude-code": {
                "tier": 1,
                "universal": false,
                "status": "verified",
                "version": "2.0.0",
                "targets": {
                    "universal": { "sha256": sha, "vsixUrl": good_url }
                }
            }
        }
    });
    let err_ut = parse_lockfile_manifest_bytes(univ_target.to_string().as_bytes(), "vsp.lock.json")
        .expect_err("universal:false + universal target must fail");
    assert_eq!(err_ut.exit_code(), ExitCode::UsageOrConfig, "{err_ut}");
    assert!(
        err_ut
            .to_string()
            .contains("must not declare a 'universal' target"),
        "{err_ut}"
    );

    // c) Platform-only with unknown host platform -> exit 4.
    let bad_plat = json!({
        "version": 2,
        "pinRequired": false,
        "platforms": ["darwin-arm64"],
        "extensions": {
            "anthropic.claude-code": {
                "tier": 1,
                "universal": false,
                "status": "verified",
                "version": "2.0.0",
                "targets": {
                    "plan9-mips": { "sha256": sha, "vsixUrl": good_url }
                }
            }
        }
    });
    let err_plat = parse_lockfile_manifest_bytes(bad_plat.to_string().as_bytes(), "vsp.lock.json")
        .expect_err("unknown host platform must fail");
    assert_eq!(err_plat.exit_code(), ExitCode::UsageOrConfig, "{err_plat}");

    // d) Tier 2 with sha256 or Tier 3 with version -> exit 4.
    let bad_t2 = json!({
        "version": 2,
        "extensions": {
            "a.b": { "tier": 2, "status": "verified", "version": "1.0.0", "sha256": sha }
        }
    });
    assert_eq!(
        parse_lockfile_manifest_bytes(bad_t2.to_string().as_bytes(), "vsp.lock.json")
            .expect_err("tier 2 with sha256")
            .exit_code(),
        ExitCode::UsageOrConfig
    );
    let bad_t3 = json!({
        "version": 2,
        "extensions": {
            "a.b": { "tier": 3, "version": "1.0.0" }
        }
    });
    assert_eq!(
        parse_lockfile_manifest_bytes(bad_t3.to_string().as_bytes(), "vsp.lock.json")
            .expect_err("tier 3 with version")
            .exit_code(),
        ExitCode::UsageOrConfig
    );

    // e) Type-level Astra A16: Tier1Lock::VerifiedPlatform NEVER resolves TargetPlatform::Universal.
    let plat_entry = LockEntry::Tier1(Tier1Lock::VerifiedPlatform {
        version: SemverVersion::parse("2.0.0").expect("ver"),
        verified_at: Some(Rfc3339Timestamp::parse("2026-11-27T17:48:41Z").expect("ts")),
        targets: BTreeMap::from([(
            HostPlatform::DarwinArm64,
            LockTargetDigest {
                sha256: Sha256Hex::try_new(&sha).expect("sha"),
                vsix_url: MarketplaceVsixUrl::parse(good_url).expect("url"),
            },
        )]),
        manifest_facts: None,
        signature_status: None,
    });
    assert!(plat_entry.host_digest(TargetPlatform::Universal).is_none());
    assert!(plat_entry.host_digest(TargetPlatform::LinuxX64).is_none());
    assert!(plat_entry
        .host_digest(TargetPlatform::DarwinArm64)
        .is_some());
}

// ---------------------------------------------------------------------------
// 3. Spoofed VSIX URL Exit 5 & Mandatory Userinfo Redaction
// ---------------------------------------------------------------------------

#[test]
fn spoofed_vsix_url_exits_5_and_redacts_userinfo_credentials_everywhere() {
    let secret_pw = "super-secret-pw-98765";
    let secret_user = "leak-user-42";
    let cred_url = format!(
        "https://{secret_user}:{secret_pw}@marketplace.visualstudio.com/_apis/public/gallery/pkg.vsix"
    );

    // 1. Direct `check_vsix_url` redacts credentials in both strict and test modes.
    for allow_test in [false, true] {
        let err = check_vsix_url(&cred_url, allow_test).expect_err("userinfo URL must fail");
        assert!(err.contains("rejected URL with userinfo"), "{err}");
        assert!(
            !err.contains(secret_pw) && !err.contains(secret_user),
            "check_vsix_url leaked credentials: {err}"
        );
    }

    // 2. Spoofed userinfo URL in universal Tier 1 `vsp.lock.json` -> exit 5 + redacted!
    let mut snap = clone_embedded_map();
    let mut lock_val: Value = serde_json::from_slice(&snap["vsp.lock.json"]).expect("parse lock");
    lock_val["extensions"]["enkia.tokyo-night"]["vsixUrl"] = json!(cred_url);
    snap.insert(
        "vsp.lock.json".to_string(),
        serde_json::to_vec(&lock_val).expect("ser"),
    );
    let err_univ = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect_err("userinfo URL in lockfile must exit 5");
    assert_eq!(err_univ.exit_code(), ExitCode::SafetyRefusal, "{err_univ}");
    let msg_univ = err_univ.to_string();
    assert!(
        !msg_univ.contains(secret_pw) && !msg_univ.contains(secret_user),
        "universal lockfile error leaked credentials: {msg_univ}"
    );

    // 3. Spoofed userinfo URL in per-platform Tier 1 target -> exit 5 + redacted!
    let mut snap_plat = clone_embedded_map();
    let mut lock_plat: Value =
        serde_json::from_slice(&snap_plat["vsp.lock.json"]).expect("parse lock");
    lock_plat["extensions"]["anthropic.claude-code"]["targets"]["darwin-arm64"]["vsixUrl"] =
        json!(cred_url);
    snap_plat.insert(
        "vsp.lock.json".to_string(),
        serde_json::to_vec(&lock_plat).expect("ser"),
    );
    let err_plat = load_from_snapshot(PathBuf::from("<test>"), &snap_plat)
        .expect_err("userinfo URL in per-platform target must exit 5");
    assert_eq!(err_plat.exit_code(), ExitCode::SafetyRefusal, "{err_plat}");
    let msg_plat = err_plat.to_string();
    assert!(
        !msg_plat.contains(secret_pw) && !msg_plat.contains(secret_user),
        "platform lockfile error leaked credentials: {msg_plat}"
    );
}

// ---------------------------------------------------------------------------
// 4. Unknown `ExtensionStatus` Rejection & `ExtensionRecord::lifecycle()`
// ---------------------------------------------------------------------------

#[test]
fn unknown_extension_status_rejected_at_raw_dto_parse_and_lifecycle_pairs_replaced_by() {
    let mut snap = clone_embedded_map();
    let mut doc = strip_jsonc_to_value(&snap["catalog/extensions.jsonc"]);
    doc["extensions"]["rust-lang.rust-analyzer"]["status"] = json!("mystery-status");
    snap.insert(
        "catalog/extensions.jsonc".to_string(),
        serde_json::to_vec(&doc).expect("ser"),
    );
    let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect_err("unknown extension status must be rejected at parse");
    assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
    assert!(
        err.to_string()
            .contains("extensions.rust-lang.rust-analyzer.status"),
        "{err}"
    );

    let superseded = ExtensionRecord {
        publisher: "old".to_string(),
        group: "General".to_string(),
        status: ExtensionStatus::Superseded,
        universal: true,
        replaced_by: Some("new.replacement".to_string()),
        pack_members: Vec::new(),
        theme_labels: Vec::new(),
        notes: None,
        compromised_versions: Vec::new(),
        advisory: None,
        impersonates: None,
        superseded_by_builtin: None,
        vetting: None,
    };
    assert_eq!(
        superseded.lifecycle(),
        ExtensionLifecycle::Superseded {
            replaced_by: Some("new.replacement".to_string())
        }
    );

    let active = ExtensionRecord {
        status: ExtensionStatus::Active,
        replaced_by: None,
        ..superseded
    };
    assert_eq!(active.lifecycle(), ExtensionLifecycle::Active);
}

// ---------------------------------------------------------------------------
// 5. `DetectRule` Empty-Path & Traversal Rejection + Typed Policy Models
// ---------------------------------------------------------------------------

#[test]
fn detect_rule_rejects_empty_paths_and_traversal_paths() {
    // a) Path traversal / absolute path / empty string in v2.2 pack detect rule -> exit 5!
    for bad_rule in [
        json!({ "type": "file", "path": "../outside.txt" }),
        json!({ "type": "file", "path": "/etc/passwd" }),
        json!({ "type": "file", "path": "" }),
        json!({ "type": "glob", "pattern": "*.rs", "dir": ".." }),
        json!({ "type": "file_and_absent", "present": "Cargo.toml", "absent": "../secret" }),
        json!({
            "type": "file_and_grep",
            "paths": ["Cargo.toml"],
            "search_dir": "../escape",
            "glob": "*.rs",
            "pattern": "fn main"
        }),
    ] {
        let mut snap = clone_embedded_map();
        let mut pack = strip_jsonc_to_value(&snap["packs/rust.jsonc"]);
        pack["detect"]["rules"] = json!([bad_rule]);
        snap.insert(
            "packs/rust.jsonc".to_string(),
            serde_json::to_vec(&pack).expect("ser"),
        );
        let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
            .expect_err("unsafe detect rule path must fail");
        assert_eq!(
            err.exit_code(),
            ExitCode::SafetyRefusal,
            "expected exit 5 for {bad_rule}, got: {err}"
        );
    }

    // b) Empty `paths: []` on `any_file` / `all_files` / `file_and_grep` -> exit 4!
    let mut snap = clone_embedded_map();
    let mut pack = strip_jsonc_to_value(&snap["packs/rust.jsonc"]);
    pack["detect"]["rules"] = json!([{ "type": "any_file", "paths": [] }]);
    snap.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec(&pack).expect("ser"),
    );
    let err_empty = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect_err("empty paths array in any_file must fail");
    assert_eq!(
        err_empty.exit_code(),
        ExitCode::UsageOrConfig,
        "{err_empty}"
    );

    // c) Direct RawDetectSpecDto conversion rejects traversal with exit 5.
    let raw: RawDetectSpecDto = serde_json::from_value(json!({
        "priority": 10,
        "rules": [{ "type": "file", "path": "../secret" }]
    }))
    .expect("deserialize raw detect dto");
    let mut acc = vsp::validation::ValidationAccumulator::new("test");
    assert!(raw
        .into_domain(&FieldPath::from_key("detect"), &mut acc)
        .is_none());
    assert_eq!(
        acc.finish_vsp().expect_err("must fail").exit_code(),
        ExitCode::SafetyRefusal
    );
}

#[test]
fn typed_models_enforce_setting_scope_typed_json_value_and_scoped_overrides() {
    // 1. DefaultProfileExpectation value/type mismatch rejected at schema load (exit 4).
    let mut snap = clone_embedded_map();
    let mut pol = strip_jsonc_to_value(&snap["catalog/policy.jsonc"]);
    pol["defaultProfileExpectations"]["extensions.autoUpdate"]["expected"] = json!(false);
    snap.insert(
        "catalog/policy.jsonc".to_string(),
        serde_json::to_vec(&pol).expect("ser"),
    );
    let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect_err("mismatched DefaultProfileExpectation type/value must fail");
    assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");

    // 2. Invalid SettingScope rejected at schema load (exit 4).
    let mut snap2 = clone_embedded_map();
    let mut pol2 = strip_jsonc_to_value(&snap2["catalog/policy.jsonc"]);
    pol2["scopes"]["telemetry.telemetryLevel"]["scope"] = json!("cosmic");
    snap2.insert(
        "catalog/policy.jsonc".to_string(),
        serde_json::to_vec(&pol2).expect("ser"),
    );
    let err2 = load_from_snapshot(PathBuf::from("<test>"), &snap2)
        .expect_err("invalid SettingScope must fail");
    assert_eq!(err2.exit_code(), ExitCode::UsageOrConfig, "{err2}");

    // 3. Embedded catalog loads typed SettingScope & TypedJsonValue & ScopedOverrides.
    let catalog = load_embedded().expect("embedded catalog");
    let policy = catalog.policy.as_ref().expect("v2.2 policy");
    assert_eq!(
        policy.scopes["telemetry.telemetryLevel"].scope,
        SettingScope::Application
    );
    assert_eq!(
        policy.default_profile_expectations["extensions.autoUpdate"].expected,
        TypedJsonValue::String("off".to_string())
    );
    assert_eq!(
        catalog.profiles["ai"]
            .overrides
            .profile
            .get("chat.editor.fontSize"),
        Some(&json!(14))
    );
    assert!(ScopedOverrides::from_raw_value(json!(42), "test").is_err());
}

// ---------------------------------------------------------------------------
// 6. `PolicyViolation` Option A Additive `path`/`code` & v2.2 Diagnostic Cleanliness
// ---------------------------------------------------------------------------

#[test]
fn policy_violation_supports_optional_path_code_and_validation_issue_bridge() {
    let plain = PolicyViolation::new("catalog/policy.jsonc", "plain error");
    let plain_json = serde_json::to_value(&plain).expect("ser plain");
    assert_eq!(
        plain_json,
        json!({"source": "catalog/policy.jsonc", "message": "plain error"})
    );
    assert!(plain_json.get("path").is_none());
    assert!(plain_json.get("code").is_none());

    let issue = ValidationIssue {
        source: "catalog/policy.jsonc".to_string(),
        path: FieldPath::from_key("scopes").with_key("telemetry.telemetryLevel"),
        code: ValidationCode::PolicyViolation,
        class: ErrorClass::Config,
        message: "scope violation".to_string(),
    };
    let mut report = ValidationReport {
        checked_files: 1,
        violations: Vec::new(),
        warnings: Vec::new(),
    };
    report.push_issue(issue);
    assert_eq!(report.violations.len(), 1);
    let v_json = serde_json::to_value(&report.violations[0]).expect("ser detailed");
    assert_eq!(v_json["source"], "catalog/policy.jsonc");
    assert_eq!(v_json["message"], "scope violation");
    assert_eq!(v_json["path"], "scopes.telemetry.telemetryLevel");
    assert_eq!(v_json["code"], "policy_violation");

    // Cleanliness check on embedded v2.2 catalog.
    let catalog = load_embedded().expect("embedded");
    let rep = validate_repository(&catalog);
    assert!(
        rep.is_ok(),
        "embedded catalog violations: {:#?}",
        rep.violations
    );
}

// ---------------------------------------------------------------------------
// 7. Draft 2020-12 JSON Schema (`schemars::schema_for!`) for Core Raw DTOs
// ---------------------------------------------------------------------------

#[test]
fn schemars_draft_2020_12_schemas_emit_for_all_core_raw_dtos() {
    let schemas: [(&str, Value, &[&str]); 5] = [
        (
            "RawPackFile",
            serde_json::to_value(schema_for!(RawPackFile)).expect("RawPackFile schema"),
            &["version", "id", "kind"],
        ),
        (
            "RawPresetsFile",
            serde_json::to_value(schema_for!(RawPresetsFile)).expect("RawPresetsFile schema"),
            &["version"],
        ),
        (
            "RawLockfileDto",
            serde_json::to_value(schema_for!(RawLockfileDto)).expect("RawLockfileDto schema"),
            &["version"],
        ),
        (
            "RawExtensionsFile",
            serde_json::to_value(schema_for!(RawExtensionsFile)).expect("RawExtensionsFile schema"),
            &["version", "defaults"],
        ),
        (
            "RawPolicyFile",
            serde_json::to_value(schema_for!(RawPolicyFile)).expect("RawPolicyFile schema"),
            &["version", "vscodeVersion"],
        ),
    ];

    for (name, schema_val, expected_required) in schemas {
        let meta = schema_val["$schema"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: missing $schema"));
        assert!(
            meta.contains("2020-12"),
            "{name}: expected Draft 2020-12 $schema, got {meta}"
        );
        assert_eq!(
            schema_val["additionalProperties"],
            json!(false),
            "{name}: strict deny_unknown_fields DTO must emit additionalProperties: false"
        );
        let required = schema_val["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: missing required array"));
        for req_key in expected_required {
            assert!(
                required.iter().any(|v| v.as_str() == Some(*req_key)),
                "{name}: expected required field '{req_key}' in {required:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 8. 37-Entry Golden `SHA256SUMS` Parity Preserved Intact
// ---------------------------------------------------------------------------

#[test]
fn golden_37_entry_sha256sums_parity_intact_after_strict_dto_cutover() {
    let catalog = load_embedded().expect("embedded catalog");
    let out = TempDir::new().expect("tmp dist");
    let dist = build_dist(&catalog, out.path()).expect("build_dist");
    assert_eq!(dist.checksums.len(), 37);

    let sums_bytes = fs::read(&dist.sha256sums_path).expect("read SHA256SUMS");
    let oracle_raw = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2_1_golden_sha256.json"),
    )
    .expect("read golden oracle");
    let oracle: Value = serde_json::from_str(&oracle_raw).expect("parse oracle");
    assert_eq!(
        sha256_hex(&sums_bytes),
        oracle["dist_sha256sums_sha256"]
            .as_str()
            .expect("oracle sha256"),
        "37-entry SHA256SUMS drifted after Wave 3 strict DTO cutover"
    );
}

#[test]
fn jsonc_typed_helpers_preserve_exit_1_syntax_vs_exit_4_schema_paths() {
    // 1. JSONC syntax error -> exit 1 (`Operational`).
    let syntax_err = vsp::jsonc::parse_jsonc_typed::<RawPackFile>("{ broken", "bad.jsonc")
        .expect_err("syntax error must fail");
    assert_eq!(
        syntax_err.exit_code(),
        ExitCode::Operational,
        "{syntax_err}"
    );

    // 2. JSONC schema / unknown-field error -> exit 4 (`UsageOrConfig`) with path.
    let schema_err = vsp::jsonc::parse_jsonc_typed::<RawPackFile>(
        r#"{"version":2,"id":"x","kind":"capability","settings":{"badKey":1}}"#,
        "bad.jsonc",
    )
    .expect_err("unknown field must fail");
    assert_eq!(
        schema_err.exit_code(),
        ExitCode::UsageOrConfig,
        "{schema_err}"
    );
    assert!(schema_err.to_string().contains("settings"), "{schema_err}");

    // 3. Strict JSON syntax error -> exit 1; strict JSON schema error -> exit 4 with path.
    let tmp = TempDir::new().expect("tmp");
    let bad_syntax_path = tmp.path().join("bad-syntax.json");
    fs::write(&bad_syntax_path, "{ // comment forbidden in strict json\n}").expect("write");
    let strict_syn = vsp::jsonc::read_strict_json_typed::<RawLockfileDto>(&bad_syntax_path)
        .expect_err("comments forbidden in strict JSON");
    assert_eq!(
        strict_syn.exit_code(),
        ExitCode::Operational,
        "{strict_syn}"
    );

    let bad_schema_path = tmp.path().join("bad-schema.json");
    fs::write(
        &bad_schema_path,
        r#"{"version":2,"extensions":{"a.b":{"tier":3,"unexpected":1}}}"#,
    )
    .expect("write");
    let strict_sch = vsp::jsonc::read_strict_json_typed::<RawLockfileDto>(&bad_schema_path)
        .expect_err("unknown field in strict JSON");
    assert_eq!(
        strict_sch.exit_code(),
        ExitCode::UsageOrConfig,
        "{strict_sch}"
    );
    assert!(
        strict_sch.to_string().contains("extensions.a.b"),
        "{strict_sch}"
    );
}

#[test]
fn unified_semver_empty_checks_and_resolved_preset_source_discriminant() {
    // Empty `vscodeVersion` in catalog/policy.jsonc rejected (exit 4).
    let mut snap = clone_embedded_map();
    let mut pol = strip_jsonc_to_value(&snap["catalog/policy.jsonc"]);
    pol["vscodeVersion"] = json!("");
    snap.insert(
        "catalog/policy.jsonc".to_string(),
        serde_json::to_vec(&pol).expect("ser"),
    );
    let err_pol =
        load_from_snapshot(PathBuf::from("<test>"), &snap).expect_err("empty vscodeVersion");
    assert_eq!(err_pol.exit_code(), ExitCode::UsageOrConfig, "{err_pol}");

    // Empty `version` in verified Tier 2 lock entry rejected (exit 4).
    let empty_t2 = json!({
        "version": 2,
        "extensions": {
            "a.b": { "tier": 2, "status": "verified", "version": "" }
        }
    });
    let err_t2 = parse_lockfile_manifest_bytes(empty_t2.to_string().as_bytes(), "vsp.lock.json")
        .expect_err("empty verified Tier 2 semver must fail");
    assert_eq!(err_t2.exit_code(), ExitCode::UsageOrConfig, "{err_t2}");

    // ResolvedPreset::source cleanly discriminates Canonical, LegacyAlias, and ImplicitToolchain.
    let schema = load_embedded_schema().expect("embedded schema");
    let canonical = resolve_preset_or_toolchain(&schema, "rust").expect("rust");
    assert_eq!(canonical.source, PresetResolutionSource::Canonical);
    assert!(!canonical.is_implicit_toolchain());
    assert_eq!(canonical.ux_hint(), None);
    assert_eq!(canonical.alias_source(), None);

    let alias = resolve_preset_or_toolchain(&schema, "ai-profile-crisp").expect("alias");
    assert_eq!(
        alias.source,
        PresetResolutionSource::LegacyAlias {
            alias: "ai-profile-crisp".to_string(),
            ux_hint: vsp::model::UxPreset::Crisp,
        }
    );
    assert_eq!(alias.ux_hint(), Some(vsp::model::UxPreset::Crisp));
    assert_eq!(alias.alias_source(), Some("ai-profile-crisp"));

    let implicit = resolve_preset_or_toolchain(&schema, "biome").expect("biome");
    assert_eq!(implicit.source, PresetResolutionSource::ImplicitToolchain);
    assert!(implicit.is_implicit_toolchain());
}

#[test]
fn policy_checks_recipe_overrides_directly_without_serde_to_value() {
    let mut catalog = load_embedded().expect("embedded");
    catalog
        .profiles
        .get_mut("rust")
        .expect("rust")
        .overrides
        .profile
        .insert("chat.tools.autoApprove".to_string(), json!(true));
    let report = validate_repository(&catalog);
    assert!(
        report.violations.iter().any(|v| {
            v.source == "preset:rust"
                && v.code == Some(ValidationCode::AutonomyPolicy)
                && v.message.contains("forbidden autonomy key")
        }),
        "expected autonomy violation on preset:rust overrides: {:#?}",
        report.violations
    );
}
