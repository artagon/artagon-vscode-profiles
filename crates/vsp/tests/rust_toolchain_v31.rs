//! Integration tests for Wave 2.2 (`T2.2` / `adopt-*` Group 4: Rust Toolchain Refinements):
//! - `pinnedByIntent` pack schema validation & `WorkspaceCatalog::pinned_by_intent_for_pack`
//! - Inventory-backed redundant default-valued key lint in `audit_settings_inventory` /
//!   `validate_repository`
//! - `rust` pack profile-layer vs workspace-layer refinements (hover detail, inlay/highlight,
//!   completion/reference filtering, `closureCaptureHints` in place, `customLabels.patterns`,
//!   Coverage Gutters lookup path & `rust: coverage` task)
//! - Unwanted extension `swellaby.vscode-rust-test-adapter` planning
//! - Verification of all 12 large-workspace tunables + `rust-analyzer.cargo.features` override
//!   examples documented in `docs/rust.md`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::model::UxPreset;
use vsp::plan::{compute_plan, ExtensionChangeKind, PlanOptions};
use vsp::policy::{audit_settings_inventory, validate_repository};
use vsp::resolver::{compile_settings, resolve_profile_recipe, SettingsScope};
use vsp::schema_loader::{embedded_snapshot_files, load_embedded, load_from_snapshot};
use vsp::user_config::{apply_user_config, parse_user_config};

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

fn load_mutated_snapshot(
    files: &BTreeMap<String, Vec<u8>>,
) -> vsp::exit_codes::VspResult<vsp::model::WorkspaceCatalog> {
    load_from_snapshot(PathBuf::from("<test>"), files).map(|loaded| loaded.catalog)
}

