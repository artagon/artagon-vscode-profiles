//! Wave 2B (`w2-storage-vscode`) integration tests covering:
//! - `storage.json` typed DTO (`StorageJsonDto` / `StorageProfileEntryDto`) unknown-key
//!   round-trip preservation across reads and `ensure_storage_profile` writes,
//! - `ProfileName` delegation & exit-`5` safety refusal matrix,
//! - `ProfileLocationId` validation & duplicate-entry handling in `storage.json`,
//! - `now_rfc3339_utc` / `format_unix_secs_rfc3339` / `now_compact_utc` exact format parity,
//! - `ProfileProvenance` & `WorkspaceProvenance` forward-compatibility with extra future keys,
//! - `RuntimeSettings` XDG, store resolution, test hook, and timeout precedence.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::exit_codes::ExitCode;
use vsp::model::{AiMode, UxPreset};
use vsp::provenance::{
    format_unix_secs_rfc3339, now_compact_utc, now_rfc3339_utc, ProfileProvenance,
    WorkspaceProvenance,
};
use vsp::resolver::to_canonical_json_string;
use vsp::settings::RuntimeSettings;
use vsp::storage::{
    ensure_storage_profile, is_vscode_running_with_settings, StorageJsonDto,
    StorageProfileEntryDto, DEFAULT_LOCK_TIMEOUT,
};
use vsp::types::{ProfileLocationId, ProfileName, Rfc3339Timestamp};
use vsp::vscode::{
    code_command, default_vscode_user_dir_with_settings, find_storage_profile_location,
    list_storage_profiles, resolve_vscode_store_with_settings, validate_profile_name, VsCodeStore,
    DEFAULT_CODE_TIMEOUT_SECS, MAX_PROFILE_NAME_LEN,
};

fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// 1. StorageJsonDto & StorageProfileEntryDto: Unknown-Key Round-Trip Preservation
// ---------------------------------------------------------------------------

#[test]
fn storage_json_dto_preserves_arbitrary_top_level_and_entry_keys_on_round_trip() {
    let raw = json!({
        "telemetry.machineId": "0123456789abcdef0123456789abcdef",
        "theme": "vs-dark",
        "themeBackground": "#1e1e1e",
        "nullableVsCodeSetting": null,
        "numericFlag": 42,
        "boolFlag": true,
        "windowsState": {
            "lastActiveWindow": {
                "folder": "file:///Users/dev/project",
                "uiState": { "mode": 1, "x": 120, "y": 80 }
            },
            "openedWindows": []
        },
        "profileAssociations": {
            "workspaces": {
                "file:///Users/dev/project": "11223344"
            },
            "emptyWindows": {}
        },
        "userDataProfiles": [
            {
                "name": "existing-rust",
                "location": "11223344",
                "icon": "flame",
                "shortName": "RS",
                "useDefaultFlags": { "tasks": true, "globalState": false }
            },
            {
                "customMetadataOnly": { "version": 2 }
            }
        ]
    });

    let dto: StorageJsonDto =
        serde_json::from_value(raw.clone()).expect("StorageJsonDto must allow arbitrary keys");
    assert_eq!(dto.user_data_profiles.len(), 2);
    assert_eq!(dto.profile_names(), vec!["existing-rust"]);
    assert_eq!(dto.existing_locations(), vec!["11223344"]);
    assert_eq!(
        dto.user_data_profiles[0]
            .validated_location()
            .expect("valid location")
            .as_str(),
        "11223344"
    );

    let round_tripped = serde_json::to_value(&dto).expect("serialize StorageJsonDto");
    assert_eq!(
        round_tripped, raw,
        "all top-level and per-entry VS Code keys must round-trip losslessly"
    );
}

