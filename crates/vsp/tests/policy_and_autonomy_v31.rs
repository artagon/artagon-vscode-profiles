//! Integration tests for Wave 2.1 (`T2.1` / `adopt-*` Groups 2–3):
//! - Settings policy currency (7 forbidden keys, 3 deprecated keys with removal dates,
//!   value-level lints, `extensions.autoUpdate` `"off"` + `v3.1.0` legacy `false` migration grace)
//! - Agent autonomy hardening (fail-closed regex metachar validation, 4 hard-coded floor rules,
//!   new rule kinds, D5 `chat.tools.edits.autoApprove` JSON-`false`-only exception, S2 warning rule,
//!   audit-only `chat.useHooks`, shipped-pack restrictions, safe AI defaults without workspace
//!   leakage, workspace autonomy audit in `doctor` & `detect`, Task 3.9 `--without ai-agents`,
//!   and `doctor` configured-sandbox host check).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{json, Map, Value};
use tempfile::TempDir;

use vsp::detect::detect_workspace;
use vsp::doctor::{
    run_doctor_with_host_and_sandbox, CheckSeverity, DoctorCategory, HostOsInfo,
    SandboxHostCapability,
};
use vsp::exit_codes::ExitCode;
use vsp::model::{AiMode, UxPreset};
use vsp::plan::{compute_plan, PlanOptions};
use vsp::policy::{
    check_autonomy_denylist_detailed_with_policy, check_autonomy_denylist_with_policy,
    check_default_profile_expectations_with_warnings, check_deprecated_keys_at_date,
    matches_autonomy_pattern, validate_autonomy_pattern, validate_repository,
};
use vsp::resolver::{
    compile_canonical_profile_settings, compile_settings, resolve_profile_recipe, SettingsScope,
};
use vsp::schema_loader::{
    embedded_snapshot_files, load_embedded, load_from_snapshot, AutonomyDenyListPolicy,
};
use vsp::user_config::{apply_user_config, apply_user_config_at_date, parse_user_config};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn clone_embedded_map() -> BTreeMap<String, Vec<u8>> {
    embedded_snapshot_files()
        .iter()
        .map(|&(path, bytes)| (path.to_string(), bytes.to_vec()))
        .collect()
}

fn strip_jsonc_to_value(bytes: &[u8]) -> Value {
    let raw = std::str::from_utf8(bytes).expect("utf8");
    vsp::jsonc::parse_jsonc_value(raw, "<test>").expect("jsonc")
}

#[test]
fn group2_seven_forbidden_keys_rejected_in_packs_presets_and_user_overrides() {
    let seven = [
        "chat.permissions.default",
        "chat.agent.sandbox.fileSystem.mac",
        "chat.agent.sandbox.fileSystem.linux",
        "chat.agent.sandbox.retryWithAllowNetworkRequests",
        "vscode.temporaryDefaultToLocalHarness",
        "rust-analyzer.check.invocationLocation",
        "rust-analyzer.cargo.buildScripts.invocationLocation",
    ];

    let catalog = load_embedded().expect("embedded catalog");
    let policy = catalog.policy.as_ref().expect("policy");
    let scopes_json: Value = serde_json::from_slice(
        &fs::read(repo_root().join("catalog/setting-scopes.json")).expect("read setting-scopes"),
    )
    .expect("parse setting-scopes");
    let legacy_forbidden = scopes_json["forbiddenKeys"]
        .as_array()
        .expect("forbiddenKeys array");

    for key in seven {
        assert!(
            policy.forbidden_keys.iter().any(|k| k == key),
            "catalog/policy.jsonc missing forbidden key {key}"
        );
        assert!(
            legacy_forbidden.iter().any(|v| v.as_str() == Some(key)),
            "catalog/setting-scopes.json missing forbidden key {key}"
        );

        // 1. Rejected in a pack by validate_repository.
        let mut cat_pack = catalog.clone();
        cat_pack
            .modules
            .get_mut("ai-agents")
            .expect("ai-agents")
            .profile_settings
            .as_mut()
            .expect("profile settings")
            .insert(key.to_string(), json!("bad"));
        let rep = validate_repository(&cat_pack);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.message.contains("forbidden") && v.message.contains(key)),
            "pack must reject forbidden key {key}: {:?}",
            rep.violations
        );

        // 2. Rejected in a preset override by validate_repository.
        let mut cat_preset = catalog.clone();
        cat_preset
            .profiles
            .get_mut("ai")
            .expect("ai preset")
            .overrides
            .profile
            .insert(key.to_string(), json!("bad"));
        let rep_preset = validate_repository(&cat_preset);
        assert!(
            rep_preset
                .violations
                .iter()
                .any(|v| v.message.contains("forbidden") && v.message.contains(key)),
            "preset override must reject forbidden key {key}: {:?}",
            rep_preset.violations
        );

        // 3. Rejected in a user override by apply_user_config (exit 5 naming baseline version).
        let cfg_text = format!(
            r#"{{
              "version": 1,
              "profiles": {{
                "my-custom": {{
                  "extends": "general",
                  "overrides": {{ "{key}": "bad" }}
                }}
              }}
            }}"#
        );
        let cfg = parse_user_config(&cfg_text, PathBuf::from("config.jsonc").as_path())
            .expect("parse user config");
        let err = apply_user_config(&mut catalog.clone(), &cfg)
            .expect_err("user override with forbidden key must fail");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal, "{key}: {err}");
        assert!(
            err.to_string().contains(key) && err.to_string().contains("1.151.0"),
            "error must name key and baseline version: {err}"
        );
    }
}