#[test]
fn group4_pinned_by_intent_schema_validation_and_redundancy_lint() {
    let catalog = load_embedded().expect("embedded catalog");
    let inv = catalog
        .settings_inventory
        .as_ref()
        .expect("settings inventory embedded");

    // 1. Shipped `rust` pack pins `rust-analyzer.diagnostics.experimental.enable` with a reason
    //    and has zero redundant default-valued keys.
    let pinned = catalog
        .pinned_by_intent_for_pack("rust")
        .expect("rust pack declares pinnedByIntent");
    let reason = pinned
        .get("rust-analyzer.diagnostics.experimental.enable")
        .expect("diagnostics.experimental.enable pinned");
    assert!(
        !reason.trim().is_empty(),
        "pinnedByIntent reason must be non-empty"
    );

    let audit = audit_settings_inventory(&catalog, inv);
    assert!(
        audit.redundant_keys.is_empty(),
        "shipped rust pack must have zero redundant keys; got: {:?}",
        audit.redundant_keys
    );
    assert!(
        audit.violations.is_empty(),
        "shipped inventory audit must have zero violations; got: {:?}",
        audit.violations
    );

    // 2. Empty reason in `pinnedByIntent` is rejected at schema load time (exit 4).
    let mut empty_reason_files = clone_embedded_map();
    let mut rust_doc = strip_jsonc_to_value(&empty_reason_files["packs/rust.jsonc"]);
    rust_doc["pinnedByIntent"]["rust-analyzer.diagnostics.experimental.enable"] = json!("   ");
    empty_reason_files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser"),
    );
    let err = load_mutated_snapshot(&empty_reason_files)
        .expect_err("empty pinnedByIntent reason must fail");
    assert_eq!(err.exit_code().as_i32(), 4);
    assert!(
        err.to_string().contains("pinnedByIntent") && err.to_string().contains("non-empty reason"),
        "unexpected error: {err}"
    );

    // 3. Stale `pinnedByIntent` key not set in settings.workspace or settings.profile fails (exit 4).
    let mut stale_pin_files = clone_embedded_map();
    let mut rust_doc = strip_jsonc_to_value(&stale_pin_files["packs/rust.jsonc"]);
    rust_doc["pinnedByIntent"]["rust-analyzer.cachePriming.numThreads"] =
        json!("Not set in workspace/profile");
    stale_pin_files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser"),
    );
    let err = load_mutated_snapshot(&stale_pin_files)
        .expect_err("pinnedByIntent for unset key must fail");
    assert_eq!(err.exit_code().as_i32(), 4);
    assert!(
        err.to_string()
            .contains("rust-analyzer.cachePriming.numThreads")
            && err.to_string().contains("not set"),
        "unexpected error: {err}"
    );

    // 4. Adding a redundant default-valued key (`cachePriming.numThreads: "physical"`) without
    //    `pinnedByIntent` fails `audit_settings_inventory` and `validate_repository`.
    let mut redundant_files = clone_embedded_map();
    let mut rust_doc = strip_jsonc_to_value(&redundant_files["packs/rust.jsonc"]);
    rust_doc["settings"]["workspace"]["rust-analyzer.cachePriming.numThreads"] = json!("physical");
    redundant_files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser"),
    );
    let redundant_cat = load_mutated_snapshot(&redundant_files).expect("schema load succeeds");
    let redundant_inv = redundant_cat
        .settings_inventory
        .as_ref()
        .expect("inventory");
    let redundant_audit = audit_settings_inventory(&redundant_cat, redundant_inv);
    assert!(
        redundant_audit
            .redundant_keys
            .iter()
            .any(|(p, k)| p == "rust" && k == "rust-analyzer.cachePriming.numThreads"),
        "expected redundant_keys hit; got: {:?}",
        redundant_audit.redundant_keys
    );
    assert!(
        redundant_audit.violations.iter().any(|v| {
            v.message.contains("redundant")
                && v.message.contains("rust-analyzer.cachePriming.numThreads")
        }),
        "expected redundancy violation; got: {:?}",
        redundant_audit.violations
    );
    let repo_report = validate_repository(&redundant_cat);
    assert!(
        !repo_report.is_ok(),
        "validate_repository must fail on redundant rust key"
    );

    // 5. Declaring that key in `pinnedByIntent` with a reason accepts it cleanly.
    rust_doc["pinnedByIntent"]["rust-analyzer.cachePriming.numThreads"] =
        json!("Explicitly pin physical thread count for test verification");
    redundant_files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser"),
    );
    let pinned_cat = load_mutated_snapshot(&redundant_files).expect("pinned schema load");
    let pinned_inv = pinned_cat.settings_inventory.as_ref().expect("inventory");
    let pinned_audit = audit_settings_inventory(&pinned_cat, pinned_inv);
    assert!(
        pinned_audit.redundant_keys.is_empty(),
        "pinned key must not be reported redundant: {:?}",
        pinned_audit.redundant_keys
    );
    assert!(
        pinned_audit.violations.is_empty(),
        "pinned key must have zero violations: {:?}",
        pinned_audit.violations
    );

    // 6. Dropping `pinnedByIntent` entirely from `packs/rust.jsonc` fails on
    //    `rust-analyzer.diagnostics.experimental.enable`.
    let mut unpinned_files = clone_embedded_map();
    let mut rust_doc = strip_jsonc_to_value(&unpinned_files["packs/rust.jsonc"]);
    rust_doc
        .as_object_mut()
        .expect("object")
        .remove("pinnedByIntent");
    unpinned_files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser"),
    );
    let unpinned_cat = load_mutated_snapshot(&unpinned_files).expect("schema load");
    let unpinned_inv = unpinned_cat.settings_inventory.as_ref().expect("inventory");
    let unpinned_audit = audit_settings_inventory(&unpinned_cat, unpinned_inv);
    assert!(
        unpinned_audit
            .redundant_keys
            .iter()
            .any(|(p, k)| p == "rust" && k == "rust-analyzer.diagnostics.experimental.enable"),
        "removing pinnedByIntent must catch diagnostics.experimental.enable; got: {:?}",
        unpinned_audit.redundant_keys
    );
}