#[test]
fn storage_json_ensure_profile_preserves_unknown_keys_and_fast_path_skips_write() {
    let tmp = TempDir::new().expect("tmp");
    let user_dir = tmp.path().join("User");
    let gs_dir = user_dir.join("globalStorage");
    fs::create_dir_all(&gs_dir).expect("mkdir globalStorage");

    let storage_path = gs_dir.join("storage.json");
    let initial = json!({
        "telemetry.machineId": "deadbeef",
        "windowsState": {
            "lastActiveWindow": { "folder": "file:///tmp/workspace" }
        },
        "profileAssociations": {
            "workspaces": { "file:///tmp/workspace": "__default__profile__" }
        },
        "userDataProfiles": [
            {
                "name": "existing",
                "location": "aabbccdd",
                "icon": "beaker",
                "useDefaultFlags": { "keybindings": true }
            }
        ]
    });
    fs::write(
        &storage_path,
        serde_json::to_string_pretty(&initial).expect("ser"),
    )
    .expect("seed storage.json");

    // Fast path: existing profile leaves storage.json byte-identical.
    let bytes_before_fast = fs::read(&storage_path).expect("read before fast");
    let existing_out = ensure_storage_profile(&user_dir, "existing", false, Duration::from_secs(2))
        .expect("fast path must succeed without writing storage.json");
    assert!(!existing_out.created);
    assert_eq!(existing_out.location, "aabbccdd");
    assert_eq!(
        fs::read(&storage_path).expect("read after fast"),
        bytes_before_fast,
        "existing profile fast path must not touch storage.json"
    );

    // Mutating path: adding a new profile preserves every top-level and per-entry extra key.
    let created_out = ensure_storage_profile(&user_dir, "rust", true, Duration::from_secs(2))
        .expect("create new profile");
    assert!(created_out.created);
    assert!(
        ProfileLocationId::try_new(&created_out.location).is_ok(),
        "reserved location '{}' must be a valid ProfileLocationId",
        created_out.location
    );
    assert_ne!(created_out.location, "aabbccdd");
    assert!(created_out.profile_dir.is_dir());

    let updated: Value =
        serde_json::from_str(&fs::read_to_string(&storage_path).expect("read updated"))
            .expect("parse updated storage.json");
    assert_eq!(updated["telemetry.machineId"], "deadbeef");
    assert_eq!(
        updated["windowsState"]["lastActiveWindow"]["folder"],
        "file:///tmp/workspace"
    );
    assert_eq!(
        updated["profileAssociations"]["workspaces"]["file:///tmp/workspace"],
        "__default__profile__"
    );

    let profiles = updated["userDataProfiles"]
        .as_array()
        .expect("userDataProfiles array");
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["name"], "existing");
    assert_eq!(profiles[0]["location"], "aabbccdd");
    assert_eq!(profiles[0]["icon"], "beaker");
    assert_eq!(profiles[0]["useDefaultFlags"]["keybindings"], true);
    assert_eq!(profiles[1]["name"], "rust");
    assert_eq!(profiles[1]["location"], created_out.location);

    assert_eq!(
        list_storage_profiles(&user_dir).expect("list profiles"),
        vec!["existing", "rust"]
    );
    assert_eq!(
        find_storage_profile_location(&user_dir, "rust").expect("find rust"),
        Some(created_out.location)
    );
}

