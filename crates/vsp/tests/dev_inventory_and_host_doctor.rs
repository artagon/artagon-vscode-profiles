//! Integration and contract tests for `vsp dev inventory` (Tasks 1.3–1.5, 1.8) and
//! `vsp doctor` host version-skew & OS-support checks (Tasks 1.6–1.7).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;
use vsp::dev_ops::{
    run_dev_inventory_with_options, DevInventoryOptions, DevInventoryReportDto, InventoryAction,
};
use vsp::doctor::{
    evaluate_host_os_support, evaluate_vscode_version_skew, run_doctor_with_host, CheckSeverity,
    DoctorCategory, HostOsInfo, MAX_ALLOWED_VSCODE_MINOR_DRIFT,
};
use vsp::exit_codes::ExitCode;
use vsp::policy::{audit_settings_inventory, validate_repository};
use vsp::schema_loader::{
    embedded_snapshot_files, load_embedded, load_from_dir, load_from_snapshot,
    parse_settings_inventory_bytes, InventoryExtensionRecord, SettingsInventoryManifest,
    SETTINGS_INVENTORY_REL_PATH, SETTINGS_INVENTORY_SCHEMA_VERSION,
};
use vsp::types::Sha256Hex;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/vsp sits two levels below repository root")
        .to_path_buf()
}