#[test]
fn group4_rust_pack_layering_refinements_tab_labels_and_coverage_task() {
    let catalog = load_embedded().expect("embedded catalog");
    let rust_def = catalog.modules.get("rust").expect("rust module");

    let resolved =
        resolve_profile_recipe(&catalog, "rust", &[], &[], Some(UxPreset::Default), None)
            .expect("resolve rust");
    let ws_settings =
        compile_settings(&catalog, SettingsScope::Workspace, &resolved, None).expect("ws settings");
    let prof_settings =
        compile_settings(&catalog, SettingsScope::Profile, &resolved, None).expect("prof settings");

    // 1. All 11 profile-layer refinements must be present in profile and absent from workspace.
    let expected_profile_keys: &[(&str, Value)] = &[
        ("rust-analyzer.hover.maxSubstitutionLength", json!(40)),
        ("rust-analyzer.hover.show.fields", json!(10)),
        ("rust-analyzer.hover.show.enumVariants", json!(10)),
        ("rust-analyzer.hover.show.traitAssocItems", json!(10)),
        ("rust-analyzer.hover.memoryLayout.niches", json!(true)),
        (
            "rust-analyzer.inlayHints.rangeExclusiveHints.enable",
            json!(true),
        ),
        (
            "rust-analyzer.inlayHints.parameterHints.missingArguments.enable",
            json!(true),
        ),
        (
            "rust-analyzer.inlayHints.typeHints.hideClosureParameter",
            json!(true),
        ),
        (
            "rust-analyzer.semanticHighlighting.punctuation.separate.macro.bang",
            json!(true),
        ),
        ("rust-analyzer.completion.hideDeprecated", json!(true)),
        ("rust-analyzer.references.excludeTests", json!(true)),
    ];
    for (key, expected) in expected_profile_keys {
        assert_eq!(
            prof_settings.get(*key),
            Some(expected),
            "profile settings missing {key}={expected}"
        );
        assert!(
            !ws_settings.contains_key(*key),
            "workspace settings must not contain profile-layer refinement {key}"
        );
    }

    // 2. Distinct tab labels for mod.rs, lib.rs, and main.rs live in profile layer only.
    let labels = prof_settings
        .get("workbench.editor.customLabels.patterns")
        .and_then(Value::as_object)
        .expect("customLabels.patterns in profile");
    assert_eq!(labels.get("**/mod.rs"), Some(&json!("${dirname}/mod.rs")));
    assert_eq!(
        labels.get("**/*/src/lib.rs"),
        Some(&json!("${dirname(1)}/lib.rs"))
    );
    assert_eq!(labels.get("**/lib.rs"), Some(&json!("${dirname}/lib.rs")));
    assert_eq!(
        labels.get("**/*/src/main.rs"),
        Some(&json!("${dirname(1)}/main.rs"))
    );
    assert_eq!(labels.get("**/main.rs"), Some(&json!("${dirname}/main.rs")));
    assert!(
        !ws_settings.contains_key("workbench.editor.customLabels.patterns"),
        "customLabels.patterns must stay in profile layer"
    );

    // 3. Existing workspace key `closureCaptureHints` changed in place to `true` and absent from profile.
    assert_eq!(
        ws_settings.get("rust-analyzer.inlayHints.closureCaptureHints.enable"),
        Some(&json!(true))
    );
    assert!(
        !rust_def
            .profile_settings
            .as_ref()
            .expect("rust profile settings")
            .contains_key("rust-analyzer.inlayHints.closureCaptureHints.enable"),
        "closureCaptureHints must not be duplicated into profile block"
    );

    // 4. Coverage Gutters lookup path and `rust: coverage` task.
    assert_eq!(
        ws_settings.get("coverage-gutters.manualCoverageFilePaths"),
        Some(&json!(["target/lcov.info"]))
    );
    let tasks = rust_def
        .tasks_doc
        .as_ref()
        .and_then(|v| v.get("tasks"))
        .and_then(Value::as_array)
        .expect("rust tasks array");
    assert!(
        tasks.iter().any(|t| {
            t.get("label") == Some(&json!("rust: coverage"))
                && t.get("command")
                    == Some(&json!(
                        "cargo llvm-cov --workspace --all-features --lcov --output-path target/lcov.info"
                    ))
        }),
        "expected rust: coverage task in rust pack tasks; got: {tasks:?}"
    );

    // 5. None of the 12 large-workspace tunables or unvalidated keys appears in `packs/rust.jsonc`.
    let forbidden_in_baseline = [
        "rust-analyzer.procMacro.processes",
        "rust-analyzer.check.workspace",
        "rust-analyzer.check.targets",
        "rust-analyzer.check.overrideCommand",
        "rust-analyzer.check.invocationStrategy",
        "rust-analyzer.check.ignore",
        "rust-analyzer.diagnostics.warningsAsHint",
        "rust-analyzer.cargo.cfgs",
        "rust-analyzer.cargo.extraEnv",
        "rust-analyzer.files.exclude",
        "rust-analyzer.vfs.extraIncludes",
        "rust-analyzer.imports.granularity.enforce",
        // Rejected Group 6 keys must stay out of baseline (rust-analyzer.testExplorer validated in 6.3 / adopted in 7.4).
        "rust-analyzer.completion.termSearch.enable",
        "rust-analyzer.typing.triggerChars",
        "lldb.launch.sourceMap",
    ];
    let rust_ws = rust_def.workspace_settings.as_ref().expect("rust ws");
    let rust_prof = rust_def.profile_settings.as_ref().expect("rust prof");
    for key in forbidden_in_baseline {
        assert!(
            !rust_ws.contains_key(key) && !rust_prof.contains_key(key),
            "baseline rust pack must not set {key}"
        );
    }
}