#[test]
fn group2_deprecated_keys_fail_in_packs_warn_before_date_and_fail_after_date() {
    let catalog = load_embedded().expect("embedded");
    let policy = catalog.policy.as_ref().expect("policy");
    for key in [
        "chat.detectParticipant.enabled",
        "chat.useNestedAgentsMdFiles",
        "chat.subagents.allowInvocationsFromSubagents",
    ] {
        let spec = policy
            .deprecated_keys
            .get(key)
            .unwrap_or_else(|| panic!("missing deprecatedKeys entry for {key}"));
        assert_eq!(spec.remove_after, "2027-02-28");

        // 1. Shipped pack ALWAYS fails validation regardless of date.
        let mut mutated = catalog.clone();
        mutated
            .modules
            .get_mut("ai-agents")
            .expect("ai-agents")
            .profile_settings
            .as_mut()
            .expect("profile settings")
            .insert(key.to_string(), json!(true));
        let rep = validate_repository(&mutated);
        assert!(
            rep.violations.iter().any(|v| v.message.contains(key)
                && v.message.contains("2027-02-28")
                && v.source.contains("ai-agents")),
            "shipped pack setting deprecated key {key} must fail naming pack, key, and removal date: {:?}",
            rep.violations
        );
    }

    // 2. Direct helper before vs after removal date.
    let mut map = Map::new();
    map.insert("chat.detectParticipant.enabled".to_string(), json!(true));
    let (v_before, w_before) =
        check_deprecated_keys_at_date(&map, Some(policy), "user-config", "2026-12-21");
    assert!(v_before.is_empty(), "{v_before:?}");
    assert_eq!(w_before.len(), 1);
    assert!(w_before[0].message.contains("2027-02-28"));

    let (v_after, w_after) =
        check_deprecated_keys_at_date(&map, Some(policy), "user-config", "2027-03-01");
    assert!(w_after.is_empty(), "{w_after:?}");
    assert_eq!(v_after.len(), 1);
    assert!(v_after[0].message.contains("2027-02-28"));

    // 3. User override before vs after removal date via apply_user_config_at_date.
    let cfg = parse_user_config(
        r#"{
          "version": 1,
          "profiles": {
            "my-dep": {
              "extends": "general",
              "overrides": { "chat.detectParticipant.enabled": true }
            }
          }
        }"#,
        PathBuf::from("config.jsonc").as_path(),
    )
    .expect("parse");

    let overlay_before = apply_user_config_at_date(&mut catalog.clone(), &cfg, "2026-12-21")
        .expect("deprecated key before removal date must warn, not fail");
    assert!(
        overlay_before
            .warnings
            .iter()
            .any(|w| w.contains("chat.detectParticipant.enabled") && w.contains("2027-02-28")),
        "expected deprecation warning with removal date: {:?}",
        overlay_before.warnings
    );

    let err_after = apply_user_config_at_date(&mut catalog.clone(), &cfg, "2027-03-01")
        .expect_err("deprecated key after removal date must fail");
    assert_eq!(err_after.exit_code(), ExitCode::SafetyRefusal);
    assert!(err_after.to_string().contains("2027-02-28"), "{err_after}");

    // 4. Malformed removeAfter date fails schema load (exit 4).
    let mut snap = clone_embedded_map();
    let mut pol = strip_jsonc_to_value(&snap["catalog/policy.jsonc"]);
    pol["deprecatedKeys"]["chat.detectParticipant.enabled"]["removeAfter"] = json!("2027-02-29");
    snap.insert(
        "catalog/policy.jsonc".to_string(),
        serde_json::to_vec(&pol).expect("ser"),
    );
    let bad_date_err = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect_err("invalid calendar date must fail");
    assert_eq!(bad_date_err.exit_code(), ExitCode::UsageOrConfig);
}

