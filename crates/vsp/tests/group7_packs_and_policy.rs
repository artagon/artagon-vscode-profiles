//! Integration tests for Wave 3.2 (`T3.2` / `adopt-*` Group 7):
//! - Task 7.1: Atomic TOML swap (`tamasfe.even-better-toml` -> `tombi-toml.tombi@1.12.1`)
//! - Task 7.3: Rust-only opt-in `rust-deep-dive` pack (D4: zero `modules/` mirror)
//! - Task 7.4: Validated Rust additions (`testExplorer`, `debug.sourceFileMap`, `testFilePatterns`)
//! - Task 7.5: Rust-only opt-in `perf-experimental` pack + reload notice (D4 + UX symmetry)
//! - Task 7.6: Rust-only opt-in `large-repo` pack (`/**`-terminated disjoint watcher excludes)
//! - Task 7.7: Experimental settings register baseline re-check (`baselineChecked == vscodeVersion`)
//! - Task 7.8 & 7.10: End `v3.1.0` migration grace (`extensions.autoUpdate: false`, S2
//!   `blockDetectedFileWrites: "never"`) + batch vetting rollout (103/103 active extensions)
//! - Task 7.9: Linux `fs.inotify.max_user_watches` watcher limit audit in `vsp doctor`

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{json, Map, Value};
use tempfile::TempDir;

use vsp::doctor::{
    count_watched_directories_bounded, run_doctor_with_overrides, CheckSeverity, DoctorCategory,
    HostOsInfo, SandboxHostCapability,
};
use vsp::exit_codes::ExitCode;
use vsp::model::{ExtensionStatus, UxPreset};
use vsp::plan::{compute_plan, ExtensionChangeKind, PlanOptions};
use vsp::policy::{
    check_autonomy_denylist_detailed_with_policy, check_autonomy_denylist_with_policy,
    check_default_profile_expectations_with_warnings, validate_repository,
};
use vsp::resolver::{
    compile_canonical_profile_settings, compile_settings, resolve_profile_recipe, SettingsScope,
};
use vsp::schema_loader::{load_embedded, AutonomyDenyListPolicy, LockEntry, Tier1Lock};
use vsp::types::{HostPlatform, SemverVersion};
use vsp::user_config::parse_user_config;
use vsp::vsix::SignatureStatus;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn vsp_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_vsp"))
}

#[cfg(unix)]
fn write_code_stub(dir: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join("code");
    fs::write(&p, body).expect("write code stub");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod +x code stub");
}