#[test]
fn group4_swellaby_rust_test_adapter_flagged_unwanted_in_plan() {
    let catalog = load_embedded().expect("embedded catalog");
    assert!(
        catalog
            .extensions
            .extensions
            .contains_key("swellaby.vscode-rust-test-adapter"),
        "swellaby.vscode-rust-test-adapter must be cataloged"
    );

    // 1. Workspace plan marks `swellaby.vscode-rust-test-adapter` as Unwant.
    let sb = TempDir::new().expect("sandbox");
    let ws = sb.path().join("rust-ws");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("Cargo.toml");

    let ws_plan = compute_plan(
        &catalog,
        &PlanOptions {
            workspace_path: Some(ws),
            ..Default::default()
        },
    )
    .expect("compute workspace plan");
    assert!(
        ws_plan.extension_changes.iter().any(|c| {
            c.id == "swellaby.vscode-rust-test-adapter" && c.action == ExtensionChangeKind::Unwant
        }),
        "expected swellaby.vscode-rust-test-adapter Unwant in workspace plan; got: {:?}",
        ws_plan.extension_changes
    );

    // 2. Profile diff with `--prune` plans Uninstall when `swellaby.vscode-rust-test-adapter` is installed.
    let data_dir = sb.path().join("vscode-data");
    let gs = data_dir.join("User/globalStorage");
    fs::create_dir_all(&gs).expect("mkdir globalStorage");
    fs::write(
        gs.join("storage.json"),
        r#"{"userDataProfiles":[{"name":"rust","location":"rust-loc"}]}"#,
    )
    .expect("storage.json");
    let prof_dir = data_dir.join("User/profiles/rust-loc");
    fs::create_dir_all(&prof_dir).expect("mkdir prof_dir");
    fs::write(prof_dir.join("settings.json"), "{}\n").expect("settings.json");

    let bin_dir = sb.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let code_stub = bin_dir.join("code");
    fs::write(
        &code_stub,
        "#!/bin/sh\ncase \"$*\" in\n  *--list-extensions*) echo \"swellaby.vscode-rust-test-adapter\" ;;\nesac\nexit 0\n",
    )
    .expect("write code stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&code_stub, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let vsp_bin = env!("CARGO_BIN_EXE_vsp");
    let out = Command::new(vsp_bin)
        .env("HOME", sb.path())
        .env("XDG_CONFIG_HOME", sb.path().join("xdg-cfg"))
        .env("XDG_DATA_HOME", sb.path().join("xdg-data"))
        .env("XDG_STATE_HOME", sb.path().join("xdg-state"))
        .env("PATH", &bin_dir)
        .args([
            "--vscode-data-dir",
            data_dir.to_str().expect("utf8"),
            "diff",
            "-p",
            "rust",
            "--prune",
            "--json",
        ])
        .output()
        .expect("run vsp diff -p rust --prune --json");
    assert!(
        out.status.success(),
        "vsp diff -p rust --prune failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).expect("json");
    let changes = val["extension_changes"]
        .as_array()
        .expect("extension_changes array");
    assert!(
        changes.iter().any(|c| {
            c["id"] == json!("swellaby.vscode-rust-test-adapter")
                && c["action"] == json!("uninstall")
        }),
        "expected uninstall for swellaby.vscode-rust-test-adapter; got: {changes:?}"
    );
}

#[test]
fn group4_docs_rust_md_covers_all_tunables_and_examples_pass_vsp_diff() {
    let root = repo_root();
    let docs_md = fs::read_to_string(root.join("docs/rust.md")).expect("read docs/rust.md");

    // 1. Verify docs/rust.md documents all 12 large-workspace tunables, `cargo.features` override,
    //    and workspace symbol `#` and `*` suffixes.
    let required_doc_tokens = [
        "rust-analyzer.cargo.features",
        "mutually exclusive",
        "rust-analyzer.procMacro.processes",
        "rust-analyzer.check.workspace",
        "rust-analyzer.check.targets",
        "rust-analyzer.check.overrideCommand",
        "rust-analyzer.check.invocationStrategy",
        "rust-analyzer.check.ignore",
        "rust-analyzer.diagnostics.warningsAsHint",
        "rust-analyzer.cargo.cfgs",
        "rust-analyzer.cargo.extraEnv",
        "rust-analyzer.files.exclude",
        "rust-analyzer.vfs.extraIncludes",
        "rust-analyzer.imports.granularity.enforce",
        "`foo#`",
        "`Foo*`",
        "`foo#*`",
    ];
    for tok in required_doc_tokens {
        assert!(docs_md.contains(tok), "docs/rust.md must document {tok:?}");
    }

    // 2. Verify every documented user-config example applies cleanly on top of `rust` AND passes
    //    `vsp diff --workspace` on a Cargo workspace fixture.
    let base_catalog = load_embedded().expect("embedded catalog");
    let examples: &[(&str, Value)] = &[
        ("rust-analyzer.cargo.features", json!(["runtime-tokio"])),
        ("rust-analyzer.procMacro.processes", json!(4)),
        ("rust-analyzer.check.workspace", json!(false)),
        (
            "rust-analyzer.check.targets",
            json!(["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"]),
        ),
        (
            "rust-analyzer.check.overrideCommand",
            json!(["cargo", "clippy", "--workspace", "--message-format=json"]),
        ),
        ("rust-analyzer.check.invocationStrategy", json!("once")),
        ("rust-analyzer.check.ignore", json!(["dead_code"])),
        (
            "rust-analyzer.diagnostics.warningsAsHint",
            json!(["unused_variables"]),
        ),
        (
            "rust-analyzer.cargo.cfgs",
            json!(["debug_assertions", "miri", "tokio_unstable"]),
        ),
        (
            "rust-analyzer.cargo.extraEnv",
            json!({ "CARGO_PROFILE_DEV_DEBUG": "line-tables-only" }),
        ),
        (
            "rust-analyzer.files.exclude",
            json!(["vendor", "third_party/big"]),
        ),
        ("rust-analyzer.vfs.extraIncludes", json!(["generated/src"])),
        ("rust-analyzer.imports.granularity.enforce", json!(true)),
    ];

    let sb = TempDir::new().expect("sandbox");
    let ws = sb.path().join("rust-ws");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("Cargo.toml");

    let vsp_bin = env!("CARGO_BIN_EXE_vsp");
    for (idx, (key, value)) in examples.iter().enumerate() {
        let cfg_doc = json!({
            "version": 1,
            "profiles": {
                "rust-tuned": {
                    "extends": "rust",
                    "overrides": {
                        (*key): value
                    }
                }
            }
        });
        let cfg_str = serde_json::to_string_pretty(&cfg_doc).expect("ser");
        let parsed =
            parse_user_config(&cfg_str, Path::new("<example>")).expect("parse user config");
        let mut catalog = base_catalog.clone();
        let _overlay = apply_user_config(&mut catalog, &parsed).expect("apply user config");
        assert_eq!(
            catalog
                .profiles
                .get("rust-tuned")
                .expect("rust-tuned recipe")
                .overrides
                .profile
                .get(*key),
            Some(value),
            "override {key} must be preserved on rust-tuned profile"
        );

        let cfg_path = sb.path().join(format!("config-{idx}.jsonc"));
        fs::write(&cfg_path, &cfg_str).expect("write cfg");
        let out = Command::new(vsp_bin)
            .env("HOME", sb.path())
            .env("XDG_CONFIG_HOME", sb.path().join("xdg-cfg"))
            .env("XDG_DATA_HOME", sb.path().join("xdg-data"))
            .env("XDG_STATE_HOME", sb.path().join("xdg-state"))
            .args([
                "--config",
                cfg_path.to_str().expect("utf8"),
                "diff",
                "--workspace",
                ws.to_str().expect("utf8"),
            ])
            .output()
            .expect("run vsp diff --workspace");
        assert!(
            out.status.success(),
            "vsp diff --workspace failed for {key} (status={}):\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