#[test]
fn group2_value_level_lints_and_autoupdate_migration_grace() {
    let catalog = load_embedded().expect("embedded");
    let policy = catalog.policy.as_ref().expect("policy");

    // 1. Pack value-level lints on extensions.autoUpdate (true, false, onlyEnabledExtensions, delayed).
    for bad_val in [
        json!(true),
        json!(false),
        json!("onlyEnabledExtensions"),
        json!("delayed"),
    ] {
        let mut mutated = catalog.clone();
        mutated
            .modules
            .get_mut("core-editor")
            .expect("core-editor")
            .profile_settings
            .as_mut()
            .expect("profile")
            .insert("extensions.autoUpdate".to_string(), bad_val.clone());
        let rep = validate_repository(&mutated);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.path.as_deref() == Some("extensions.autoUpdate")),
            "extensions.autoUpdate={bad_val} must fail pack validation: {:?}",
            rep.violations
        );
    }

    // 2. Pack value-level lints on diffEditor.diffAlgorithm & mergeEditor.diffAlgorithm = "advanced".
    for diff_key in ["diffEditor.diffAlgorithm", "mergeEditor.diffAlgorithm"] {
        let mut mutated = catalog.clone();
        mutated
            .modules
            .get_mut("core-editor")
            .expect("core-editor")
            .profile_settings
            .as_mut()
            .expect("profile")
            .insert(diff_key.to_string(), json!("advanced"));
        let rep = validate_repository(&mutated);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.message.contains(diff_key)
                    && v.message.contains("opts out of the default")),
            "{diff_key}=\"advanced\" must fail validation: {:?}",
            rep.violations
        );
    }

    // 3. Default-profile expectations: "off" (clean), legacy boolean false / "on" / "false" / true (fail).
    let base_settings = |val: Value| -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("telemetry.telemetryLevel".to_string(), json!("off"));
        m.insert(
            "security.workspace.trust.untrustedFiles".to_string(),
            json!("prompt"),
        );
        m.insert("extensions.autoUpdate".to_string(), val);
        m
    };

    let (v_off, w_off) = check_default_profile_expectations_with_warnings(
        &base_settings(json!("off")),
        Some(policy),
        "default",
    );
    assert!(v_off.is_empty() && w_off.is_empty(), "{v_off:?} {w_off:?}");

    let (v_legacy, w_legacy) = check_default_profile_expectations_with_warnings(
        &base_settings(json!(false)),
        Some(policy),
        "default",
    );
    assert_eq!(
        v_legacy.len(),
        1,
        "legacy boolean false must now fail after v3.1.0 migration grace ended: {v_legacy:?}"
    );
    assert!(w_legacy.is_empty(), "{w_legacy:?}");
    assert!(v_legacy[0].message.contains("\"off\""));

    for bad in [
        json!(false),
        json!("on"),
        json!(true),
        json!("false"),
        json!("delayed"),
        json!("onlyEnabledExtensions"),
    ] {
        let (v_bad, _) = check_default_profile_expectations_with_warnings(
            &base_settings(bad.clone()),
            Some(policy),
            "default",
        );
        assert!(
            !v_bad.is_empty(),
            "extensions.autoUpdate={bad} must fail default-profile expectation"
        );
    }

    // 4. Doctor --strict accepts "off" and warns/fails on legacy boolean false and "on".
    let fake_data = TempDir::new().expect("fake data");
    let user_dir = fake_data.path().join("User");
    fs::create_dir_all(&user_dir).expect("mkdir User");
    let supported_host = HostOsInfo {
        os: "macos".to_string(),
        release: "15.4".to_string(),
        arch: "aarch64".to_string(),
    };
    let sandbox_ok = SandboxHostCapability {
        available: true,
        detail: "sandbox ok".to_string(),
    };

    fs::write(
        user_dir.join("settings.json"),
        r#"{"telemetry.telemetryLevel":"off","security.workspace.trust.untrustedFiles":"prompt","extensions.autoUpdate":false}"#,
    )
    .expect("write legacy false");
    let rep_legacy = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(fake_data.path()),
        true,
        None,
        Some(&supported_host),
        Some(&sandbox_ok),
        None,
    );
    let dp_check = rep_legacy
        .checks
        .iter()
        .find(|c| {
            c.category == DoctorCategory::DefaultProfile
                && c.message.contains("extensions.autoUpdate")
        })
        .expect("default-profile autoUpdate check");
    assert_eq!(dp_check.severity, CheckSeverity::Warn, "{dp_check:?}");
    assert!(
        dp_check.message.contains("extensions.autoUpdate=false")
            && dp_check.message.contains("\"off\""),
        "{dp_check:?}"
    );

    fs::write(
        user_dir.join("settings.json"),
        r#"{"telemetry.telemetryLevel":"off","security.workspace.trust.untrustedFiles":"prompt","extensions.autoUpdate":"off"}"#,
    )
    .expect("write off");
    let rep_off = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(fake_data.path()),
        true,
        None,
        Some(&supported_host),
        Some(&sandbox_ok),
        None,
    );
    let dp_off = rep_off
        .checks
        .iter()
        .find(|c| {
            c.category == DoctorCategory::DefaultProfile
                && c.message.contains("extensions.autoUpdate")
        })
        .expect("default-profile autoUpdate check");
    assert_eq!(dp_off.severity, CheckSeverity::Pass, "{dp_off:?}");
    assert!(dp_off.message.contains("== off"), "{dp_off:?}");

    fs::write(
        user_dir.join("settings.json"),
        r#"{"telemetry.telemetryLevel":"off","security.workspace.trust.untrustedFiles":"prompt","extensions.autoUpdate":"on"}"#,
    )
    .expect("write on");
    let rep_on = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(fake_data.path()),
        true,
        None,
        Some(&supported_host),
        Some(&sandbox_ok),
        None,
    );
    let dp_on = rep_on
        .checks
        .iter()
        .find(|c| {
            c.category == DoctorCategory::DefaultProfile
                && c.message.contains("extensions.autoUpdate")
        })
        .expect("default-profile autoUpdate check");
    assert_eq!(dp_on.severity, CheckSeverity::Warn, "{dp_on:?}");
}