#[test]
fn task_7_1_atomic_toml_swap_catalog_lock_settings_and_migration_plan() {
    let catalog = load_embedded().expect("embedded catalog");

    // 1. Catalog lifecycle: tombi-toml.tombi active (platform-specific), even-better-toml superseded.
    let tombi = catalog
        .extensions
        .extensions
        .get("tombi-toml.tombi")
        .expect("tombi-toml.tombi must be in catalog");
    assert_eq!(tombi.status, ExtensionStatus::Active);
    assert!(!tombi.universal, "tombi-toml.tombi is platform-specific");
    assert!(tombi.vetting.is_some(), "tombi-toml.tombi must be vetted");

    let ebt = catalog
        .extensions
        .extensions
        .get("tamasfe.even-better-toml")
        .expect("tamasfe.even-better-toml must remain cataloged as superseded");
    assert_eq!(ebt.status, ExtensionStatus::Superseded);
    assert_eq!(ebt.replaced_by.as_deref(), Some("tombi-toml.tombi"));

    // 2. Tier 1 platform lock covers all 5 HostPlatform targets with verified signature & manifest facts.
    let lock = catalog.lockfile.as_ref().expect("lockfile");
    assert!(
        !lock.extensions.contains_key("tamasfe.even-better-toml"),
        "superseded even-better-toml must be removed from vsp.lock.json"
    );
    let tombi_lock = lock
        .extensions
        .get("tombi-toml.tombi")
        .expect("tombi-toml.tombi must be locked");
    let LockEntry::Tier1(Tier1Lock::VerifiedPlatform {
        version,
        targets,
        manifest_facts,
        signature_status,
        ..
    }) = tombi_lock
    else {
        panic!("tombi-toml.tombi must be Tier 1 VerifiedPlatform, got: {tombi_lock:?}");
    };
    assert_eq!(version.as_str(), "1.12.1");
    assert_eq!(*signature_status, Some(SignatureStatus::Verified));
    assert!(manifest_facts.is_some());
    for platform in [
        HostPlatform::DarwinArm64,
        HostPlatform::DarwinX64,
        HostPlatform::LinuxArm64,
        HostPlatform::LinuxX64,
        HostPlatform::Win32X64,
    ] {
        assert!(
            targets.contains_key(&platform),
            "tombi-toml.tombi missing lock target {platform:?}"
        );
    }

    // 3. All 15 canonical presets use tombi-toml.tombi for [toml] formatter and zero evenBetterToml.* keys.
    for preset in catalog.profiles.keys() {
        let resolved =
            resolve_profile_recipe(&catalog, preset, &[], &[], Some(UxPreset::Default), None)
                .expect("resolve preset");
        let ws = compile_settings(&catalog, SettingsScope::Workspace, &resolved, None).expect("ws");
        let prof = compile_canonical_profile_settings(&catalog, preset).expect("prof");
        assert_eq!(
            ws.get("[toml]")
                .and_then(|v| v.get("editor.defaultFormatter")),
            Some(&json!("tombi-toml.tombi")),
            "preset {preset} workspace [toml] formatter must be tombi-toml.tombi"
        );
        for key in ws.keys().chain(prof.keys()) {
            assert!(
                !key.starts_with("evenBetterToml."),
                "preset {preset} still carries obsolete key {key}"
            );
        }
    }

    // 4. Workspace diff on an older repo recommending tamasfe.even-better-toml swaps to tombi-toml.tombi.
    let ws_tmp = TempDir::new().expect("ws temp");
    fs::create_dir_all(ws_tmp.path().join(".vscode")).expect("mkdir .vscode");
    fs::write(
        ws_tmp.path().join(".vscode/extensions.json"),
        r#"{"recommendations":["tamasfe.even-better-toml"]}"#,
    )
    .expect("write extensions.json");
    let ws_plan = compute_plan(
        &catalog,
        &PlanOptions {
            workspace_path: Some(ws_tmp.path().to_path_buf()),
            preset: Some("general".to_string()),
            ..Default::default()
        },
    )
    .expect("ws plan");
    assert!(
        ws_plan
            .extension_changes
            .iter()
            .any(|c| c.id == "tombi-toml.tombi" && c.action == ExtensionChangeKind::Recommend),
        "workspace plan must recommend tombi-toml.tombi: {:?}",
        ws_plan.extension_changes
    );
    assert!(
        ws_plan
            .extension_changes
            .iter()
            .any(|c| c.id == "tamasfe.even-better-toml"
                && c.action == ExtensionChangeKind::RemoveRecommendation),
        "workspace plan must remove tamasfe.even-better-toml recommendation: {:?}",
        ws_plan.extension_changes
    );
    assert!(
        ws_plan
            .extension_changes
            .iter()
            .any(|c| c.id == "tamasfe.even-better-toml" && c.action == ExtensionChangeKind::Unwant),
        "workspace plan must unwant tamasfe.even-better-toml: {:?}",
        ws_plan.extension_changes
    );

    // 5. Profile diff on an older profile with tamasfe.even-better-toml installed schedules swap.
    #[cfg(unix)]
    {
        let tmp = TempDir::new().expect("profile temp");
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        fs::create_dir_all(data_dir.join("User")).expect("mkdir User");
        write_code_stub(
            &bin_dir,
            "#!/bin/sh\necho 'tamasfe.even-better-toml@0.21.2'\nexit 0\n",
        );

        let out = Command::new(vsp_bin())
            .args([
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8"),
                "diff",
                "-p",
                "general",
                "--json",
            ])
            .env("PATH", &bin_dir)
            .env("HOME", tmp.path())
            .env("XDG_CONFIG_HOME", tmp.path().join("cfg"))
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .output()
            .expect("run vsp diff -p general");
        assert!(
            out.status.code() == Some(0) || out.status.code() == Some(1),
            "unexpected exit: {:?} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse diff json");
        let changes = parsed["extension_changes"]
            .as_array()
            .expect("extension_changes array");
        assert!(
            changes.iter().any(|c| {
                c["id"] == "tombi-toml.tombi"
                    && c["action"] == "ensure_installed"
                    && c["lock_status"] == "verified"
            }),
            "profile diff must plan verified install of tombi-toml.tombi: {changes:#?}"
        );
        assert!(
            changes
                .iter()
                .any(|c| c["id"] == "tamasfe.even-better-toml" && c["action"] == "uninstall"),
            "profile diff must plan uninstall of superseded tamasfe.even-better-toml: {changes:#?}"
        );
    }
}