#[test]
fn storage_json_handles_absent_null_and_malformed_structures() {
    let tmp = TempDir::new().expect("tmp");
    let user_dir = tmp.path().join("User");
    let gs_dir = user_dir.join("globalStorage");
    fs::create_dir_all(&gs_dir).expect("mkdir");
    let storage_path = gs_dir.join("storage.json");

    // Absent storage.json returns empty list / None.
    assert_eq!(
        list_storage_profiles(&user_dir).expect("absent list"),
        Vec::<String>::new()
    );
    assert_eq!(
        find_storage_profile_location(&user_dir, "rust").expect("absent find"),
        None
    );

    // Absent `userDataProfiles` key succeeds and preserves unrelated keys when creating a profile.
    fs::write(&storage_path, r#"{"telemetry.machineId":"m1"}"#).expect("write");
    assert_eq!(
        list_storage_profiles(&user_dir).expect("no key list"),
        Vec::<String>::new()
    );
    let created =
        ensure_storage_profile(&user_dir, "go", true, Duration::from_secs(2)).expect("create");
    assert!(created.created);
    let parsed: Value =
        serde_json::from_str(&fs::read_to_string(&storage_path).expect("read")).expect("json");
    assert_eq!(parsed["telemetry.machineId"], "m1");
    assert_eq!(parsed["userDataProfiles"][0]["name"], "go");

    // Explicit `userDataProfiles: null` succeeds via DefaultOnNull.
    fs::write(
        &storage_path,
        r#"{"userDataProfiles":null,"extraKey":"kept"}"#,
    )
    .expect("write null");
    assert_eq!(
        list_storage_profiles(&user_dir).expect("null list"),
        Vec::<String>::new()
    );
    assert_eq!(
        find_storage_profile_location(&user_dir, "rust").expect("null find"),
        None
    );

    // Non-object root (`[]`) fails with Operational (exit 1).
    fs::write(&storage_path, "[]").expect("write array");
    let err_root = list_storage_profiles(&user_dir).expect_err("array root must fail");
    assert_eq!(err_root.exit_code(), ExitCode::Operational);

    // Non-array `userDataProfiles` fails with Operational (exit 1) and field path.
    fs::write(&storage_path, r#"{"userDataProfiles":"not-an-array"}"#).expect("write bad type");
    let err_field = list_storage_profiles(&user_dir).expect_err("bad field type must fail");
    assert_eq!(err_field.exit_code(), ExitCode::Operational);
    assert!(
        err_field.to_string().contains("userDataProfiles"),
        "expected serde_path_to_error field path, got: {err_field}"
    );
}

// ---------------------------------------------------------------------------
// 2. ProfileName Delegation & Exit-5 Safety Refusal Matrix
// ---------------------------------------------------------------------------

#[test]
fn profile_name_delegation_exit_5_matrix_and_hostile_storage_listing() {
    let exact_128 = "a".repeat(MAX_PROFILE_NAME_LEN);
    for ok in [
        "default",
        "rust",
        "My Profile",
        "java-spring",
        "a.b_c",
        exact_128.as_str(),
    ] {
        assert!(validate_profile_name(ok).is_ok(), "valid: {ok}");
        let pn = ProfileName::try_new(ok).expect("ProfileName valid");
        assert_eq!(pn.as_str(), ok);
    }

    let over_129 = "a".repeat(MAX_PROFILE_NAME_LEN + 1);
    let store = VsCodeStore {
        user_dir: PathBuf::from("/data/User"),
        data_root: Some(PathBuf::from("/data")),
    };
    for bad in [
        "",
        "-",
        "-p",
        "--install-extension=evil.backdoor",
        "a/b",
        "a\\b",
        "..",
        "a..b",
        "line\nbreak",
        "nul\0byte",
        "tab\tchar",
        "del\x7fchar",
        over_129.as_str(),
    ] {
        let v_err = validate_profile_name(bad).expect_err("must reject unsafe profile name");
        let t_err = ProfileName::try_new(bad).expect_err("ProfileName must reject");
        assert_eq!(v_err.exit_code(), ExitCode::SafetyRefusal, "{bad:?}");
        assert_eq!(t_err.exit_code(), ExitCode::SafetyRefusal, "{bad:?}");
        assert!(
            v_err.to_string().contains("unsafe VS Code profile name"),
            "{v_err}"
        );
        assert_eq!(
            v_err.to_string(),
            t_err.to_string(),
            "validate_profile_name must delegate exact message to ProfileName::try_new"
        );

        let cmd_err = code_command(Path::new("/bin/code"), &store, bad)
            .expect_err("code_command must refuse unsafe profile name");
        assert_eq!(cmd_err.exit_code(), ExitCode::SafetyRefusal, "{bad:?}");
    }

    // `list_storage_profiles` MUST preserve hostile raw names from storage.json so downstream
    // `--all` sweeps refuse them with exit 5 rather than collapsing to exit 1 during deser.
    let tmp = TempDir::new().expect("tmp");
    let user_dir = tmp.path().join("User");
    let gs_dir = user_dir.join("globalStorage");
    fs::create_dir_all(&gs_dir).expect("mkdir");
    fs::write(
        gs_dir.join("storage.json"),
        r#"{"userDataProfiles":[{"name":"--install-extension=evil.ext","location":"abcd1234"},{"name":"","location":"00001111"},{"name":"rust","location":"11112222"}]}"#,
    )
    .expect("write hostile storage.json");

    let listed = list_storage_profiles(&user_dir).expect("list must surface hostile names");
    assert_eq!(listed, vec!["--install-extension=evil.ext", "rust"]);
    assert_eq!(
        validate_profile_name(&listed[0])
            .expect_err("hostile name")
            .exit_code(),
        ExitCode::SafetyRefusal
    );
}

// ---------------------------------------------------------------------------
// 3. ProfileLocationId Validation & Duplicate Detection in storage.json
// ---------------------------------------------------------------------------

#[test]
fn profile_location_id_validation_and_duplicate_detection() {
    let tmp = TempDir::new().expect("tmp");
    let user_dir = tmp.path().join("User");
    let gs_dir = user_dir.join("globalStorage");
    fs::create_dir_all(&gs_dir).expect("mkdir");
    let storage_path = gs_dir.join("storage.json");

    // Valid location IDs (including negative hex hashes produced by VS Code).
    fs::write(
        &storage_path,
        json!({
            "userDataProfiles": [
                { "name": "alpha", "location": "abcd1234" },
                { "name": "beta", "location": "-5c290553" },
                { "name": "gamma", "location": "A_b-09" }
            ]
        })
        .to_string(),
    )
    .expect("write valid locations");

    for (name, expected_loc) in [
        ("alpha", "abcd1234"),
        ("beta", "-5c290553"),
        ("gamma", "A_b-09"),
    ] {
        assert_eq!(
            find_storage_profile_location(&user_dir, name)
                .expect("valid location lookup")
                .as_deref(),
            Some(expected_loc)
        );
    }

    // Invalid locations (empty, null, missing, path traversal, separators, spaces, dots, control).
    for bad_entry in [
        json!({ "name": "bad", "location": "" }),
        json!({ "name": "bad", "location": null }),
        json!({ "name": "bad" }),
        json!({ "name": "bad", "location": "../escape" }),
        json!({ "name": "bad", "location": "a/b" }),
        json!({ "name": "bad", "location": "a\\b" }),
        json!({ "name": "bad", "location": "has space" }),
        json!({ "name": "bad", "location": "has.dot" }),
        json!({ "name": "bad", "location": "line\n" }),
    ] {
        fs::write(
            &storage_path,
            json!({ "userDataProfiles": [bad_entry] }).to_string(),
        )
        .expect("write bad location");
        let err = find_storage_profile_location(&user_dir, "bad")
            .expect_err("invalid location must fail");
        assert_eq!(err.exit_code(), ExitCode::Operational);
        assert!(
            err.to_string().contains("invalid profile location"),
            "unexpected error: {err}"
        );
    }

    // Duplicate entries for the same profile name fail with Operational (exit 1).
    fs::write(
        &storage_path,
        json!({
            "userDataProfiles": [
                { "name": "dup", "location": "1111aaaa" },
                { "name": "dup", "location": "2222bbbb" }
            ]
        })
        .to_string(),
    )
    .expect("write duplicate");
    let dup_err = find_storage_profile_location(&user_dir, "dup").expect_err("duplicate must fail");
    assert_eq!(dup_err.exit_code(), ExitCode::Operational);
    assert!(
        dup_err
            .to_string()
            .contains("duplicate userDataProfiles entries"),
        "{dup_err}"
    );

    // Typed StorageProfileEntryDto::new constructs valid wire entries from validated newtypes.
    let pn = ProfileName::try_new("My Rust").expect("pn");
    let loc = ProfileLocationId::try_new("deadbeef").expect("loc");
    let entry = StorageProfileEntryDto::new(&pn, &loc);
    assert_eq!(entry.name.as_deref(), Some("My Rust"));
    assert_eq!(entry.location.as_deref(), Some("deadbeef"));
    assert!(entry.extra.is_empty());
    assert_eq!(entry.validated_location().expect("valid"), loc);
}

// ---------------------------------------------------------------------------
// 4. Timestamp Format Parity (now_rfc3339_utc, format_unix_secs_rfc3339, now_compact_utc)
// ---------------------------------------------------------------------------

#[test]
fn provenance_timestamps_exact_rfc3339_and_compact_format_parity() {
    // Current wall clock emits exact 20-byte `YYYY-MM-DDTHH:MM:SSZ` parseable by Rfc3339Timestamp.
    let now = now_rfc3339_utc();
    assert_eq!(now.len(), 20, "must be exact YYYY-MM-DDTHH:MM:SSZ: {now}");
    assert_eq!(&now[4..5], "-");
    assert_eq!(&now[7..8], "-");
    assert_eq!(&now[10..11], "T");
    assert_eq!(&now[13..14], ":");
    assert_eq!(&now[16..17], ":");
    assert!(now.ends_with('Z'));
    let parsed = Rfc3339Timestamp::parse(&now).expect("valid RFC 3339");
    assert_eq!(parsed.to_rfc3339_utc_secs(), now);

    // Known reference epochs including leap days (2000, 2024) and year 9999 boundary.
    for (epoch, expected) in [
        (0u64, "1970-01-01T00:00:00Z"),
        (951_782_400, "2000-02-29T00:00:00Z"),
        (1_700_000_000, "2023-11-14T22:13:20Z"),
        (1_709_164_800, "2024-02-29T00:00:00Z"),
        (1_795_801_721, "2026-11-27T17:48:41Z"),
        (253_402_300_799, "9999-12-31T23:59:59Z"),
    ] {
        assert_eq!(format_unix_secs_rfc3339(epoch), expected);
    }

    // Out-of-range u64 saturates gracefully without panicking.
    assert_eq!(format_unix_secs_rfc3339(u64::MAX), "9999-12-31T23:59:59Z");

    // Compact backup timestamps follow `YYYYMMDDTHHMMSSZ.<9-digit-nanos>.<seq>` and are unique.
    let c1 = now_compact_utc();
    let c2 = now_compact_utc();
    assert_ne!(c1, c2, "consecutive compact timestamps must be unique");
    let parts: Vec<&str> = c1.split('.').collect();
    assert_eq!(parts.len(), 3, "unexpected compact timestamp format: {c1}");
    assert_eq!(parts[0].len(), 16, "date part must be YYYYMMDDTHHMMSSZ");
    assert!(parts[0].ends_with('Z'));
    assert_eq!(&parts[0][8..9], "T");
    assert_eq!(parts[1].len(), 9, "nanos must be 9 zero-padded digits");
    assert!(parts[1].bytes().all(|b| b.is_ascii_digit()));
    assert!(parts[2].parse::<u64>().is_ok());
}

// ---------------------------------------------------------------------------
// 5. Provenance Forward-Compatibility (NEVER deny_unknown_fields)
// ---------------------------------------------------------------------------

#[test]
fn provenance_structs_are_forward_compatible_with_extra_future_json_keys() {
    // Future `vsp` version writes extra fields alongside sticky security provenance flags.
    // Older `vsp` MUST deserialize cleanly and never drop `unlockedBypass` or `managedSettingsKeys`!
    let future_profile_json = json!({
        "version": 1,
        "profile": "rust",
        "userDir": "/Users/dev/Library/Application Support/Code/User",
        "preset": "rust",
        "resolvedModules": ["core-editor", "rust"],
        "managedSettingsKeys": ["editor.fontSize", "rust-analyzer.check.command"],
        "managedExtensions": ["rust-lang.rust-analyzer"],
        "ux": "crisp",
        "aiMode": "full",
        "unlockedBypass": true,
        "publisherTrustBypass": true,
        "pinsFileOverride": true,
        "tier2Unpinned": ["some.tier2-ext"],
        "lastSyncAt": "2026-11-27T17:48:41Z",
        "futureSchemaField": "ignored-on-downgrade",
        "futureMetadata": { "digestAlgo": "sha512", "flags": [1, 2, 3] }
    });

    let profile_prov: ProfileProvenance = serde_json::from_value(future_profile_json)
        .expect("ProfileProvenance must tolerate unknown future JSON keys");
    assert_eq!(profile_prov.version, 1);
    assert_eq!(profile_prov.profile, "rust");
    assert_eq!(profile_prov.preset.as_deref(), Some("rust"));
    assert_eq!(profile_prov.ux, Some(UxPreset::Crisp));
    assert_eq!(profile_prov.ai_mode, Some(AiMode::Full));
    assert!(profile_prov.unlocked_bypass, "sticky unlockedBypass kept");
    assert!(
        profile_prov.publisher_trust_bypass,
        "sticky publisherTrustBypass kept"
    );
    assert!(
        profile_prov.pins_file_override,
        "sticky pinsFileOverride kept"
    );
    assert_eq!(
        profile_prov.managed_settings_keys,
        vec!["editor.fontSize", "rust-analyzer.check.command"]
    );
    assert_eq!(profile_prov.tier2_unpinned, vec!["some.tier2-ext"]);

    // Canonical serialization round-trips cleanly.
    let ser = to_canonical_json_string(&profile_prov).expect("canonical ser");
    let reparsed: ProfileProvenance = serde_json::from_str(&ser).expect("reparse");
    assert!(reparsed.unlocked_bypass);
    assert_eq!(
        reparsed.managed_settings_keys,
        profile_prov.managed_settings_keys
    );

    // Same forward-compatibility guarantee for WorkspaceProvenance.
    let future_workspace_json = json!({
        "version": 1,
        "workspace": "/Users/dev/project",
        "workspaceFingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "resolvedModules": ["core-editor", "rust"],
        "managedSettingsKeys": ["editor.formatOnSave"],
        "managedRecommendations": ["rust-lang.rust-analyzer"],
        "ux": "retina",
        "aiMode": "off",
        "lastSyncAt": "2026-11-27T17:48:41Z",
        "futureWorkspaceFeature": true,
        "nestedFuture": { "ok": 1 }
    });

    let ws_prov: WorkspaceProvenance = serde_json::from_value(future_workspace_json)
        .expect("WorkspaceProvenance must tolerate unknown future JSON keys");
    assert_eq!(ws_prov.version, 1);
    assert_eq!(ws_prov.workspace, "/Users/dev/project");
    assert_eq!(ws_prov.managed_settings_keys, vec!["editor.formatOnSave"]);
    assert_eq!(
        ws_prov.managed_recommendations,
        vec!["rust-lang.rust-analyzer"]
    );
    assert_eq!(ws_prov.ux, Some(UxPreset::Retina));
    assert_eq!(ws_prov.ai_mode, Some(AiMode::Off));
}

// ---------------------------------------------------------------------------
// 6. RuntimeSettings XDG, Timeout, VS Code Store & Test Hook Precedence
// ---------------------------------------------------------------------------

#[test]
fn runtime_settings_timeout_xdg_and_test_hook_precedence() {
    // Timeout precedence: VSP_CODE_TIMEOUT_SECS > VSP_CODE_TIMEOUT_MS > 120s.
    let secs_wins = RuntimeSettings::from_map(&env_map(&[
        ("VSP_CODE_TIMEOUT_SECS", " 30 "),
        ("VSP_CODE_TIMEOUT_MS", "500"),
    ]));
    assert_eq!(secs_wins.code_timeout, Duration::from_secs(30));

    let ms_fallback_on_bad_secs = RuntimeSettings::from_map(&env_map(&[
        ("VSP_CODE_TIMEOUT_SECS", "invalid"),
        ("VSP_CODE_TIMEOUT_MS", " 750 "),
    ]));
    assert_eq!(
        ms_fallback_on_bad_secs.code_timeout,
        Duration::from_millis(750)
    );

    let ms_fallback_on_zero_secs = RuntimeSettings::from_map(&env_map(&[
        ("VSP_CODE_TIMEOUT_SECS", "0"),
        ("VSP_CODE_TIMEOUT_MS", "250"),
    ]));
    assert_eq!(
        ms_fallback_on_zero_secs.code_timeout,
        Duration::from_millis(250)
    );

    let default_timeouts = RuntimeSettings::from_map(&env_map(&[
        ("VSP_CODE_TIMEOUT_SECS", "0"),
        ("VSP_CODE_TIMEOUT_MS", "bad"),
        ("VSP_LOCK_TIMEOUT_MS", "bad"),
    ]));
    assert_eq!(
        default_timeouts.code_timeout,
        Duration::from_secs(DEFAULT_CODE_TIMEOUT_SECS)
    );
    assert_eq!(default_timeouts.lock_timeout, DEFAULT_LOCK_TIMEOUT);

    // VSP_LOCK_TIMEOUT_MS accepts `0` and positive integers.
    let zero_lock = RuntimeSettings::from_map(&env_map(&[("VSP_LOCK_TIMEOUT_MS", "0")]));
    assert_eq!(zero_lock.lock_timeout, Duration::from_millis(0));
    let custom_lock = RuntimeSettings::from_map(&env_map(&[("VSP_LOCK_TIMEOUT_MS", " 2500 ")]));
    assert_eq!(custom_lock.lock_timeout, Duration::from_millis(2500));

    // XDG resolution across all 4 XDG vars with trailing-slash stripping and relative filtering.
    let abs_xdg = RuntimeSettings::from_map(&env_map(&[
        ("HOME", "/Users/alice"),
        ("XDG_CONFIG_HOME", "/srv/config///"),
        ("XDG_STATE_HOME", "/srv/state/"),
        ("XDG_CACHE_HOME", "/srv/cache/"),
        ("XDG_BIN_HOME", "/srv/bin///"),
    ]));
    assert_eq!(
        abs_xdg.effective_xdg_config_home(),
        PathBuf::from("/srv/config")
    );
    assert_eq!(
        abs_xdg.trusted_xdg_config_home(),
        Some(PathBuf::from("/srv/config"))
    );
    assert_eq!(
        abs_xdg.effective_xdg_state_home(),
        PathBuf::from("/srv/state")
    );
    assert_eq!(
        abs_xdg.effective_xdg_cache_home(),
        PathBuf::from("/srv/cache")
    );
    assert_eq!(abs_xdg.effective_xdg_bin_home(), PathBuf::from("/srv/bin"));

    let rel_xdg = RuntimeSettings::from_map(&env_map(&[
        ("HOME", "/Users/alice"),
        ("XDG_CONFIG_HOME", "relative/config"),
        ("XDG_STATE_HOME", "relative/state"),
        ("XDG_CACHE_HOME", "relative/cache"),
        ("XDG_BIN_HOME", "relative/bin"),
    ]));
    assert_eq!(
        rel_xdg.effective_xdg_config_home(),
        PathBuf::from("/Users/alice/.config")
    );
    assert_eq!(
        rel_xdg.trusted_xdg_config_home(),
        Some(PathBuf::from("/Users/alice/.config"))
    );
    assert_eq!(
        rel_xdg.effective_xdg_state_home(),
        PathBuf::from("/Users/alice/.local/state")
    );
    assert_eq!(
        rel_xdg.effective_xdg_cache_home(),
        PathBuf::from("/Users/alice/.cache")
    );
    assert_eq!(
        rel_xdg.effective_xdg_bin_home(),
        PathBuf::from("/Users/alice/.local/bin")
    );

    // Relative HOME makes trusted_xdg_config_home return None.
    let rel_home = RuntimeSettings::from_map(&env_map(&[("HOME", "rel/home")]));
    assert_eq!(rel_home.trusted_xdg_config_home(), None);

    // ARTAGON_VSCODE_TEST_RUNNING hook controls is_vscode_running_with_settings deterministically.
    let running_1 = RuntimeSettings::from_map(&env_map(&[("ARTAGON_VSCODE_TEST_RUNNING", "1")]));
    let running_0 = RuntimeSettings::from_map(&env_map(&[("ARTAGON_VSCODE_TEST_RUNNING", "0")]));
    assert!(is_vscode_running_with_settings(&running_1));
    assert!(!is_vscode_running_with_settings(&running_0));
}

#[test]
fn resolve_vscode_store_with_settings_covers_precedence_split_brain_and_symlinks() {
    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("vscode-data");
    let user_dir = data_dir.join("User");
    let alt_user = tmp.path().join("other-user");
    fs::create_dir_all(&user_dir).expect("mkdir user");
    fs::create_dir_all(&alt_user).expect("mkdir alt");

    // 1. CLI --vscode-data-dir overrides all env vars.
    let env_conflict = RuntimeSettings::from_map(&env_map(&[
        ("VSCODE_USER_DATA_DIR", "/should/not/be/used"),
        ("VSCODE_USER_DIR", "/also/ignored"),
    ]));
    let from_cli =
        resolve_vscode_store_with_settings(Some(&data_dir), true, &env_conflict).expect("cli wins");
    assert_eq!(from_cli.data_root.as_deref(), Some(data_dir.as_path()));
    assert_eq!(from_cli.user_dir, user_dir);

    // 2. VSCODE_USER_DATA_DIR alone derives <root>/User.
    let data_only = RuntimeSettings::from_map(&env_map(&[(
        "VSCODE_USER_DATA_DIR",
        &format!("{}/", data_dir.display()),
    )]));
    let st_data = resolve_vscode_store_with_settings(None, true, &data_only).expect("data only");
    assert_eq!(st_data.data_root.as_deref(), Some(data_dir.as_path()));
    assert_eq!(st_data.user_dir, user_dir);

    // 3. Matching VSCODE_USER_DATA_DIR + VSCODE_USER_DIR succeeds.
    let both_ok = RuntimeSettings::from_map(&env_map(&[
        ("VSCODE_USER_DATA_DIR", &data_dir.display().to_string()),
        ("VSCODE_USER_DIR", &format!("{}/", user_dir.display())),
    ]));
    let st_both = resolve_vscode_store_with_settings(None, true, &both_ok).expect("both match");
    assert_eq!(st_both.data_root.as_deref(), Some(data_dir.as_path()));
    assert_eq!(st_both.user_dir, user_dir);

    // 4. Disagreeing VSCODE_USER_DATA_DIR + VSCODE_USER_DIR exits 4.
    let split_brain = RuntimeSettings::from_map(&env_map(&[
        ("VSCODE_USER_DATA_DIR", &data_dir.display().to_string()),
        ("VSCODE_USER_DIR", &alt_user.display().to_string()),
    ]));
    let err_split =
        resolve_vscode_store_with_settings(None, false, &split_brain).expect_err("split brain");
    assert_eq!(err_split.exit_code(), ExitCode::UsageOrConfig);
    assert!(err_split.to_string().contains("disagrees"));

    // 5. VSCODE_USER_DIR ending in /User infers data_root.
    let user_ending_ok = RuntimeSettings::from_map(&env_map(&[(
        "VSCODE_USER_DIR",
        &format!("{}/", user_dir.display()),
    )]));
    let st_inferred =
        resolve_vscode_store_with_settings(None, true, &user_ending_ok).expect("infer data_root");
    assert_eq!(st_inferred.data_root.as_deref(), Some(data_dir.as_path()));
    assert_eq!(st_inferred.user_dir, user_dir);

    // 6. VSCODE_USER_DIR NOT ending in /User: allowed when !require_data_root, exit 4 when required.
    let user_no_suffix = RuntimeSettings::from_map(&env_map(&[(
        "VSCODE_USER_DIR",
        &alt_user.display().to_string(),
    )]));
    let st_relaxed =
        resolve_vscode_store_with_settings(None, false, &user_no_suffix).expect("relaxed");
    assert_eq!(st_relaxed.user_dir, alt_user);
    assert_eq!(st_relaxed.data_root, None);
    let err_req = resolve_vscode_store_with_settings(None, true, &user_no_suffix)
        .expect_err("require_data_root must reject non-/User");
    assert_eq!(err_req.exit_code(), ExitCode::UsageOrConfig);

    // 7. OS default fallback uses HOME / XDG_CONFIG_HOME from RuntimeSettings.
    let os_defaults = RuntimeSettings::from_map(&env_map(&[
        ("HOME", "/Users/tester"),
        ("XDG_CONFIG_HOME", "/etc/xdg-test"),
    ]));
    let st_default =
        resolve_vscode_store_with_settings(None, false, &os_defaults).expect("default store");
    assert_eq!(st_default.data_root, None);
    assert_eq!(
        st_default.user_dir,
        default_vscode_user_dir_with_settings(&os_defaults)
    );
    if cfg!(target_os = "macos") {
        assert_eq!(
            st_default.user_dir,
            PathBuf::from("/Users/tester/Library/Application Support/Code/User")
        );
    } else {
        assert_eq!(
            st_default.user_dir,
            PathBuf::from("/etc/xdg-test/Code/User")
        );
    }

    // 8. Symlink escape out of data_root refuses with exit 5.
    #[cfg(unix)]
    {
        let escape_root = tmp.path().join("escape-data");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&escape_root).expect("mkdir escape_root");
        fs::create_dir_all(&outside).expect("mkdir outside");
        std::os::unix::fs::symlink(&outside, escape_root.join("User")).expect("symlink");

        let err_escape = resolve_vscode_store_with_settings(
            Some(&escape_root),
            true,
            &RuntimeSettings::default(),
        )
        .expect_err("symlink escape must fail with exit 5");
        assert_eq!(err_escape.exit_code(), ExitCode::SafetyRefusal);
    }
}