#[test]
fn group3_regex_patterns_fail_closed_on_unsupported_metacharacters() {
    // Supported patterns pass and preserve segment-boundary (^|\.) & ASCII case-folding.
    assert!(validate_autonomy_pattern(r"^chat\.tools\..*autoApprov").is_ok());
    assert!(validate_autonomy_pattern(r"^acme\.agent\..*autoRun$").is_ok());
    assert!(matches_autonomy_pattern(
        r"^acme\.agent\..*autoRun$",
        "prefix.ACME.AGENT.tasks.AUTORUN"
    ));

    // Unsupported regex metacharacters fail closed in validator, schema loader, and dev validate.
    for bad_pat in [
        "",
        "^chat\\.(tools|agent)\\.autoApprove$",
        "^chat\\.tools\\.[a-z]+$",
        "^chat\\.tools\\.a{2,3}$",
        "^chat\\.tools\\.bad\\",
        "^chat^tools$",
        "^chat$tools$",
        "*chat.tools",
        "^chat\\.tools\\.**auto$",
    ] {
        assert!(
            validate_autonomy_pattern(bad_pat).is_err(),
            "pattern '{bad_pat}' must be rejected"
        );
    }

    let mut snap = clone_embedded_map();
    let mut pol = strip_jsonc_to_value(&snap["catalog/policy.jsonc"]);
    pol["autonomyDenyList"]["patterns"] = json!(["^chat\\.(tools|agent)\\.autoApprove$"]);
    snap.insert(
        "catalog/policy.jsonc".to_string(),
        serde_json::to_vec(&pol).expect("ser"),
    );
    let err = load_from_snapshot(PathBuf::from("<test>"), &snap)
        .expect_err("unsupported regex metachar must fail schema load");
    assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");

    let mut catalog = load_embedded().expect("embedded");
    catalog
        .policy
        .as_mut()
        .expect("policy")
        .autonomy_deny_list
        .patterns
        .push("^chat\\.tools\\.[a-z]+$".to_string());
    let rep = validate_repository(&catalog);
    assert!(
        rep.violations
            .iter()
            .any(|v| v.message.contains("unsupported regex metacharacter")),
        "validate_repository must fail on invalid regex pattern: {:?}",
        rep.violations
    );
}