#[test]
fn task_7_3_7_4_7_5_7_6_rust_validated_additions_and_rust_only_opt_in_packs() {
    let catalog = load_embedded().expect("embedded catalog");
    let root = repo_root();

    // D4 boundary: ZERO new modules/ directories for Rust-only opt-in packs.
    for opt_in in ["rust-deep-dive", "perf-experimental", "large-repo"] {
        assert!(
            catalog.modules.contains_key(opt_in),
            "expected pack {opt_in} in catalog"
        );
        assert!(
            !root.join("modules/capabilities").join(opt_in).exists()
                && !root.join("modules/toolchains").join(opt_in).exists()
                && !root.join("modules/ux").join(opt_in).exists(),
            "D4 violation: Rust-only pack {opt_in} must NOT have a legacy modules/ mirror"
        );
    }

    // Task 7.4: Validated Rust additions (6.3–6.5) present in baseline rust preset; rejected keys absent.
    let rust_resolved =
        resolve_profile_recipe(&catalog, "rust", &[], &[], Some(UxPreset::Default), None)
            .expect("resolve rust");
    let rust_prof =
        compile_settings(&catalog, SettingsScope::Profile, &rust_resolved, None).expect("prof");
    let rust_ws =
        compile_settings(&catalog, SettingsScope::Workspace, &rust_resolved, None).expect("ws");

    assert_eq!(
        rust_prof.get("rust-analyzer.testExplorer"),
        Some(&json!(true))
    );
    assert_eq!(
        rust_ws.get("rust-analyzer.debug.sourceFileMap"),
        Some(&json!("auto"))
    );
    assert_eq!(
        rust_ws.get("sessions.changes.testFilePatterns"),
        Some(&json!({"**/tests.rs": true, "**/*_tests.rs": true}))
    );

    // Rejected Group 6 items & opt-in keys must NOT leak into default rust preset.
    for absent_key in [
        "rust-analyzer.completion.termSearch.enable",
        "rust-analyzer.typing.triggerChars",
        "lldb.launch.sourceMap",
        "rust-analyzer.inlayHints.implicitDrops.enable",
        "rust-analyzer.lens.references.method.enable",
        "rust-analyzer.lens.references.enumVariant.enable",
        "editor.textMateWebAssembly",
        "editor.experimentalGpuAcceleration",
        "git.autoRepositoryDetection",
        "git.untrackedChanges",
    ] {
        assert!(
            !rust_prof.contains_key(absent_key) && !rust_ws.contains_key(absent_key),
            "default rust preset must NOT set {absent_key}"
        );
    }

    // None of the 15 default presets include perf-experimental or rust-deep-dive or large-repo keys.
    for preset in catalog.profiles.keys() {
        let prof = compile_canonical_profile_settings(&catalog, preset).expect("prof");
        assert!(!prof.contains_key("editor.textMateWebAssembly"));
        assert!(!prof.contains_key("editor.experimentalGpuAcceleration"));
        assert!(!prof.contains_key("rust-analyzer.inlayHints.implicitDrops.enable"));
    }

    // Task 7.3: `--with rust-deep-dive` adds the 3 deep-dive keys.
    let dd_resolved = resolve_profile_recipe(
        &catalog,
        "rust",
        &["rust-deep-dive".to_string()],
        &[],
        Some(UxPreset::Default),
        None,
    )
    .expect("resolve rust + rust-deep-dive");
    let dd_prof =
        compile_settings(&catalog, SettingsScope::Profile, &dd_resolved, None).expect("dd prof");
    assert_eq!(
        dd_prof.get("rust-analyzer.inlayHints.implicitDrops.enable"),
        Some(&json!("always"))
    );
    assert_eq!(
        dd_prof.get("rust-analyzer.lens.references.method.enable"),
        Some(&json!(true))
    );
    assert_eq!(
        dd_prof.get("rust-analyzer.lens.references.enumVariant.enable"),
        Some(&json!(true))
    );

    // Task 7.5: `--with perf-experimental` adds the 2 experimental perf keys AND emits reload notice.
    let perf_data = TempDir::new().expect("perf data");
    let perf_plan = compute_plan(
        &catalog,
        &PlanOptions {
            profile: Some("perf-test".to_string()),
            preset: Some("general".to_string()),
            with_modules: vec!["perf-experimental".to_string()],
            ux: Some(UxPreset::Default),
            vscode_data_dir: Some(perf_data.path().to_path_buf()),
            ..Default::default()
        },
    )
    .expect("compute perf plan");
    assert!(
        perf_plan
            .settings_changes
            .iter()
            .any(|c| { c.key == "editor.textMateWebAssembly" && c.desired == Some(json!(true)) }),
        "perf-experimental must set editor.textMateWebAssembly=true"
    );
    assert!(
        perf_plan.settings_changes.iter().any(|c| {
            c.key == "editor.experimentalGpuAcceleration" && c.desired == Some(json!("on"))
        }),
        "perf-experimental must set editor.experimentalGpuAcceleration=\"on\""
    );
    assert!(
        perf_plan
            .warnings
            .iter()
            .any(|w| w.contains("perf-experimental") && w.contains("Reload Window")),
        "perf-experimental plan must emit reload notice: {:?}",
        perf_plan.warnings
    );

    // Also verify mutating `vsp sync -p ... --with perf-experimental --json` emits reload notice.
    #[cfg(unix)]
    {
        let sync_tmp = TempDir::new().expect("sync perf temp");
        let bin_dir = sync_tmp.path().join("bin");
        let data_dir = sync_tmp.path().join("data");
        let pins_file = sync_tmp.path().join("pins.json");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        fs::create_dir_all(data_dir.join("User")).expect("mkdir User");
        fs::write(&pins_file, r#"{"pins":{}}"#).expect("write empty pins");
        write_code_stub(&bin_dir, "#!/bin/sh\nexit 0\n");

        let sync_out = Command::new(vsp_bin())
            .args([
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8"),
                "sync",
                "-p",
                "perf-sync-test",
                "--preset",
                "general",
                "--with",
                "perf-experimental",
                "--allow-unlocked",
                "--force",
                "--no-rtk",
                "--json",
            ])
            .env("ARTAGON_VSCODE_PINS_FILE", &pins_file)
            .env("PATH", &bin_dir)
            .env("HOME", sync_tmp.path())
            .env("XDG_CONFIG_HOME", sync_tmp.path().join("cfg"))
            .env("XDG_STATE_HOME", sync_tmp.path().join("state"))
            .output()
            .expect("run vsp sync --with perf-experimental");
        assert_eq!(
            sync_out.status.code(),
            Some(0),
            "perf-experimental sync must exit 0; stderr={}",
            String::from_utf8_lossy(&sync_out.stderr)
        );
        let sync_json: Value = serde_json::from_slice(&sync_out.stdout).expect("parse sync json");
        let sync_warnings = sync_json["warnings"]
            .as_array()
            .expect("sync warnings array");
        assert!(
            sync_warnings.iter().any(|w| {
                w.as_str()
                    .is_some_and(|s| s.contains("perf-experimental") && s.contains("Reload Window"))
            }),
            "perf-experimental sync must emit reload notice: {sync_warnings:#?}"
        );

        // Also verify `--user` plan AND `--user` sync emit the same `perf-experimental` reload notice.
        let user_plan = compute_plan(
            &catalog,
            &PlanOptions {
                user: true,
                with_modules: vec!["perf-experimental".to_string()],
                vscode_data_dir: Some(data_dir.clone()),
                ..Default::default()
            },
        )
        .expect("compute --user perf plan");
        assert!(
            user_plan
                .warnings
                .iter()
                .any(|w| w.contains("perf-experimental") && w.contains("Reload Window")),
            "--user perf-experimental plan must emit reload notice: {:?}",
            user_plan.warnings
        );

        let user_sync_out = Command::new(vsp_bin())
            .args([
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8"),
                "sync",
                "--user",
                "--with",
                "perf-experimental",
                "--no-rtk",
                "--json",
            ])
            .env("PATH", &bin_dir)
            .env("HOME", sync_tmp.path())
            .env("XDG_CONFIG_HOME", sync_tmp.path().join("cfg"))
            .env("XDG_STATE_HOME", sync_tmp.path().join("state"))
            .output()
            .expect("run vsp sync --user --with perf-experimental");
        assert_eq!(
            user_sync_out.status.code(),
            Some(0),
            "--user perf-experimental sync must exit 0; stderr={}",
            String::from_utf8_lossy(&user_sync_out.stderr)
        );
        let user_sync_json: Value =
            serde_json::from_slice(&user_sync_out.stdout).expect("parse user sync json");
        let user_sync_warnings = user_sync_json["warnings"]
            .as_array()
            .expect("user sync warnings array");
        assert!(
            user_sync_warnings.iter().any(|w| {
                w.as_str()
                    .is_some_and(|s| s.contains("perf-experimental") && s.contains("Reload Window"))
            }),
            "--user perf-experimental sync must emit reload notice: {user_sync_warnings:#?}"
        );
    }

    // Task 7.6: `--with large-repo` sets openEditors, separate, and disjoint /** watcher excludes.
    let core_ws = catalog
        .modules
        .get("core-editor")
        .expect("core-editor")
        .workspace_settings
        .as_ref()
        .expect("core ws");
    let core_excludes: BTreeSet<String> = core_ws
        .get("files.watcherExclude")
        .and_then(Value::as_object)
        .expect("core files.watcherExclude")
        .keys()
        .cloned()
        .collect();
    let lr_ws = catalog
        .modules
        .get("large-repo")
        .expect("large-repo")
        .workspace_settings
        .as_ref()
        .expect("large-repo ws");
    assert_eq!(
        lr_ws.get("git.autoRepositoryDetection"),
        Some(&json!("openEditors"))
    );
    assert_eq!(lr_ws.get("git.untrackedChanges"), Some(&json!("separate")));
    let lr_excludes = lr_ws
        .get("files.watcherExclude")
        .and_then(Value::as_object)
        .expect("large-repo files.watcherExclude");
    assert!(!lr_excludes.is_empty());
    for (pat, val) in lr_excludes {
        assert_eq!(val, &json!(true), "watcher exclude {pat} must be true");
        assert!(
            pat.ends_with("/**"),
            "large-repo watcher exclude '{pat}' must end in '/**'"
        );
        assert!(
            !core_excludes.contains(pat),
            "large-repo watcher exclude '{pat}' must be disjoint from core-editor"
        );
    }

    let lr_resolved = resolve_profile_recipe(
        &catalog,
        "general",
        &["large-repo".to_string()],
        &[],
        Some(UxPreset::Default),
        None,
    )
    .expect("resolve large-repo");
    let compiled_lr_ws =
        compile_settings(&catalog, SettingsScope::Workspace, &lr_resolved, None).expect("lr ws");
    assert_eq!(
        compiled_lr_ws.get("git.autoRepositoryDetection"),
        Some(&json!("openEditors"))
    );
    assert_eq!(
        compiled_lr_ws.get("git.untrackedChanges"),
        Some(&json!("separate"))
    );
}

#[test]
fn task_7_7_experimental_settings_register_enforces_baseline_recheck_and_registration() {
    let base = load_embedded().expect("embedded catalog");
    let base_rep = validate_repository(&base);
    assert!(
        base_rep.is_ok() && base_rep.warnings.is_empty(),
        "shipped catalog must pass cleanly: violations={:?} warnings={:?}",
        base_rep.violations,
        base_rep.warnings
    );

    let policy = base.policy.as_ref().expect("policy");
    assert!(
        policy
            .experimental_settings
            .contains_key("extensions.experimental.affinity"),
        "extensions.experimental.affinity must remain registered"
    );
    assert!(
        policy
            .experimental_settings
            .contains_key("editor.textMateWebAssembly"),
        "editor.textMateWebAssembly must be registered"
    );
    assert!(
        policy
            .experimental_settings
            .contains_key("editor.experimentalGpuAcceleration"),
        "editor.experimentalGpuAcceleration must be registered"
    );

    // 1. Bumping policy.vscodeVersion without re-checking experimentalSettings fails validation.
    let mut bumped = base.clone();
    bumped.policy.as_mut().expect("policy").vscode_version =
        SemverVersion::parse("1.152.0").expect("semver");
    let bumped_rep = validate_repository(&bumped);
    assert!(
        bumped_rep.violations.iter().any(|v| {
            v.message.contains("extensions.experimental.affinity")
                && v.message.contains("1.151.0")
                && v.message.contains("1.152.0")
        }),
        "stale experimentalSettings baselineChecked must fail validation: {:?}",
        bumped_rep.violations
    );

    // 2. Adding an unregistered `.experimental.` key to any pack fails validation.
    let mut unreg = base.clone();
    unreg
        .modules
        .get_mut("core-editor")
        .expect("core-editor")
        .profile_settings
        .as_mut()
        .expect("profile settings")
        .insert(
            "workbench.experimental.unregisteredFlag".to_string(),
            json!(true),
        );
    let unreg_rep = validate_repository(&unreg);
    assert!(
        unreg_rep.violations.iter().any(|v| {
            v.message
                .contains("workbench.experimental.unregisteredFlag")
                && v.message.contains("experimentalSettings")
        }),
        "unregistered experimental setting in pack must fail validation: {:?}",
        unreg_rep.violations
    );

    // 3. Clearing `policy.experimental_settings` fails closed (never bypasses registration).
    let mut cleared = base.clone();
    cleared
        .policy
        .as_mut()
        .expect("policy")
        .experimental_settings
        .clear();
    let cleared_rep = validate_repository(&cleared);
    for expected_key in [
        "extensions.experimental.affinity",
        "editor.textMateWebAssembly",
        "editor.experimentalGpuAcceleration",
    ] {
        assert!(
            cleared_rep.violations.iter().any(|v| {
                v.message.contains(expected_key) && v.message.contains("experimentalSettings")
            }),
            "emptying experimentalSettings must still reject {expected_key}: {:?}",
            cleared_rep.violations
        );
    }

    // 4. Task 7.10: with 103/103 pack coverage in embedded settings-inventory.json, an unknown
    //    pack key fails validation as a hard violation (not a warning).
    let mut unknown_key_cat = base.clone();
    unknown_key_cat
        .modules
        .get_mut("core-editor")
        .expect("core-editor")
        .profile_settings
        .as_mut()
        .expect("profile settings")
        .insert("totally.unknown.group7SettingKey".to_string(), json!(true));
    let unknown_rep = validate_repository(&unknown_key_cat);
    assert!(
        unknown_rep
            .violations
            .iter()
            .any(|v| v.message.contains("totally.unknown.group7SettingKey")),
        "unknown pack key must fail hard against 103/103 settings inventory: {:?}",
        unknown_rep.violations
    );
}

#[test]
fn task_7_8_and_7_10_migration_grace_ended_and_batch_vetting_active() {
    let catalog = load_embedded().expect("embedded catalog");
    let policy = catalog.policy.as_ref().expect("policy");

    // 1. All 103 active pack extensions carry valid vetting records; 0 warnings, 0 violations.
    let active_ext_count = catalog
        .extensions
        .extensions
        .values()
        .filter(|r| r.status == ExtensionStatus::Active)
        .count();
    assert_eq!(active_ext_count, 103);
    assert!(
        catalog
            .extensions
            .extensions
            .values()
            .filter(|r| r.status == ExtensionStatus::Active)
            .all(|r| r.vetting.is_some()),
        "every active extension must carry a vetting record"
    );

    // Removing vetting from one active extension triggers a hard violation.
    let mut missing_vet = catalog.clone();
    missing_vet
        .extensions
        .extensions
        .get_mut("tombi-toml.tombi")
        .expect("tombi")
        .vetting = None;
    let rep = validate_repository(&missing_vet);
    assert!(
        rep.violations
            .iter()
            .any(|v| v.message.contains("tombi-toml.tombi")
                && v.message.contains("missing a required vetting record")),
        "missing vetting on active extension must fail: {:?}",
        rep.violations
    );

    // 2. extensions.autoUpdate: false (boolean) now FAILS default profile expectations.
    let mut m = Map::new();
    m.insert("telemetry.telemetryLevel".to_string(), json!("off"));
    m.insert(
        "security.workspace.trust.untrustedFiles".to_string(),
        json!("prompt"),
    );
    m.insert("extensions.autoUpdate".to_string(), json!(false));
    let (v, w) = check_default_profile_expectations_with_warnings(&m, Some(policy), "default");
    assert_eq!(v.len(), 1, "boolean false must be hard violation: {v:?}");
    assert!(w.is_empty(), "{w:?}");

    // 3. chat.tools.terminal.blockDetectedFileWrites: "never" is now a hard violation
    //    (policy + built-in floor + user config overlay exit 5).
    let full_res = check_autonomy_denylist_detailed_with_policy(
        &json!({"chat.tools.terminal.blockDetectedFileWrites": "never"}),
        "test",
        Some(&policy.autonomy_deny_list),
    );
    assert_eq!(full_res.violations.len(), 1);
    assert!(full_res.warnings.is_empty());

    let floor_hits = check_autonomy_denylist_with_policy(
        &json!({"chat": {"tools": {"terminal": {"blockDetectedFileWrites": "never"}}}}),
        "floor",
        Some(&AutonomyDenyListPolicy::default()),
    );
    assert_eq!(floor_hits.len(), 1);

    let err = parse_user_config(
        r#"{
          "version": 1,
          "profiles": {
            "bad-s2": {
              "extends": "ai",
              "overrides": { "chat.tools.terminal.blockDetectedFileWrites": "never" }
            }
          }
        }"#,
        PathBuf::from("config.jsonc").as_path(),
    )
    .expect_err("blockDetectedFileWrites=never must be rejected in user config");
    assert_eq!(err.exit_code(), ExitCode::SafetyRefusal, "{err}");
    assert!(err.to_string().contains("blockDetectedFileWrites"), "{err}");
}