fn vsp_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_vsp"))
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create target dir");
    for entry in fs::read_dir(src).expect("read source dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

fn copy_v2_catalog_to_temp() -> TempDir {
    let tmp = TempDir::new().expect("create temp catalog");
    let src = repo_root();
    copy_dir_recursive(&src.join("catalog"), &tmp.path().join("catalog"));
    copy_dir_recursive(&src.join("packs"), &tmp.path().join("packs"));
    fs::copy(src.join("presets.jsonc"), tmp.path().join("presets.jsonc")).expect("copy presets");
    fs::copy(src.join("vsp.lock.json"), tmp.path().join("vsp.lock.json")).expect("copy lockfile");
    tmp
}

#[cfg(unix)]
fn write_executable_script(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, content).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

#[test]
fn checked_in_inventory_loads_in_embedded_and_disk_catalogs_and_declares_required_keys() {
    let embedded = load_embedded().expect("embedded catalog loads");
    let on_disk = load_from_dir(&repo_root()).expect("on-disk catalog loads");

    let emb_inv = embedded
        .settings_inventory
        .as_ref()
        .expect("embedded catalog includes settings inventory");
    let disk_inv = on_disk
        .settings_inventory
        .as_ref()
        .expect("on-disk catalog includes settings inventory");

    assert_eq!(emb_inv, disk_inv, "embedded and on-disk inventories match");
    assert_eq!(disk_inv.version, SETTINGS_INVENTORY_SCHEMA_VERSION);
    assert_eq!(disk_inv.baseline_version.as_str(), "1.151.0");
    assert!(
        disk_inv.verify_digest().expect("digest computation"),
        "checked-in settings inventory passes offline digest verification"
    );

    // Policy baseline parity (Task 1.5).
    assert_eq!(
        embedded
            .policy
            .as_ref()
            .expect("embedded policy")
            .vscode_version
            .as_str(),
        "1.151.0"
    );
    assert_eq!(
        on_disk
            .policy
            .as_ref()
            .expect("disk policy")
            .vscode_version
            .as_str(),
        "1.151.0"
    );

    // Task 1.3 required primary-source keys.
    let sticky = disk_inv
        .lookup_setting("editor.stickyScroll.enabled")
        .expect("editor.stickyScroll.enabled declared in 1.151 inventory");
    assert_eq!(sticky.r#type.as_deref(), Some("boolean"));

    let ra_features = disk_inv
        .lookup_setting("rust-analyzer.cargo.features")
        .expect("rust-analyzer.cargo.features declared in locked rust-analyzer manifest");
    assert_eq!(ra_features.default, Some(json!([])));
    assert_eq!(
        disk_inv
            .extensions
            .get("rust-lang.rust-analyzer")
            .expect("rust-analyzer covered")
            .version,
        "0.4.3134"
    );

    // Confirmed 1.151 policy & autonomy keys.
    let auto_update = disk_inv
        .lookup_setting("extensions.autoUpdate")
        .expect("extensions.autoUpdate");
    assert_eq!(auto_update.r#enum, Some(vec![json!("on"), json!("off")]));
    assert_eq!(auto_update.default, Some(json!("on")));
    assert_eq!(auto_update.scope.as_deref(), Some("application"));

    let delay = disk_inv
        .lookup_setting("extensions.autoUpdateDelay")
        .expect("extensions.autoUpdateDelay");
    assert_eq!(delay.default, Some(json!(12)));
    assert_eq!(delay.scope.as_deref(), Some("application"));

    let block_writes = disk_inv
        .lookup_setting("chat.tools.terminal.blockDetectedFileWrites")
        .expect("chat.tools.terminal.blockDetectedFileWrites");
    assert_eq!(block_writes.default, Some(json!("outsideWorkspace")));
    assert_eq!(
        block_writes.r#enum,
        Some(vec![
            json!("never"),
            json!("outsideWorkspace"),
            json!("all")
        ])
    );

    for required_key in [
        "extensions.verifySignature",
        "task.allowAutomaticTasks",
        "chat.tools.global.autoApprove",
        "chat.agentHost.mcpSkills.enabled",
        "chat.agent.sandbox.enabled",
        "chat.agent.sandbox.network.allowLocalNetwork",
        "chat.automations.runInBackground",
        "workbench.browser.enableChatTools",
        "outline.collapseItems",
        "breadcrumbs.symbolSortOrder",
        "search.quickOpen.includeSymbols",
        "sessions.changes.testFilePatterns",
        "docker.languageserver.diagnostics.deprecatedMaintainer",
    ] {
        assert!(
            disk_inv.declares_setting(required_key),
            "expected key '{required_key}' to be declared in catalog/settings-inventory.json"
        );
    }

    // Confirm built-in language IDs (`diff` exists; `patch` does not) and core keybindings.
    assert!(
        disk_inv.builtin_languages.iter().any(|l| l == "diff"),
        "built-in language 'diff' must be recorded"
    );
    assert!(
        !disk_inv.builtin_languages.iter().any(|l| l == "patch"),
        "VS Code 1.151 has no built-in language ID 'patch'"
    );
    assert!(
        disk_inv
            .default_keybindings
            .iter()
            .any(|kb| kb.command == "editor.action.revealDefinition"),
        "default keybindings must include editor.action.revealDefinition"
    );
}

#[test]
fn tampered_inventory_is_rejected_offline_in_both_embedded_and_catalog_loaders() {
    let raw_bytes =
        fs::read(repo_root().join(SETTINGS_INVENTORY_REL_PATH)).expect("read settings inventory");
    let raw_str = String::from_utf8(raw_bytes).expect("utf-8 inventory");
    let tampered_str = raw_str.replacen(
        "\"editor.stickyScroll.enabled\"",
        "\"editor.stickyScroll.tampered\"",
        1,
    );
    assert_ne!(raw_str, tampered_str, "tamper mutation must change payload");

    // 1. Direct parser rejects tampered bytes offline.
    let err = parse_settings_inventory_bytes(tampered_str.as_bytes(), SETTINGS_INVENTORY_REL_PATH)
        .expect_err("tampered inventory must fail closed");
    assert_eq!(err.exit_code(), ExitCode::Operational);
    assert!(
        err.to_string().contains("contentSha256"),
        "error should name contentSha256: {err}"
    );

    // 2. Embedded snapshot loader (`load_from_snapshot`) rejects tampered embedded bytes offline.
    let mut snapshot: BTreeMap<String, Vec<u8>> = embedded_snapshot_files()
        .iter()
        .map(|&(path, bytes)| (path.to_string(), bytes.to_vec()))
        .collect();
    snapshot.insert(
        SETTINGS_INVENTORY_REL_PATH.to_string(),
        tampered_str.as_bytes().to_vec(),
    );
    let emb_err = load_from_snapshot(PathBuf::from("<embedded>"), &snapshot)
        .expect_err("embedded snapshot loader must reject tampered inventory");
    assert_eq!(emb_err.exit_code(), ExitCode::Operational);
    assert!(
        emb_err.to_string().contains("contentSha256"),
        "embedded loader error should name contentSha256: {emb_err}"
    );

    // 3. On-disk `--catalog` loader (`load_from_dir`) rejects tampered disk file offline.
    let tmp = copy_v2_catalog_to_temp();
    fs::write(tmp.path().join(SETTINGS_INVENTORY_REL_PATH), &tampered_str)
        .expect("write tampered inventory");
    let disk_err =
        load_from_dir(tmp.path()).expect_err("--catalog loader must reject tampered inventory");
    assert_eq!(disk_err.exit_code(), ExitCode::Operational);
    assert!(
        disk_err.to_string().contains("contentSha256"),
        "disk loader error should name contentSha256: {disk_err}"
    );
}

#[test]
fn dev_inventory_check_cli_json_wire_contract_and_flag_validation() {
    // On-disk `--catalog . dev inventory --check --json`.
    let out = Command::new(vsp_bin())
        .args(["--catalog", ".", "dev", "inventory", "--check", "--json"])
        .current_dir(repo_root())
        .output()
        .expect("run vsp dev inventory --check --json");
    assert!(
        out.status.success(),
        "expected exit 0, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid JSON report");
    let obj = parsed.as_object().expect("JSON object");
    let actual_keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual_keys,
        vec![
            "baselineVersion",
            "contentSha256",
            "coreSettingsCount",
            "coveredExtensions",
            "coveredPackExtensions",
            "defaultKeybindingsCount",
            "drifts",
            "dryRun",
            "inSync",
            "inventoryPath",
            "mode",
            "packCoverageComplete",
            "totalPackExtensions",
            "uncoveredExtensions",
            "updated",
            "warnings",
        ]
    );
    assert_eq!(obj["mode"], "check");
    assert_eq!(obj["inSync"], true);
    assert_eq!(obj["baselineVersion"], "1.151.0");
    assert_eq!(obj["drifts"], json!([]));

    // Embedded `vsp dev inventory --check` (no `--catalog`).
    let emb_out = Command::new(vsp_bin())
        .args(["dev", "inventory", "--check"])
        .current_dir(TempDir::new().expect("empty cwd").path())
        .output()
        .expect("run embedded vsp dev inventory --check");
    assert!(
        emb_out.status.success(),
        "embedded check failed: {}",
        String::from_utf8_lossy(&emb_out.stderr)
    );

    // Mutually exclusive flags fail with exit 4.
    let bad_combo = Command::new(vsp_bin())
        .args(["dev", "inventory", "--check", "--write"])
        .output()
        .expect("run --check --write");
    assert_eq!(bad_combo.status.code(), Some(4));

    let bad_fetch = Command::new(vsp_bin())
        .args(["dev", "inventory", "--check", "--fetch-manifests"])
        .output()
        .expect("run --check --fetch-manifests");
    assert_eq!(bad_fetch.status.code(), Some(4));

    // Action validation via library API.
    let err = InventoryAction::try_from(DevInventoryOptions {
        check: true,
        write: true,
        ..DevInventoryOptions::default()
    })
    .expect_err("check+write must fail");
    assert_eq!(err.exit_code(), ExitCode::UsageOrConfig);

    // JSON Schema generation contract (Draft 2020-12).
    for schema in [
        serde_json::to_value(schemars::schema_for!(DevInventoryReportDto)).expect("dto schema"),
        serde_json::to_value(schemars::schema_for!(SettingsInventoryManifest))
            .expect("manifest schema"),
        serde_json::to_value(schemars::schema_for!(HostOsInfo)).expect("host os schema"),
    ] {
        assert_eq!(
            schema.get("$schema").and_then(Value::as_str),
            Some("https://json-schema.org/draft/2020-12/schema")
        );
    }
}

#[test]
fn dev_inventory_write_synthetic_fixture_atomic_dry_run_and_symlink_refusal() {
    let tmp = copy_v2_catalog_to_temp();
    let inv_path = tmp.path().join(SETTINGS_INVENTORY_REL_PATH);
    let original_bytes = fs::read(&inv_path).expect("read original inventory");

    // Build synthetic VS Code 1.151.0 app bundle + 1 matching local extension manifest.
    let app_dir = tmp.path().join("fake-vscode-app");
    fs::create_dir_all(app_dir.join("out/vs/workbench")).expect("mkdir workbench");
    fs::create_dir_all(app_dir.join("extensions/diff")).expect("mkdir diff");
    fs::write(app_dir.join("package.json"), r#"{"version":"1.151.0"}"#).expect("write pkg");
    fs::write(
        app_dir.join("product.json"),
        r#"{"commit":"deadbeef0123456789"}"#,
    )
    .expect("write product");
    fs::write(
        app_dir.join("out/vs/workbench/workbench.desktop.main.js"),
        r#"registerConfiguration({properties:{"editor.stickyScroll.enabled":{type:"boolean",default:!0,scope:6},"extensions.autoUpdate":{type:"string",enum:["on","off"],default:"on",scope:1}}});"editor.action.revealDefinition";"#,
    )
    .expect("write workbench js");
    fs::write(
        app_dir.join("extensions/diff/package.json"),
        r#"{"contributes":{"languages":[{"id":"diff"}],"keybindings":[{"command":"diff.open","key":"f7"}]}}"#,
    )
    .expect("write diff ext");

    let ext_dir = tmp.path().join("fake-exts");
    let ra_dir = ext_dir.join("rust-lang.rust-analyzer-0.4.3134");
    fs::create_dir_all(&ra_dir).expect("mkdir ra");
    fs::write(
        ra_dir.join("package.json"),
        r#"{"publisher":"rust-lang","name":"rust-analyzer","version":"0.4.3134","contributes":{"configuration":{"properties":{"rust-analyzer.cargo.features":{"default":[]}}}}}"#,
    )
    .expect("write ra manifest");

    let catalog = load_from_dir(tmp.path()).expect("load temp catalog");

    // 1. `--write --dry-run` performs zero disk modifications.
    let empty_cache = tmp.path().join("empty-vsix-cache");
    let dry_code = run_dev_inventory_with_options(
        &catalog,
        DevInventoryOptions {
            write: true,
            dry_run: true,
            quiet: true,
            vscode_app: Some(app_dir.clone()),
            extensions_dir: Some(ext_dir.clone()),
            vsix_cache: Some(empty_cache.clone()),
            ..DevInventoryOptions::default()
        },
    )
    .expect("dry-run write succeeds");
    assert_eq!(dry_code, ExitCode::Ok);
    assert_eq!(
        fs::read(&inv_path).expect("re-read inventory"),
        original_bytes,
        "--dry-run must not mutate catalog/settings-inventory.json"
    );

    // 2. Real `--write` writes valid sealed inventory that round-trips through `--check`.
    let write_code = run_dev_inventory_with_options(
        &catalog,
        DevInventoryOptions {
            write: true,
            quiet: true,
            vscode_app: Some(app_dir.clone()),
            extensions_dir: Some(ext_dir.clone()),
            vsix_cache: Some(empty_cache),
            ..DevInventoryOptions::default()
        },
    )
    .expect("synthetic write succeeds");
    assert_eq!(write_code, ExitCode::Ok);

    let reloaded = load_from_dir(tmp.path()).expect("reloaded temp catalog verifies new digest");
    let new_inv = reloaded
        .settings_inventory
        .as_ref()
        .expect("reloaded inventory");
    assert_eq!(new_inv.baseline_version.as_str(), "1.151.0");
    assert_eq!(
        new_inv.baseline_commit.as_deref(),
        Some("deadbeef0123456789")
    );
    assert!(new_inv.declares_setting("editor.stickyScroll.enabled"));
    assert!(new_inv.declares_setting("rust-analyzer.cargo.features"));
    assert_eq!(new_inv.extensions.len(), 1);
    assert!(new_inv.uncovered_extensions.len() > 50);

    let check_code = run_dev_inventory_with_options(
        &reloaded,
        DevInventoryOptions {
            check: true,
            quiet: true,
            ..DevInventoryOptions::default()
        },
    )
    .expect("check passes on freshly written synthetic inventory");
    assert_eq!(check_code, ExitCode::Ok);

    // 3. Symlink target is refused with SafetyRefusal (exit 5) on both write and load.
    #[cfg(unix)]
    {
        let external_target = tmp.path().join("outside-target.json");
        fs::write(&external_target, "{}").expect("write outside target");
        fs::remove_file(&inv_path).expect("remove real inventory");
        std::os::unix::fs::symlink(&external_target, &inv_path).expect("create symlink");

        let write_err = run_dev_inventory_with_options(
            &catalog,
            DevInventoryOptions {
                write: true,
                quiet: true,
                vscode_app: Some(app_dir),
                extensions_dir: Some(ext_dir),
                ..DevInventoryOptions::default()
            },
        )
        .expect_err("write must refuse symlink target");
        assert_eq!(write_err.exit_code(), ExitCode::SafetyRefusal);

        let load_err = load_from_dir(tmp.path()).expect_err("load must refuse symlink inventory");
        assert_eq!(load_err.exit_code(), ExitCode::SafetyRefusal);
    }
}

#[test]
fn dev_validate_rejects_stale_lock_version_and_stale_baseline_version() {
    // 1. Stale lock version: bump rust-lang.rust-analyzer version in vsp.lock.json without
    //    regenerating catalog/settings-inventory.json.
    let tmp_lock = copy_v2_catalog_to_temp();
    let lock_path = tmp_lock.path().join("vsp.lock.json");
    let lock_raw = fs::read_to_string(&lock_path).expect("read lockfile");
    let mutated_lock = lock_raw.replacen("\"0.4.3134\"", "\"0.4.9999\"", 1);
    assert_ne!(lock_raw, mutated_lock, "rust-analyzer version replaced");
    fs::write(&lock_path, mutated_lock).expect("write mutated lockfile");

    let catalog = load_from_dir(tmp_lock.path()).expect("load catalog with bumped lock");
    let report = validate_repository(&catalog);
    assert!(
        !report.is_ok(),
        "stale inventory against lockfile must fail validation"
    );
    assert!(
        report.violations.iter().any(|v| {
            v.message.contains("rust-lang.rust-analyzer")
                && v.message.contains("0.4.3134")
                && v.message.contains("0.4.9999")
                && v.message.contains("dev inventory --write")
        }),
        "expected stale-lock violation naming extension, both versions, and regeneration command; got: {:?}",
        report.violations
    );

    // 2. Stale baseline version: bump catalog/policy.jsonc vscodeVersion without regenerating.
    let tmp_base = copy_v2_catalog_to_temp();
    let policy_path = tmp_base.path().join("catalog/policy.jsonc");
    let policy_raw = fs::read_to_string(&policy_path).expect("read policy");
    let mutated_policy = policy_raw.replacen("\"1.151.0\"", "\"1.152.0\"", 1);
    assert_ne!(policy_raw, mutated_policy, "vscodeVersion replaced");
    fs::write(&policy_path, mutated_policy).expect("write mutated policy");

    let catalog_base = load_from_dir(tmp_base.path()).expect("load catalog with bumped policy");
    let base_report = validate_repository(&catalog_base);
    assert!(
        !base_report.is_ok(),
        "stale inventory baseline must fail validation"
    );
    assert!(
        base_report.violations.iter().any(|v| {
            v.message.contains("baselineVersion")
                && v.message.contains("1.151.0")
                && v.message.contains("1.152.0")
        }),
        "expected baseline mismatch violation; got: {:?}",
        base_report.violations
    );
}

#[test]
fn dev_validate_unknown_pack_key_warns_when_incomplete_and_fails_when_complete() {
    let tmp = copy_v2_catalog_to_temp();
    let rust_pack_path = tmp.path().join("packs/rust.jsonc");
    let rust_raw = fs::read_to_string(&rust_pack_path).expect("read rust pack");
    let needle = "\"rust-analyzer.check.command\":";
    assert!(
        rust_raw.contains(needle),
        "rust pack contains check.command"
    );
    let mutated_rust = rust_raw.replacen(
        needle,
        "\"rust-analyzer.noSuchSetting\": true,\n      \"rust-analyzer.check.command\":",
        1,
    );
    fs::write(&rust_pack_path, mutated_rust).expect("write mutated rust pack");

    let mut catalog = load_from_dir(tmp.path()).expect("load temp catalog");
    let inv = catalog
        .settings_inventory
        .clone()
        .expect("settings inventory loaded");

    // 1. Incomplete coverage (default repo has 1 unlocked Tier 3 uncovered extension):
    //    unknown pack key produces a warning, not a failure.
    let incomplete_audit = audit_settings_inventory(&catalog, &inv);
    assert!(!incomplete_audit.pack_coverage_complete);
    assert!(
        incomplete_audit.violations.is_empty(),
        "incomplete coverage must stay in warning mode: {:?}",
        incomplete_audit.violations
    );
    assert!(
        incomplete_audit.warnings.iter().any(|w| {
            w.message.contains("pack 'rust'") && w.message.contains("rust-analyzer.noSuchSetting")
        }),
        "expected warning naming pack 'rust' and 'rust-analyzer.noSuchSetting'; got: {:?}",
        incomplete_audit.warnings
    );

    // 2. Complete coverage: cover every remaining pack extension in memory, reseal digest,
    //    and confirm the exact same unknown key becomes a hard validation failure.
    let mut complete_inv = inv;
    let pack_ext_ids: BTreeSet<String> = catalog
        .modules
        .values()
        .flat_map(|m| {
            m.manifest
                .extensions
                .workspace
                .iter()
                .chain(m.manifest.extensions.profile.iter())
        })
        .map(|id| id.to_ascii_lowercase())
        .collect();
    let stub_sha = Sha256Hex::try_new("a".repeat(64)).expect("valid sha256");
    for ext_id in &pack_ext_ids {
        if !complete_inv.extensions.contains_key(ext_id) {
            complete_inv.uncovered_extensions.remove(ext_id);
            complete_inv.extensions.insert(
                ext_id.clone(),
                InventoryExtensionRecord {
                    keybinding_commands: Vec::new(),
                    keybindings: Vec::new(),
                    manifest_sha256: stub_sha.clone(),
                    settings: BTreeMap::new(),
                    source: "installed-extension".to_string(),
                    tier: 3,
                    version: "1.0.0".to_string(),
                },
            );
        }
    }
    complete_inv.seal_content_sha256().expect("reseal digest");
    catalog.settings_inventory = Some(complete_inv);

    let full_report = validate_repository(&catalog);
    assert!(
        !full_report.is_ok(),
        "complete coverage must fail validation on unknown pack key"
    );
    assert!(
        full_report.violations.iter().any(|v| {
            v.message.contains("pack 'rust'") && v.message.contains("rust-analyzer.noSuchSetting")
        }),
        "expected violation naming pack 'rust' and 'rust-analyzer.noSuchSetting'; got: {:?}",
        full_report.violations
    );
}

#[test]
fn doctor_host_vscode_version_skew_evaluates_boundaries_and_stubbed_cli() {
    assert_eq!(MAX_ALLOWED_VSCODE_MINOR_DRIFT, 4);

    // In-range boundaries (+/- 4 minors) pass.
    for host_ver in ["1.147.0", "1.151.0", "1.155.0"] {
        let (sev, msg) =
            evaluate_vscode_version_skew(host_ver, "1.151.0").expect("valid semver comparison");
        assert_eq!(
            sev,
            CheckSeverity::Pass,
            "expected pass for {host_ver}: {msg}"
        );
    }

    // > 4 minors ahead warns and names both versions.
    let (sev_ahead, msg_ahead) =
        evaluate_vscode_version_skew("1.156.0", "1.151.0").expect("ahead comparison");
    assert_eq!(sev_ahead, CheckSeverity::Warn);
    assert!(msg_ahead.contains("1.156.0") && msg_ahead.contains("1.151.0"));

    // > 4 minors behind warns and names both versions.
    let (sev_behind, msg_behind) =
        evaluate_vscode_version_skew("1.146.0", "1.151.0").expect("behind comparison");
    assert_eq!(sev_behind, CheckSeverity::Warn);
    assert!(msg_behind.contains("1.146.0") && msg_behind.contains("1.151.0"));

    // Major bump ahead warns and names both versions.
    let (sev_major, msg_major) =
        evaluate_vscode_version_skew("2.0.0", "1.151.0").expect("major comparison");
    assert_eq!(sev_major, CheckSeverity::Warn);
    assert!(msg_major.contains("2.0.0") && msg_major.contains("1.151.0"));

    // End-to-end CLI verification with stubbed `code --version`.
    #[cfg(unix)]
    {
        let tmp = TempDir::new().expect("temp dir");
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("vscode-data");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        fs::create_dir_all(data_dir.join("User")).expect("mkdir User");
        fs::write(
            data_dir.join("User/settings.json"),
            r#"{"extensions.autoUpdate": false, "extensions.autoCheckUpdates": false, "security.workspace.trust.enabled": true, "security.workspace.trust.untrustedFiles": "prompt", "extensions.verifySignature": true}"#,
        )
        .expect("write default settings");
        write_executable_script(
            &bin_dir.join("code"),
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf '1.156.0\\nabcdef0\\narm64\\n'; exit 0; fi\nexit 0\n",
        );

        let path_env = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new(vsp_bin())
            .args([
                "--catalog",
                ".",
                "doctor",
                "--json",
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8 path"),
            ])
            .current_dir(repo_root())
            .env("PATH", &path_env)
            .env("VSP_TEST_HOST_OS", "macos:15.3:arm64")
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run vsp doctor with skewed code stub");
        assert!(
            out.status.success(),
            "non-strict doctor should exit 0 on skew warning; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: Value = serde_json::from_slice(&out.stdout).expect("doctor json");
        let checks = report["checks"].as_array().expect("checks array");
        assert!(
            checks.iter().any(|c| {
                c["category"] == "code"
                    && c["severity"] == "warn"
                    && c["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("1.156.0") && m.contains("1.151.0"))
            }),
            "expected VS Code skew warning in doctor JSON: {checks:?}"
        );

        let strict_out = Command::new(vsp_bin())
            .args([
                "--catalog",
                ".",
                "doctor",
                "--strict",
                "--json",
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8 path"),
            ])
            .current_dir(repo_root())
            .env("PATH", &path_env)
            .env("VSP_TEST_HOST_OS", "macos:15.3:arm64")
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run vsp doctor --strict with skewed code stub");
        assert_eq!(
            strict_out.status.code(),
            Some(1),
            "--strict doctor must fail on >4 minor skew warning"
        );
    }
}

#[test]
fn doctor_host_os_support_reports_supported_and_unsupported_releases() {
    // Supported releases pass.
    for spec in [
        "macos:15.3:arm64",
        "macos:26.1:arm64",
        "linux:ubuntu-24.04:x86_64",
        "windows:10.0.22631:x86_64",
    ] {
        let info = HostOsInfo::parse_spec(spec).expect("valid host spec");
        let (sev, msg) = evaluate_host_os_support(&info, "1.151.0");
        assert_eq!(sev, CheckSeverity::Pass, "expected pass for {spec}: {msg}");
    }

    // Unsupported releases warn and name both OS release and last supported VS Code version.
    for (spec, expected_release, expected_last_ver) in [
        ("macos:14.7:arm64", "14.7", "1.150"),
        ("macos:13.6:x86_64", "13.6", "1.150"),
        ("macos:12.7:arm64", "12.7", "1.116"),
        ("linux:ubuntu-24.04:armv7l", "armv7l", "1.150"),
        ("linux:glibc-2.27:x86_64", "glibc-2.27", "1.85"),
        ("windows:6.3:x86_64", "6.3", "1.85"),
    ] {
        let info = HostOsInfo::parse_spec(spec).expect("valid host spec");
        let (sev, msg) = evaluate_host_os_support(&info, "1.151.0");
        assert_eq!(sev, CheckSeverity::Warn, "expected warn for {spec}: {msg}");
        assert!(
            msg.contains(expected_release) && msg.contains(expected_last_ver),
            "expected '{expected_release}' and '{expected_last_ver}' in '{msg}'"
        );
    }

    // Library API (`run_doctor_with_host`) with explicit supported vs unsupported host OS.
    let catalog = load_embedded().expect("embedded catalog");
    let unsupported = HostOsInfo::parse_spec("macos:14.7:arm64").expect("host info");
    let report = run_doctor_with_host(&catalog, None, false, None, Some(&unsupported));
    assert!(
        report.checks.iter().any(|c| {
            c.category == DoctorCategory::Host
                && c.severity == CheckSeverity::Warn
                && c.message.contains("14.7")
                && c.message.contains("1.150")
        }),
        "expected unsupported macOS 14.7 warning in doctor report: {:?}",
        report.checks
    );

    let supported = HostOsInfo::parse_spec("macos:15.3:arm64").expect("host info");
    let ok_report = run_doctor_with_host(&catalog, None, false, None, Some(&supported));
    assert!(
        ok_report.checks.iter().any(|c| {
            c.category == DoctorCategory::Host
                && c.severity == CheckSeverity::Pass
                && c.message.contains("15.3")
        }),
        "expected supported macOS 15.3 pass in doctor report: {:?}",
        ok_report.checks
    );

    // End-to-end CLI verification with `VSP_TEST_HOST_OS`.
    #[cfg(unix)]
    {
        let tmp = TempDir::new().expect("temp dir");
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("vscode-data");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        fs::create_dir_all(data_dir.join("User")).expect("mkdir User");
        fs::write(
            data_dir.join("User/settings.json"),
            r#"{"extensions.autoUpdate": false, "extensions.autoCheckUpdates": false, "security.workspace.trust.enabled": true, "security.workspace.trust.untrustedFiles": "prompt", "extensions.verifySignature": true}"#,
        )
        .expect("write default settings");
        write_executable_script(
            &bin_dir.join("code"),
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf '1.151.0\\nabcdef0\\narm64\\n'; exit 0; fi\nexit 0\n",
        );

        let path_env = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new(vsp_bin())
            .args([
                "--catalog",
                ".",
                "doctor",
                "--json",
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8 path"),
            ])
            .current_dir(repo_root())
            .env("PATH", &path_env)
            .env("VSP_TEST_HOST_OS", "macos:14.7:arm64")
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run vsp doctor with unsupported macOS 14.7");
        assert!(
            out.status.success(),
            "non-strict doctor exits 0 on unsupported OS warning; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: Value = serde_json::from_slice(&out.stdout).expect("doctor json");
        let checks = parsed["checks"].as_array().expect("checks");
        assert!(checks.iter().any(|c| {
            c["category"] == "host"
                && c["severity"] == "warn"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("14.7") && m.contains("1.150"))
        }));

        let strict_out = Command::new(vsp_bin())
            .args([
                "--catalog",
                ".",
                "doctor",
                "--strict",
                "--json",
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8 path"),
            ])
            .current_dir(repo_root())
            .env("PATH", &path_env)
            .env("VSP_TEST_HOST_OS", "macos:14.7:arm64")
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run vsp doctor --strict with unsupported macOS 14.7");
        assert_eq!(strict_out.status.code(), Some(1));
    }
}