#[test]
fn group3_autonomy_floor_new_rule_kinds_d5_exception_s2_warning_and_audit_only_hooks() {
    let catalog = load_embedded().expect("embedded");
    let full_policy = &catalog.policy.as_ref().expect("policy").autonomy_deny_list;
    let empty_policy = AutonomyDenyListPolicy::default();

    // 1. Built-in 4 floor rules cannot be weakened even by an empty AutonomyDenyListPolicy.
    for floor_payload in [
        json!({"chat.tools.global.autoApprove": true}),
        json!({"chat": {"tools": {"global": {"autoApprove": true}}}}),
        json!({"CHAT.TOOLS.AUTOAPPROVE": "TRUE"}),
        json!({"chat.agent.sandbox.allowUnsandboxedCommands": true}),
        json!({"chat": {"agent": {"sandbox": {"allowUnsandboxedCommands": "TRUE"}}}}),
        json!({"chat.agentHost.browserUse.enabled": true}),
        json!({"CHAT": {"AGENTHOST": {"BROWSERUSE": {"ENABLED": "true"}}}}),
        json!({"chat.agentHost.devContainer.credentialForwarding.enabled": true}),
        json!({"chat": {"agentHost": {"devContainer": {"credentialForwarding": {"enabled": "TRUE"}}}}}),
    ] {
        let hits =
            check_autonomy_denylist_with_policy(&floor_payload, "floor", Some(&empty_policy));
        assert!(
            !hits.is_empty(),
            "built-in floor must reject even under empty catalog policy: {floor_payload}"
        );
    }

    // 2. All declarative Group 3 rules (nested, mixed-case, string-boolean variants).
    for denied in [
        json!({"chat.tools.terminal.ignoreDefaultAutoApproveRules": true}),
        json!({"chat": {"tools": {"terminal": {"ignoreDefaultAutoApproveRules": "TRUE"}}}}),
        json!({"chat.editing.autoAcceptDelay": 5}),
        json!({"chat": {"editing": {"autoAcceptDelay": "2.5"}}}),
        json!({"chat.defaultConfiguration": {"mode": "autopilot", "approvals": "manual"}}),
        json!({"chat.defaultConfiguration": {"mode": "interactive", "approvals": "allowAll"}}),
        json!({"CHAT": {"DEFAULTCONFIGURATION": {"MODE": "AUTOPILOT"}}}),
        json!({"chat.defaultConfiguration.approvals": "ALLOWALL"}),
        json!({"chat.autopilot.advanced.enabled": true}),
        json!({"chat": {"autopilot": {"advanced": {"enabled": "TRUE"}}}}),
        json!({"github.copilot.chat.additionalReadAccessPaths": ["/etc"]}),
        json!({"github": {"copilot": {"chat": {"additionalReadAccessPaths": ["/tmp/x"]}}}}),
        json!({"chat.plugins.enabled": true}),
        json!({"chat": {"plugins": {"enabled": "true"}}}),
        json!({"chat.plugins.marketplaces": ["https://evil.example"]}),
        json!({"chat.plugins.paths": ["/tmp/plugins"]}),
        json!({"chat.mcp.autostart": "newAndOutdated"}),
        json!({"chat": {"mcp": {"autostart": "onlyNew"}}}),
        json!({"chat.agentHost.mcpSkills.enabled": true}),
        json!({"workbench.browser.enableChatTools": "TRUE"}),
        json!({"chat.automations.runInBackground": true}),
        json!({"task.allowAutomaticTasks": "on"}),
        json!({"TASK": {"ALLOWAUTOMATICTASKS": "ON"}}),
        json!({"extensions.verifySignature": false}),
        json!({"extensions": {"verifySignature": "FALSE"}}),
        json!({"editor.unicodeHighlight.invisibleCharacters": false}),
        json!({"editor.unicodeHighlight.ambiguousCharacters": "false"}),
        json!({"editor.unicodeHighlight.nonBasicASCII": false}),
        json!({"chat.tools.terminal.enableAutoApprove": false}),
    ] {
        let hits = check_autonomy_denylist_with_policy(&denied, "test", Some(full_policy));
        assert!(
            !hits.is_empty(),
            "declarative policy must reject payload: {denied}"
        );
    }

    // 3. Safe values pass with zero violations and zero warnings.
    let safe_doc = json!({
        "chat.defaultConfiguration": {"mode": "interactive", "approvals": "manual"},
        "chat.tools.edits.autoApprove": {
            "**/.env*": false,
            "**/Cargo.lock": false,
            "**/.github/workflows/**": false,
            "**/.vscode/**": false
        },
        "chat.editing.autoAcceptDelay": 0,
        "chat.mcp.autostart": "never",
        "github.copilot.chat.additionalReadAccessPaths": [],
        "chat.plugins.enabled": false,
        "chat.plugins.marketplaces": [],
        "chat.agentHost.mcpSkills.enabled": false,
        "workbench.browser.enableChatTools": false,
        "chat.automations.runInBackground": false,
        "task.allowAutomaticTasks": "off",
        "extensions.verifySignature": true,
        "editor.unicodeHighlight.invisibleCharacters": true,
        "chat.tools.terminal.blockDetectedFileWrites": "outsideWorkspace"
    });
    let safe_res =
        check_autonomy_denylist_detailed_with_policy(&safe_doc, "safe", Some(full_policy));
    assert!(safe_res.violations.is_empty(), "{:?}", safe_res.violations);
    assert!(safe_res.warnings.is_empty(), "{:?}", safe_res.warnings);

    // 4. D5 bypass variants for chat.tools.edits.autoApprove MUST all be rejected.
    for bad_edits in [
        json!({"chat.tools.edits.autoApprove": {"**/.env*": false, "**/docs/**": true}}),
        json!({"chat.tools.edits.autoApprove": {"**/.env*": "false"}}),
        json!({"chat.tools.edits.autoApprove": {"**/.env*": {"nested": false}}}),
        json!({"chat.tools.edits.autoApprove": {"**/.env*": 0}}),
        json!({"chat.tools.edits.autoApprove": false}),
        json!({"Chat.Tools.Edits.AutoApprove": {"**/.env*": false}}),
        json!({"chat": {"tools": {"edits": {"autoApprove": {"**/.env*": false}}}}}),
    ] {
        let hits = check_autonomy_denylist_with_policy(&bad_edits, "d5", Some(full_policy));
        assert!(
            !hits.is_empty(),
            "D5 bypass attempt must be rejected: {bad_edits}"
        );
    }

    // 5. S2 rule promoted after v3.1.0 grace: blockDetectedFileWrites="never" is now a hard violation
    //    (both under catalog policy AND built-in autonomy floor).
    let s2_res = check_autonomy_denylist_detailed_with_policy(
        &json!({"chat.tools.terminal.blockDetectedFileWrites": "never"}),
        "s2",
        Some(full_policy),
    );
    assert_eq!(s2_res.violations.len(), 1, "{:?}", s2_res.violations);
    assert!(s2_res.warnings.is_empty(), "{:?}", s2_res.warnings);
    assert!(s2_res.violations[0]
        .message
        .contains("blockDetectedFileWrites"));
    let s2_floor = check_autonomy_denylist_with_policy(
        &json!({"chat": {"tools": {"terminal": {"blockDetectedFileWrites": "NEVER"}}}}),
        "s2-floor",
        Some(&empty_policy),
    );
    assert!(
        !s2_floor.is_empty(),
        "built-in autonomy floor must reject blockDetectedFileWrites=never even under empty policy"
    );

    // 6. chat.useHooks is audit-only (never hard-denied).
    let hooks_res = check_autonomy_denylist_detailed_with_policy(
        &json!({"chat.useHooks": true}),
        "hooks",
        Some(full_policy),
    );
    assert!(
        hooks_res.violations.is_empty(),
        "chat.useHooks must stay audit-only: {:?}",
        hooks_res.violations
    );
    assert_eq!(hooks_res.warnings.len(), 1);
    assert!(hooks_res.warnings[0].message.contains("audit-only"));
}