#[test]
fn task_7_9_linux_inotify_watcher_limit_doctor_check_below_and_above_directory_count() {
    let catalog = load_embedded().expect("embedded catalog");
    let tmp = TempDir::new().expect("tempdir");

    // Fixture workspace with 12 watched subdirectories (excluding .git and target).
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join(".git/objects/pack")).expect("mkdir .git");
    fs::create_dir_all(ws.join("target/debug/deps")).expect("mkdir target");
    for i in 0..12 {
        fs::create_dir_all(ws.join(format!("crates/mod-{i}"))).expect("mkdir crate");
    }
    // Add a symlink cycle back to workspace root to verify traversal never loops or counts symlinks.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&ws, ws.join("crates/loop-back")).expect("symlink cycle");
    }
    let early = count_watched_directories_bounded(&ws, 5);
    assert_eq!(early.count, 6);
    assert!(early.truncated);

    // Clean Default profile so only watcher limit determines pass vs warn.
    let data_dir = tmp.path().join("vscode-data");
    fs::create_dir_all(data_dir.join("User")).expect("mkdir User");
    fs::write(
        data_dir.join("User/settings.json"),
        r#"{"telemetry.telemetryLevel":"off","security.workspace.trust.untrustedFiles":"prompt","extensions.autoUpdate":"off"}"#,
    )
    .expect("write clean settings");

    let linux_host = HostOsInfo {
        os: "linux".to_string(),
        release: "24.04".to_string(),
        arch: "x86_64".to_string(),
    };
    let mac_host = HostOsInfo {
        os: "macos".to_string(),
        release: "15.4".to_string(),
        arch: "aarch64".to_string(),
    };
    let sandbox_ok = SandboxHostCapability {
        available: true,
        detail: "sandbox ok".to_string(),
    };

    // 1. Limit below workspace directory count -> WARN under Host stopping early at >=6 (fails --strict).
    let low_rep = run_doctor_with_overrides(
        &catalog,
        Some(&data_dir),
        true,
        None,
        Some(&linux_host),
        Some(&sandbox_ok),
        Some(&ws),
        Some(5),
    );
    let low_check = low_rep
        .checks
        .iter()
        .find(|c| {
            c.category == DoctorCategory::Host && c.message.contains("fs.inotify.max_user_watches")
        })
        .expect("linux watcher check when limit is low");
    assert_eq!(low_check.severity, CheckSeverity::Warn, "{low_check:?}");
    assert!(
        low_check.message.contains("5")
            && low_check.message.contains(">=6")
            && low_check.message.contains("large-repo"),
        "watcher warn must report limit, early-bounded count (>=6), and remediation: {low_check:?}"
    );
    assert!(low_rep.warns > 0);

    // 2. Limit well above workspace directory count -> PASS under Host.
    let high_rep = run_doctor_with_overrides(
        &catalog,
        Some(&data_dir),
        true,
        None,
        Some(&linux_host),
        Some(&sandbox_ok),
        Some(&ws),
        Some(524_288),
    );
    let high_check = high_rep
        .checks
        .iter()
        .find(|c| {
            c.category == DoctorCategory::Host && c.message.contains("fs.inotify.max_user_watches")
        })
        .expect("linux watcher check when limit is sufficient");
    assert_eq!(high_check.severity, CheckSeverity::Pass, "{high_check:?}");
    assert!(
        high_check.message.contains("524288") && high_check.message.contains("13"),
        "watcher pass must report limit and counted dirs: {high_check:?}"
    );

    // 3. Non-Linux host skips inotify check cleanly.
    let mac_rep = run_doctor_with_overrides(
        &catalog,
        Some(&data_dir),
        true,
        None,
        Some(&mac_host),
        Some(&sandbox_ok),
        Some(&ws),
        Some(5),
    );
    assert!(
        !mac_rep
            .checks
            .iter()
            .any(|c| c.message.contains("fs.inotify.max_user_watches")),
        "macOS host must not emit Linux inotify watcher check"
    );
}