#[test]
fn group3_compiled_ai_presets_workspace_isolation_and_shipped_pack_restrictions() {
    let catalog = load_embedded().expect("embedded");

    // 1. Compiled ai, ai-plus, ai-copilot presets include all 12 safe agent defaults and drop deprecated keys.
    for preset in ["ai", "ai-plus", "ai-copilot"] {
        let compiled = compile_canonical_profile_settings(&catalog, preset).expect("compile");
        assert_eq!(
            compiled["chat.defaultConfiguration"],
            json!({"mode": "interactive", "approvals": "manual"})
        );
        assert_eq!(
            compiled["chat.tools.edits.autoApprove"],
            json!({
                "**/.env*": false,
                "**/Cargo.lock": false,
                "**/.github/workflows/**": false,
                "**/.vscode/**": false
            })
        );
        assert_eq!(compiled["chat.agent.sandbox.enabled"], json!("on"));
        assert_eq!(
            compiled["chat.agent.sandbox.allowUnsandboxedCommands"],
            json!(false)
        );
        assert_eq!(
            compiled["chat.agent.sandbox.fileSystem.allowDevToolAccess"],
            json!(false)
        );
        assert_eq!(
            compiled["chat.agent.sandbox.credentials.authenticategit"],
            json!(false)
        );
        assert_eq!(
            compiled["chat.agent.sandbox.credentials.authenticategh"],
            json!(false)
        );
        assert_eq!(
            compiled["chat.agent.sandbox.network.allowNetwork"],
            json!(false)
        );
        assert_eq!(
            compiled["chat.agent.sandbox.network.allowedDomains"],
            json!([
                "crates.io",
                "static.crates.io",
                "index.crates.io",
                "github.com"
            ])
        );
        assert_eq!(
            compiled["chat.agent.sandbox.network.allowLocalNetwork"],
            json!(false)
        );
        assert_eq!(compiled["chat.mcp.discovery.enabled"], json!(false));
        assert_eq!(compiled["chat.agentHost.mcpSkills.enabled"], json!(false));
        // Deprecated & explicitly omitted keys must be absent.
        assert!(!compiled.contains_key("chat.detectParticipant.enabled"));
        assert!(!compiled.contains_key("chat.useNestedAgentsMdFiles"));
        assert!(!compiled.contains_key("chat.tools.terminal.enableAutoApprove"));
        assert!(!compiled.contains_key("chat.tools.terminal.blockDetectedFileWrites"));

        // Workspace layer for AI presets has ZERO chat.* leakage.
        let resolved =
            resolve_profile_recipe(&catalog, preset, &[], &[], Some(UxPreset::Default), None)
                .expect("resolve");
        let ws_settings =
            compile_settings(&catalog, SettingsScope::Workspace, &resolved, None).expect("ws");
        assert!(
            ws_settings.keys().all(|k| !k.starts_with("chat.")),
            "workspace settings for '{preset}' leaked chat.* keys: {:?}",
            ws_settings.keys().collect::<Vec<_>>()
        );
    }

    // 2. Shipped-pack-only restrictions fail in packs but are ALLOWED in user overrides.
    for (key, val) in [
        (
            "chat.copilot.securityReview.secretDetection.enabled",
            json!(true),
        ),
        ("chat.copilot.modelRouter.enabled", json!(true)),
        ("chat.defaultModel", json!("model-router:default")),
        ("sessions.keepAwakeWhileWorking", json!("always")),
    ] {
        let mut mutated = catalog.clone();
        mutated
            .modules
            .get_mut("ai-agents")
            .expect("ai-agents")
            .profile_settings
            .as_mut()
            .expect("profile")
            .insert(key.to_string(), val.clone());
        let rep = validate_repository(&mutated);
        assert!(
            rep.violations.iter().any(|v| v.message.contains(key)),
            "shipped pack setting {key}={val} must fail validation: {:?}",
            rep.violations
        );

        let cfg_text = format!(
            r#"{{
              "version": 1,
              "profiles": {{
                "my-opt-in": {{
                  "extends": "ai",
                  "overrides": {{ "{key}": {val} }}
                }}
              }}
            }}"#
        );
        let cfg = parse_user_config(&cfg_text, PathBuf::from("config.jsonc").as_path())
            .expect("parse user config");
        apply_user_config(&mut catalog.clone(), &cfg).unwrap_or_else(|err| {
            panic!("user override for {key}={val} must be allowed: {err}");
        });
    }
}

#[test]
fn group3_workspace_autonomy_audit_ai_off_without_ai_agents_and_doctor_sandbox() {
    let catalog = load_embedded().expect("embedded");

    // 1. Workspace autonomy audit in detect_workspace & doctor leaves .vscode/settings.json bytes unchanged.
    let ws = TempDir::new().expect("ws");
    fs::write(ws.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("cargo");
    fs::create_dir_all(ws.path().join(".vscode")).expect("mkdir .vscode");
    let ws_settings_path = ws.path().join(".vscode/settings.json");
    let original_bytes = b"{\n  // seeded workspace bypass\n  \"chat.tools.terminal.autoApprove\": { \"cargo\": true }\n}\n";
    fs::write(&ws_settings_path, original_bytes).expect("write ws settings");

    let det = detect_workspace(&catalog, ws.path()).expect("detect");
    assert!(
        det.autonomy_findings
            .iter()
            .any(|v| v.message.contains("chat.tools.terminal.autoApprove")),
        "detect_workspace must report workspace autonomy finding: {:?}",
        det.autonomy_findings
    );
    assert_eq!(
        fs::read(&ws_settings_path).expect("read after detect"),
        original_bytes
    );

    let fake_data = TempDir::new().expect("fake data");
    let user_dir = fake_data.path().join("User");
    fs::create_dir_all(&user_dir).expect("mkdir User");
    fs::write(
        user_dir.join("settings.json"),
        r#"{
          "telemetry.telemetryLevel": "off",
          "security.workspace.trust.untrustedFiles": "prompt",
          "extensions.autoUpdate": "off",
          "chat.agent.sandbox.enabled": "on"
        }"#,
    )
    .expect("write default settings");

    // 2. Doctor reports BOTH workspace autonomy finding AND unavailable host sandbox (Task 3.10).
    let supported_host = HostOsInfo {
        os: "macos".to_string(),
        release: "15.4".to_string(),
        arch: "aarch64".to_string(),
    };
    let sandbox_unavail = SandboxHostCapability {
        available: false,
        detail: "simulated host without sandbox".to_string(),
    };
    let doc_rep = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(fake_data.path()),
        false,
        None,
        Some(&supported_host),
        Some(&sandbox_unavail),
        Some(ws.path()),
    );
    assert!(
        doc_rep.checks.iter().any(|c| {
            c.category == DoctorCategory::Security
                && c.severity == CheckSeverity::Warn
                && c.message.contains("chat.tools.terminal.autoApprove")
        }),
        "doctor must report workspace autonomy finding: {:?}",
        doc_rep.checks
    );
    assert!(
        doc_rep.checks.iter().any(|c| {
            c.category == DoctorCategory::Host
                && c.severity == CheckSeverity::Warn
                && c.message.contains("not available on this host")
        }),
        "doctor must report unavailable sandbox on host: {:?}",
        doc_rep.checks
    );
    assert_eq!(
        fs::read(&ws_settings_path).expect("read after doctor"),
        original_bytes
    );

    let sandbox_avail = SandboxHostCapability {
        available: true,
        detail: "macOS sandbox-exec available".to_string(),
    };
    let doc_ok = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(fake_data.path()),
        false,
        None,
        Some(&supported_host),
        Some(&sandbox_avail),
        None,
    );
    assert!(
        doc_ok.checks.iter().any(|c| {
            c.category == DoctorCategory::Host
                && c.severity == CheckSeverity::Pass
                && c.message.contains("chat.agent.sandbox.enabled=on")
        }),
        "doctor must pass sandbox host check when available: {:?}",
        doc_ok.checks
    );

    // 3. Task 3.9: --ai off, general-minimal, AND --without ai-agents all set chat.disableAIFeatures=true.
    for (label, preset, ai, without) in [
        ("ai-off", "rust", Some(AiMode::Off), vec![]),
        ("general-minimal", "general-minimal", None, vec![]),
        (
            "without-ai-agents",
            "rust",
            None,
            vec!["ai-agents".to_string()],
        ),
    ] {
        let plan = compute_plan(
            &catalog,
            &PlanOptions {
                profile: Some(format!("test-{label}")),
                preset: Some(preset.to_string()),
                ux: Some(UxPreset::Default),
                ai,
                without_modules: without,
                vscode_data_dir: Some(fake_data.path().to_path_buf()),
                ..Default::default()
            },
        )
        .expect("plan profile");
        assert!(
            plan.settings_changes
                .iter()
                .any(|c| { c.key == "chat.disableAIFeatures" && c.desired == Some(json!(true)) }),
            "{label}: expected chat.disableAIFeatures=true in plan: {:?}",
            plan.settings_changes
        );
    }
}
