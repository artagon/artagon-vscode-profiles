//! Wave 4A tests: `garde::Validate`-backed discriminated engine request models
//! (`ValidatedPlanRequest`, `ValidatedSyncRequest`, `ValidatedOpenRequest`), exhaustive selector
//! conflict matrix, upfront exit-`5` `ProfileName` rejection, typed `RawBundleImportDto`
//! (`serde_path_to_error` + `DefaultOnNull` + `TryFrom`), `LockStatus` (Option A) and
//! `SyncReportKind` wire snapshots, and Draft 2020-12 `schemars::schema_for!(Plan)`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use schemars::schema_for;
use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::exit_codes::ExitCode;
use vsp::model::{AiMode, UxPreset};
use vsp::open::{run_open_report, run_use, OpenOptions, OpenTarget, ValidatedOpenRequest};
use vsp::plan::{
    compute_plan, compute_plan_with_extras, validate_selector_combination, ExtensionChange,
    ExtensionChangeKind, LockStatus, Plan, PlanExtras, PlanOptions, PlanScopeKind, PlanTarget,
    PlanTargetSummary, SelectorKinds, SettingChange, SettingChangeKind, ValidatedPlanRequest,
};
use vsp::resolver::export_profiles;
use vsp::schema_loader::{load_embedded, LockEntry, LockTargetDigest, Tier1Lock, Tier2Lock};
use vsp::sync::{
    prepare_bundle_import, run_sync, ParsedBundleImport, PruneMode, RawBundleImportDto,
    SyncOptions, SyncReport, SyncReportKind, SyncTarget, ValidatedSyncRequest,
};
use vsp::types::{HostPlatform, MarketplaceVsixUrl, SemverVersion, Sha256Hex, TargetPlatform};
use vsp::user_config::{apply_user_config, parse_user_config};

// ---------------------------------------------------------------------------
// 1. Exhaustive Selector Conflict Matrix (`SelectorKinds`, Plan, Sync, Open)
// ---------------------------------------------------------------------------

#[test]
fn selector_kinds_exhaustive_32_state_conflict_matrix() {
    for mask in 0u8..32 {
        let workspace = (mask & 0b00001) != 0;
        let profile = (mask & 0b00010) != 0;
        let user = (mask & 0b00100) != 0;
        let from_bundle = (mask & 0b01000) != 0;
        let all = (mask & 0b10000) != 0;

        let kinds = SelectorKinds {
            workspace,
            profile,
            user,
            from_bundle,
            all,
        };

        let expected_ok = if all {
            !(workspace || profile || from_bundle || user)
        } else if from_bundle {
            !(workspace || user)
        } else if workspace {
            !(user || profile)
        } else {
            !(user && profile)
        };

        let res = validate_selector_combination(kinds);
        if expected_ok {
            assert!(
                res.is_ok(),
                "expected mask {mask:05b} ({kinds:?}) to succeed, got: {res:?}"
            );
        } else {
            let err = res.expect_err(&format!(
                "expected mask {mask:05b} ({kinds:?}) to fail selector validation"
            ));
            assert_eq!(
                err.exit_code(),
                ExitCode::UsageOrConfig,
                "mask {mask:05b} ({kinds:?}) must exit 4, got: {err}"
            );
            let msg = err.to_string();
            if all {
                assert!(
                    msg.contains(
                        "--all cannot be combined with workspace, --profile, --from, or --user"
                    ),
                    "mask {mask:05b}: {msg}"
                );
            } else if from_bundle {
                assert!(
                    msg.contains("--from cannot be combined with workspace path or --user"),
                    "mask {mask:05b}: {msg}"
                );
            } else if workspace && user {
                assert!(
                    msg.contains("cannot combine workspace path with --user"),
                    "mask {mask:05b}: {msg}"
                );
            } else if workspace && profile {
                assert!(
                    msg.contains("cannot combine workspace path with -p/--profile"),
                    "mask {mask:05b}: {msg}"
                );
            } else {
                assert!(
                    msg.contains("cannot combine --user with -p/--profile"),
                    "mask {mask:05b}: {msg}"
                );
            }
        }
    }
}

#[test]
fn validated_plan_request_selector_matrix_and_extras() {
    // Missing selector -> exit 4.
    let missing = ValidatedPlanRequest::try_from(&PlanOptions::default())
        .expect_err("empty PlanOptions must fail");
    assert_eq!(missing.exit_code(), ExitCode::UsageOrConfig);
    assert!(missing
        .to_string()
        .contains("explicit target selector required"));

    // All contradictory selector pairs -> exit 4.
    let conflicts = [
        PlanOptions {
            workspace_path: Some(PathBuf::from(".")),
            user: true,
            ..Default::default()
        },
        PlanOptions {
            workspace_path: Some(PathBuf::from(".")),
            profile: Some("rust".to_string()),
            ..Default::default()
        },
        PlanOptions {
            user: true,
            profile: Some("rust".to_string()),
            ..Default::default()
        },
        PlanOptions {
            workspace_path: Some(PathBuf::from("")),
            ..Default::default()
        },
    ];
    for (idx, opts) in conflicts.iter().enumerate() {
        let err = ValidatedPlanRequest::try_from(opts)
            .expect_err(&format!("plan conflict #{idx} must fail"));
        assert_eq!(
            err.exit_code(),
            ExitCode::UsageOrConfig,
            "plan conflict #{idx}: {err}"
        );
    }

    // Valid Workspace with preset + PlanExtras precedence.
    let ws_req = ValidatedPlanRequest::try_from((
        &PlanOptions {
            workspace_path: Some(PathBuf::from("./repo")),
            preset: Some("rust".to_string()),
            ux: Some(UxPreset::Crisp),
            ai: Some(AiMode::Copilot),
            ..Default::default()
        },
        &PlanExtras {
            prune: true,
            prune_mode: None,
            allow_unlocked: true,
        },
    ))
    .expect("valid workspace plan request");
    assert_eq!(
        ws_req.target,
        PlanTarget::Workspace {
            path: PathBuf::from("./repo"),
            preset: Some("rust".to_string()),
        }
    );
    assert_eq!(ws_req.target.scope_kind(), PlanScopeKind::Workspace);
    assert_eq!(ws_req.prune, Some(PruneMode::Retired));
    assert!(ws_req.allow_unlocked);

    // Valid Profile via `--preset` alone (profile name defaults to preset).
    let preset_only_req = ValidatedPlanRequest::try_from((
        &PlanOptions {
            preset: Some("rust".to_string()),
            ..Default::default()
        },
        &PlanExtras {
            prune: false,
            prune_mode: Some(PruneMode::Unmanaged),
            allow_unlocked: false,
        },
    ))
    .expect("valid preset-only profile plan request");
    match &preset_only_req.target {
        PlanTarget::Profile { name, preset } => {
            assert_eq!(name.as_str(), "rust");
            assert_eq!(preset.as_deref(), Some("rust"));
        }
        other => panic!("expected Profile target, got {other:?}"),
    }
    assert_eq!(preset_only_req.prune, Some(PruneMode::Unmanaged));

    // Valid User target with optional `--preset`.
    let user_req = ValidatedPlanRequest::try_from(&PlanOptions {
        user: true,
        preset: Some("biome".to_string()),
        ..Default::default()
    })
    .expect("valid user+preset plan request");
    assert_eq!(
        user_req.target,
        PlanTarget::User {
            preset: Some("biome".to_string()),
        }
    );
    assert_eq!(user_req.target.scope_kind(), PlanScopeKind::User);
}

#[test]
fn validated_sync_request_selector_and_extensions_only_matrix() {
    // Missing selector -> exit 4.
    let missing = ValidatedSyncRequest::try_from(&SyncOptions::default())
        .expect_err("empty SyncOptions must fail");
    assert_eq!(missing.exit_code(), ExitCode::UsageOrConfig);
    assert!(missing
        .to_string()
        .contains("vsp sync requires an explicit selector"));

    // All contradictory selector and `--extensions-only` combinations -> exit 4.
    let invalid_cases: Vec<(&str, SyncOptions)> = vec![
        (
            "all+workspace",
            SyncOptions {
                all: true,
                workspace_path: Some(PathBuf::from(".")),
                ..Default::default()
            },
        ),
        (
            "all+profile",
            SyncOptions {
                all: true,
                profile: Some("rust".to_string()),
                ..Default::default()
            },
        ),
        (
            "all+user",
            SyncOptions {
                all: true,
                user: true,
                ..Default::default()
            },
        ),
        (
            "all+bundle",
            SyncOptions {
                all: true,
                from_bundle: Some(PathBuf::from("a.code-profile")),
                ..Default::default()
            },
        ),
        (
            "bundle+workspace",
            SyncOptions {
                from_bundle: Some(PathBuf::from("a.code-profile")),
                workspace_path: Some(PathBuf::from(".")),
                ..Default::default()
            },
        ),
        (
            "bundle+user",
            SyncOptions {
                from_bundle: Some(PathBuf::from("a.code-profile")),
                user: true,
                ..Default::default()
            },
        ),
        (
            "workspace+user",
            SyncOptions {
                workspace_path: Some(PathBuf::from(".")),
                user: true,
                ..Default::default()
            },
        ),
        (
            "workspace+profile",
            SyncOptions {
                workspace_path: Some(PathBuf::from(".")),
                profile: Some("rust".to_string()),
                ..Default::default()
            },
        ),
        (
            "user+profile",
            SyncOptions {
                user: true,
                profile: Some("rust".to_string()),
                ..Default::default()
            },
        ),
        (
            "extensions-only+workspace",
            SyncOptions {
                workspace_path: Some(PathBuf::from(".")),
                extensions_only: true,
                ..Default::default()
            },
        ),
        (
            "extensions-only+user",
            SyncOptions {
                user: true,
                extensions_only: true,
                ..Default::default()
            },
        ),
        (
            "extensions-only+bundle",
            SyncOptions {
                from_bundle: Some(PathBuf::from("a.code-profile")),
                extensions_only: true,
                ..Default::default()
            },
        ),
        (
            "empty-workspace-path",
            SyncOptions {
                workspace_path: Some(PathBuf::from("")),
                ..Default::default()
            },
        ),
        (
            "empty-bundle-path",
            SyncOptions {
                from_bundle: Some(PathBuf::from("")),
                ..Default::default()
            },
        ),
    ];
    for (name, opts) in invalid_cases {
        let err = ValidatedSyncRequest::try_from(&opts)
            .expect_err(&format!("sync case '{name}' must fail"));
        assert_eq!(
            err.exit_code(),
            ExitCode::UsageOrConfig,
            "sync case '{name}' expected exit 4, got: {err}"
        );
    }

    // Valid discriminated variants:
    let ws = ValidatedSyncRequest::try_from(&SyncOptions {
        workspace_path: Some(PathBuf::from("./ws")),
        preset: Some("rust".to_string()),
        ..Default::default()
    })
    .expect("workspace sync");
    assert_eq!(
        ws.target,
        SyncTarget::Workspace {
            path: PathBuf::from("./ws"),
            preset: Some("rust".to_string()),
        }
    );

    let prof = ValidatedSyncRequest::try_from(&SyncOptions {
        profile: Some("My Rust".to_string()),
        preset: Some("rust".to_string()),
        extensions_only: true,
        compromised_only: false,
        ..Default::default()
    })
    .expect("profile sync");
    match prof.target {
        SyncTarget::Profile {
            name,
            preset,
            extensions_only,
            compromised_only,
        } => {
            assert_eq!(name.as_str(), "My Rust");
            assert_eq!(preset.as_deref(), Some("rust"));
            assert!(extensions_only);
            assert!(!compromised_only);
        }
        other => panic!("expected SyncTarget::Profile, got {other:?}"),
    }

    let user = ValidatedSyncRequest::try_from(&SyncOptions {
        user: true,
        preset: Some("biome".to_string()),
        ..Default::default()
    })
    .expect("user sync");
    assert_eq!(
        user.target,
        SyncTarget::User {
            preset: Some("biome".to_string()),
        }
    );

    let bundle_named = ValidatedSyncRequest::try_from(&SyncOptions {
        from_bundle: Some(PathBuf::from("rust.code-profile")),
        profile: Some("team-rust".to_string()),
        allow_unsafe_settings: true,
        ..Default::default()
    })
    .expect("bundle sync with profile");
    match bundle_named.target {
        SyncTarget::Bundle {
            bundle_path,
            profile,
            allow_unsafe_settings,
        } => {
            assert_eq!(bundle_path, PathBuf::from("rust.code-profile"));
            assert_eq!(profile.as_ref().map(|p| p.as_str()), Some("team-rust"));
            assert!(allow_unsafe_settings);
        }
        other => panic!("expected SyncTarget::Bundle, got {other:?}"),
    }

    let bundle_inferred = ValidatedSyncRequest::try_from(&SyncOptions {
        from_bundle: Some(PathBuf::from("rust.code-profile")),
        ..Default::default()
    })
    .expect("bundle sync without explicit profile");
    assert!(matches!(
        bundle_inferred.target,
        SyncTarget::Bundle { profile: None, .. }
    ));

    let sweep = ValidatedSyncRequest::try_from(&SyncOptions {
        all: true,
        compromised_only: true,
        extensions_only: true,
        ..Default::default()
    })
    .expect("sweep sync");
    assert_eq!(
        sweep.target,
        SyncTarget::AllSweep {
            compromised_only: true,
            extensions_only: true,
        }
    );
}

#[test]
fn validated_open_request_target_discrimination_and_errors() {
    // Neither path nor profile -> exit 4.
    let empty = ValidatedOpenRequest::try_from(&OpenOptions::default())
        .expect_err("empty OpenOptions must fail");
    assert_eq!(empty.exit_code(), ExitCode::UsageOrConfig);
    assert!(empty.to_string().contains("vsp open requires"));

    // Empty path -> exit 4 via garde.
    let empty_ws_path = ValidatedOpenRequest::try_from(&OpenOptions {
        path: Some(PathBuf::from("")),
        ..Default::default()
    })
    .expect_err("empty open path must fail");
    assert_eq!(empty_ws_path.exit_code(), ExitCode::UsageOrConfig);

    let empty_use_path =
        ValidatedOpenRequest::from_use("rust", Some(Path::new("")), &OpenOptions::default())
            .expect_err("empty use path must fail");
    assert_eq!(empty_use_path.exit_code(), ExitCode::UsageOrConfig);

    // Profile-only via OpenOptions -> ProfileFirst.
    let prof_only = ValidatedOpenRequest::try_from(&OpenOptions {
        profile: Some("rust".to_string()),
        ..Default::default()
    })
    .expect("profile-only open");
    assert!(matches!(
        &prof_only.target,
        OpenTarget::ProfileFirst { profile, path: None } if profile.as_str() == "rust"
    ));
    assert_eq!(prof_only.target.profile().map(|p| p.as_str()), Some("rust"));
    assert_eq!(prof_only.target.path(), None);

    // Workspace-only via OpenOptions -> WorkspaceFirst.
    let ws_only = ValidatedOpenRequest::try_from(&OpenOptions {
        path: Some(PathBuf::from("./repo")),
        ..Default::default()
    })
    .expect("workspace-only open");
    assert!(matches!(
        &ws_only.target,
        OpenTarget::WorkspaceFirst { path, profile: None } if path == Path::new("./repo")
    ));

    // Workspace + Profile via OpenOptions -> WorkspaceFirst with Some(profile).
    let ws_and_prof = ValidatedOpenRequest::try_from(&OpenOptions {
        path: Some(PathBuf::from("./repo")),
        profile: Some("My Profile".to_string()),
        ..Default::default()
    })
    .expect("workspace + profile open");
    assert!(matches!(
        &ws_and_prof.target,
        OpenTarget::WorkspaceFirst { path, profile: Some(p) }
            if path == Path::new("./repo") && p.as_str() == "My Profile"
    ));

    // `from_use` -> ALWAYS ProfileFirst even when path is provided.
    let from_use =
        ValidatedOpenRequest::from_use("rust", Some(Path::new("./repo")), &OpenOptions::default())
            .expect("from_use");
    assert!(matches!(
        &from_use.target,
        OpenTarget::ProfileFirst { profile, path: Some(p) }
            if profile.as_str() == "rust" && p == Path::new("./repo")
    ));
}

// ---------------------------------------------------------------------------
// 2. Unsafe `ProfileName` -> Exit `5` at Request Construction
// ---------------------------------------------------------------------------

#[test]
fn unsafe_profile_names_fail_closed_exit_5_at_request_construction() {
    let over_128 = "a".repeat(129);
    let hostile_names = [
        "",
        "-leading",
        "--profile=pwn",
        "dir/escape",
        "win\\sep",
        "../parent",
        "has\ttab",
        "has\nnewline",
        "has\0nul",
        over_128.as_str(),
    ];
    let catalog = load_embedded().expect("embedded catalog");

    for bad in hostile_names {
        // 1. ValidatedPlanRequest (via `profile` and via `preset` fallback).
        let plan_err = ValidatedPlanRequest::try_from(&PlanOptions {
            profile: Some(bad.to_string()),
            ..Default::default()
        })
        .expect_err(&format!("PlanOptions profile={bad:?} must fail"));
        assert_eq!(plan_err.exit_code(), ExitCode::SafetyRefusal, "{plan_err}");
        assert!(
            plan_err.to_string().contains("unsafe VS Code profile name"),
            "{plan_err}"
        );

        let plan_preset_err = ValidatedPlanRequest::try_from(&PlanOptions {
            preset: Some(bad.to_string()),
            ..Default::default()
        })
        .expect_err(&format!("PlanOptions preset={bad:?} must fail"));
        assert_eq!(plan_preset_err.exit_code(), ExitCode::SafetyRefusal);

        // 2. ValidatedSyncRequest (profile, preset fallback, and bundle + unsafe profile).
        let sync_err = ValidatedSyncRequest::try_from(&SyncOptions {
            profile: Some(bad.to_string()),
            ..Default::default()
        })
        .expect_err(&format!("SyncOptions profile={bad:?} must fail"));
        assert_eq!(sync_err.exit_code(), ExitCode::SafetyRefusal, "{sync_err}");
        assert!(sync_err.to_string().contains("unsafe VS Code profile name"));

        let sync_bundle_err = ValidatedSyncRequest::try_from(&SyncOptions {
            from_bundle: Some(PathBuf::from("nonexistent.code-profile")),
            profile: Some(bad.to_string()),
            ..Default::default()
        })
        .expect_err(&format!("SyncOptions bundle+profile={bad:?} must fail"));
        assert_eq!(sync_bundle_err.exit_code(), ExitCode::SafetyRefusal);

        // 3. ValidatedOpenRequest (`try_from` profile-only, workspace+profile, and `from_use`).
        let open_err = ValidatedOpenRequest::try_from(&OpenOptions {
            profile: Some(bad.to_string()),
            ..Default::default()
        })
        .expect_err(&format!("OpenOptions profile={bad:?} must fail"));
        assert_eq!(open_err.exit_code(), ExitCode::SafetyRefusal, "{open_err}");

        let open_ws_err = ValidatedOpenRequest::try_from(&OpenOptions {
            path: Some(PathBuf::from("/definitely/nonexistent/path")),
            profile: Some(bad.to_string()),
            ..Default::default()
        })
        .expect_err(&format!("OpenOptions ws+profile={bad:?} must fail"));
        assert_eq!(
            open_ws_err.exit_code(),
            ExitCode::SafetyRefusal,
            "unsafe profile must fail exit 5 before checking nonexistent path"
        );

        let use_err = ValidatedOpenRequest::from_use(
            bad,
            Some(Path::new("/definitely/nonexistent/path")),
            &OpenOptions::default(),
        )
        .expect_err(&format!("from_use profile={bad:?} must fail"));
        assert_eq!(use_err.exit_code(), ExitCode::SafetyRefusal);

        // 4. Engine entry points route through validated requests -> exit 5 immediately.
        assert_eq!(
            compute_plan(
                &catalog,
                &PlanOptions {
                    profile: Some(bad.to_string()),
                    ..Default::default()
                }
            )
            .expect_err("compute_plan must exit 5")
            .exit_code(),
            ExitCode::SafetyRefusal
        );
        assert_eq!(
            run_sync(
                &catalog,
                &SyncOptions {
                    profile: Some(bad.to_string()),
                    ..Default::default()
                }
            )
            .expect_err("run_sync must exit 5")
            .exit_code(),
            ExitCode::SafetyRefusal
        );
        assert_eq!(
            run_open_report(
                &catalog,
                &OpenOptions {
                    profile: Some(bad.to_string()),
                    ..Default::default()
                }
            )
            .expect_err("run_open_report must exit 5")
            .exit_code(),
            ExitCode::SafetyRefusal
        );
        assert_eq!(
            run_use(&catalog, bad, None, &OpenOptions::default())
                .expect_err("run_use must exit 5")
                .exit_code(),
            ExitCode::SafetyRefusal
        );
    }
}

// ---------------------------------------------------------------------------
// 3. `RawBundleImportDto` Valid / Explicit-Null / Malformed Corpus
// ---------------------------------------------------------------------------

#[test]
fn raw_bundle_import_dto_valid_null_and_extra_keys_corpus() {
    // a) Empty object -> all defaults via `#[serde(default)]`.
    let empty =
        RawBundleImportDto::parse_bytes(b"{}", "empty.code-profile").expect("empty object bundle");
    assert_eq!(empty.name, None);
    assert!(empty.settings.is_empty());
    assert!(empty.enabled_extensions.is_empty());

    // b) Explicit JSON `null` on every nullable section via `DefaultOnNull`.
    let all_null = RawBundleImportDto::parse_bytes(
        br#"{"name": null, "settings": null, "extensions": null}"#,
        "nulls.code-profile",
    )
    .expect("explicit nulls must default");
    assert_eq!(all_null.name, None);
    assert!(all_null.settings.is_empty());
    assert!(all_null.enabled_extensions.is_empty());

    let enabled_null = RawBundleImportDto::parse_bytes(
        br#"{"name": "rust", "settings": {"editor.tabSize": 2}, "extensions": {"enabled": null}}"#,
        "enabled-null.code-profile",
    )
    .expect("null extensions.enabled must default to empty vec");
    assert_eq!(enabled_null.name.as_deref(), Some("rust"));
    assert_eq!(enabled_null.settings["editor.tabSize"], json!(2));
    assert!(enabled_null.enabled_extensions.is_empty());

    // c) Tolerates extra VS Code-native bundle fields (keybindings, snippets, globalState, disabled).
    let extra = RawBundleImportDto::parse_bytes(
        br#"{
            "name": "team-rust",
            "settings": { "editor.tabSize": 4 },
            "extensions": {
                "enabled": ["editorconfig.editorconfig", "rust-lang.rust-analyzer"],
                "disabled": ["some.disabled"]
            },
            "keybindings": "[]",
            "snippets": {},
            "globalState": { "storage": {} }
        }"#,
        "vscode-native.code-profile",
    )
    .expect("extra VS Code bundle keys must be tolerated");
    assert_eq!(extra.name.as_deref(), Some("team-rust"));
    assert_eq!(
        extra.enabled_extensions,
        vec!["editorconfig.editorconfig", "rust-lang.rust-analyzer"]
    );

    // d) Real exported bundle from embedded catalog parses losslessly through `RawBundleImportDto`.
    let catalog = load_embedded().expect("embedded catalog");
    let tmp = TempDir::new().expect("tmp export dir");
    export_profiles(&catalog, &["rust".to_string()], tmp.path(), false).expect("export rust");
    let exported_bytes = fs::read(tmp.path().join("rust.code-profile")).expect("read bundle");
    let parsed = RawBundleImportDto::parse_bytes(&exported_bytes, "rust.code-profile")
        .expect("exported rust bundle must parse");
    assert_eq!(parsed.name.as_deref(), Some("rust"));
    assert!(!parsed.settings.is_empty());
    assert!(parsed
        .enabled_extensions
        .iter()
        .any(|id| id == "rust-lang.rust-analyzer"));
}

#[test]
fn raw_bundle_import_dto_malformed_corpus_preserves_exit_1_and_diagnostics() {
    let cases: &[(&str, &[u8], &[&str])] = &[
        ("syntax-error", b"{ not json", &["invalid JSON in bundle"]),
        ("empty-input", b"", &["invalid JSON in bundle"]),
        (
            "trailing-garbage",
            b"{} trailing",
            &["invalid JSON in bundle"],
        ),
        (
            "array-root",
            b"[1, 2, 3]",
            &["invalid .code-profile schema", "expected JSON object"],
        ),
        (
            "tuple-array-root",
            br#"["p", {}, {"enabled": []}]"#,
            &["invalid .code-profile schema", "expected JSON object"],
        ),
        (
            "null-root",
            b"null",
            &["invalid .code-profile schema", "expected JSON object"],
        ),
        (
            "settings-string",
            br#"{"name":"p","settings":"not-an-object"}"#,
            &[
                "invalid .code-profile schema",
                ".settings must be an object",
                "settings",
            ],
        ),
        (
            "settings-array",
            br#"{"name":"p","settings":[1,2]}"#,
            &[
                "invalid .code-profile schema",
                ".settings must be an object",
                "settings",
            ],
        ),
        (
            "extensions-number",
            br#"{"name":"p","extensions":42}"#,
            &[
                "invalid .code-profile schema",
                ".extensions must be an object",
                "extensions",
            ],
        ),
        (
            "extensions-array",
            br#"{"name":"p","extensions":[["a.b"]]}"#,
            &[
                "invalid .code-profile schema",
                ".extensions must be an object",
                "extensions",
            ],
        ),
        (
            "extensions-enabled-string",
            br#"{"name":"p","extensions":{"enabled":"not-an-array"}}"#,
            &[
                "invalid .code-profile schema",
                ".extensions.enabled must be an array",
                "extensions.enabled",
            ],
        ),
        (
            "extensions-enabled-non-string-elem",
            br#"{"name":"p","extensions":{"enabled":["a.b", 123]}}"#,
            &[
                "invalid .code-profile schema",
                ".extensions.enabled must contain non-empty strings",
                "extensions.enabled[1]",
            ],
        ),
        (
            "extensions-enabled-null-elem",
            br#"{"name":"p","extensions":{"enabled":[null]}}"#,
            &[
                "invalid .code-profile schema",
                ".extensions.enabled must contain non-empty strings",
                "extensions.enabled[0]",
            ],
        ),
        (
            "extensions-enabled-empty-string-elem",
            br#"{"name":"p","extensions":{"enabled":["a.b", ""]}}"#,
            &[
                "invalid .code-profile schema",
                ".extensions.enabled must contain non-empty strings",
                "extensions.enabled[1]",
            ],
        ),
        (
            "name-number",
            br#"{"name": 99}"#,
            &["invalid .code-profile schema", "name"],
        ),
    ];

    for (name, bytes, expected_substrings) in cases {
        let err = RawBundleImportDto::parse_bytes(bytes, "bad.code-profile")
            .expect_err(&format!("case '{name}' must fail"));
        assert_eq!(
            err.exit_code(),
            ExitCode::Operational,
            "case '{name}' expected exit 1, got: {err}"
        );
        let msg = err.to_string();
        for sub in *expected_substrings {
            assert!(
                msg.contains(sub),
                "case '{name}': expected '{sub}' in diagnostic, got: {msg}"
            );
        }
    }

    // Direct `TryFrom<RawBundleImportDto> for ParsedBundleImport` also rejects empty extension IDs.
    let raw = RawBundleImportDto::from_json_bytes(
        br#"{"name":"p","extensions":{"enabled":[""]}}"#,
        "direct.code-profile",
    )
    .expect("phase 1 serde succeeds for empty string");
    let err = ParsedBundleImport::try_from(raw)
        .expect_err("phase 2 TryFrom must reject empty extension ID");
    assert_eq!(err.exit_code(), ExitCode::Operational);
    assert!(err.to_string().contains("invalid .code-profile schema"));
    assert!(err
        .to_string()
        .contains(".extensions.enabled must contain non-empty strings"));
}

#[test]
fn prepare_bundle_import_preserves_security_and_autonomy_checks() {
    let catalog = load_embedded().expect("embedded catalog");
    let tmp = TempDir::new().expect("tmp");

    // 1. Autonomy deny-list hit -> exit 5 (unless allow_unsafe_settings == true).
    let unsafe_bundle = tmp.path().join("auto.code-profile");
    fs::write(
        &unsafe_bundle,
        r#"{"name":"ok-name","settings":{"chat":{"tools":{"autoApprove":true}}},"extensions":null}"#,
    )
    .expect("write");
    let denied = prepare_bundle_import(&catalog, &unsafe_bundle, &SyncOptions::default())
        .expect_err("autonomy violation must exit 5");
    assert_eq!(denied.exit_code(), ExitCode::SafetyRefusal, "{denied}");

    let allowed = prepare_bundle_import(
        &catalog,
        &unsafe_bundle,
        &SyncOptions {
            allow_unsafe_settings: true,
            ..Default::default()
        },
    )
    .expect("allow_unsafe_settings overrides autonomy gate");
    assert_eq!(allowed.profile_name, "ok-name");

    // 2. Hostile `.name` inside bundle -> exit 5.
    let hostile_name_bundle = tmp.path().join("hostile.code-profile");
    fs::write(
        &hostile_name_bundle,
        r#"{"name":"../escape","settings":{},"extensions":{"enabled":[]}}"#,
    )
    .expect("write");
    let hostile_err =
        prepare_bundle_import(&catalog, &hostile_name_bundle, &SyncOptions::default())
            .expect_err("unsafe bundle .name must exit 5");
    assert_eq!(hostile_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(hostile_err
        .to_string()
        .contains("unsafe VS Code profile name"));

    // 3. Invalid extension ID syntax inside bundle -> exit 5.
    let bad_ext_bundle = tmp.path().join("bad-ext.code-profile");
    fs::write(
        &bad_ext_bundle,
        r#"{"name":"clean","settings":{},"extensions":{"enabled":["not an id"]}}"#,
    )
    .expect("write");
    let bad_ext_err = prepare_bundle_import(&catalog, &bad_ext_bundle, &SyncOptions::default())
        .expect_err("invalid extension ID must exit 5");
    assert_eq!(bad_ext_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(bad_ext_err
        .to_string()
        .contains("invalid extension id syntax"));

    // 4. Empty `.name` with no `-p` -> exit 4.
    let empty_name_bundle = tmp.path().join("empty-name.code-profile");
    fs::write(&empty_name_bundle, r#"{"name":""}"#).expect("write");
    let empty_name_err =
        prepare_bundle_import(&catalog, &empty_name_bundle, &SyncOptions::default())
            .expect_err("empty .name must exit 4");
    assert_eq!(empty_name_err.exit_code(), ExitCode::UsageOrConfig);
}

// ---------------------------------------------------------------------------
// 4. `SyncReportKind` & `LockStatus` Wire Snapshots + Option A Verification
// ---------------------------------------------------------------------------

#[test]
fn lock_status_and_sync_report_kind_wire_serialization_snapshots() {
    let lock_cases = [
        (LockStatus::Verified, "verified"),
        (LockStatus::Version, "version"),
        (LockStatus::Pending, "pending"),
        (LockStatus::Unlocked, "unlocked"),
        (LockStatus::UserUnlocked, "user-unlocked"),
        (LockStatus::Tier0Blocked, "tier0-blocked"),
    ];
    for (variant, expected_wire) in lock_cases {
        assert_eq!(variant.as_str(), expected_wire);
        assert_eq!(variant.to_string(), expected_wire);
        assert_eq!(LockStatus::parse(expected_wire), Some(variant));
        assert_eq!(expected_wire.parse::<LockStatus>().ok(), Some(variant));
        let wire = serde_json::to_value(variant).expect("serialize LockStatus");
        assert_eq!(wire, json!(expected_wire));
        let decoded: LockStatus = serde_json::from_value(wire).expect("deserialize LockStatus");
        assert_eq!(decoded, variant);
    }
    assert_eq!(LockStatus::parse("unknown"), None);
    assert!("unknown".parse::<LockStatus>().is_err());

    let report_kind_cases = [
        (SyncReportKind::Workspace, "workspace"),
        (SyncReportKind::Profile, "profile"),
        (SyncReportKind::User, "user"),
        (SyncReportKind::Bundle, "bundle"),
        (SyncReportKind::Sweep, "sweep"),
    ];
    for (variant, expected_wire) in report_kind_cases {
        assert_eq!(variant.as_str(), expected_wire);
        assert_eq!(variant.as_ref(), expected_wire);
        assert_eq!(variant.to_string(), expected_wire);
        assert_eq!(variant, expected_wire);
        assert_eq!(SyncReportKind::parse(expected_wire), Some(variant));
        assert_eq!(expected_wire.parse::<SyncReportKind>().ok(), Some(variant));
        let wire = serde_json::to_value(variant).expect("serialize SyncReportKind");
        assert_eq!(wire, json!(expected_wire));
        let decoded: SyncReportKind =
            serde_json::from_value(wire).expect("deserialize SyncReportKind");
        assert_eq!(decoded, variant);
    }
    assert_eq!(SyncReportKind::parse("bogus"), None);

    // Full `SyncReport` wire JSON snapshot (exact camelCase keys & empty-vec omission).
    let report = SyncReport {
        kind: SyncReportKind::Profile,
        target: "rust".to_string(),
        files_written: vec!["/tmp/settings.json".to_string()],
        step0_uninstalled: Vec::new(),
        installed: vec!["rust-lang.rust-analyzer".to_string()],
        pruned: Vec::new(),
        repaired_pins: Vec::new(),
        storage_mutated: true,
        unlocked_bypass: false,
        warnings: Vec::new(),
        ext_errors: Vec::new(),
        keybinding_conflicts: Vec::new(),
    };
    let report_json = serde_json::to_value(&report).expect("serialize SyncReport");
    assert_eq!(
        report_json,
        json!({
            "kind": "profile",
            "target": "rust",
            "filesWritten": ["/tmp/settings.json"],
            "step0Uninstalled": [],
            "installed": ["rust-lang.rust-analyzer"],
            "pruned": [],
            "repairedPins": [],
            "storageMutated": true,
            "unlockedBypass": false
        })
    );
}

#[test]
fn extension_change_option_a_typed_lock_status_and_skip_serializing_none() {
    // 1. `ExtensionChange` Option A: string field + typed accessor + `skip_serializing_none`.
    let install_change = ExtensionChange {
        id: "rust-lang.rust-analyzer".to_string(),
        action: ExtensionChangeKind::EnsureInstalled,
        lock_status: Some(LockStatus::Verified.as_str().to_string()),
    };
    assert_eq!(install_change.lock_status.as_deref(), Some("verified"));
    assert_eq!(
        install_change.typed_lock_status(),
        Some(LockStatus::Verified)
    );
    assert_eq!(
        serde_json::to_value(&install_change).expect("ser"),
        json!({
            "id": "rust-lang.rust-analyzer",
            "action": "ensure_installed",
            "lock_status": "verified"
        })
    );

    let uninstall_change = ExtensionChange {
        id: "old.ext".to_string(),
        action: ExtensionChangeKind::Uninstall,
        lock_status: None,
    };
    assert_eq!(uninstall_change.typed_lock_status(), None);
    let uninstall_json = serde_json::to_value(&uninstall_change).expect("ser");
    assert!(uninstall_json.get("lock_status").is_none());

    // 2. `PlanTargetSummary` & `SettingChange` `skip_serializing_none` parity.
    let summary = PlanTargetSummary {
        kind: PlanScopeKind::User,
        path: Some("/tmp/User/settings.json".to_string()),
        profile: Some("default".to_string()),
        preset: None,
        ux: None,
        ai: None,
    };
    assert_eq!(
        serde_json::to_value(&summary).expect("ser"),
        json!({
            "kind": "user",
            "path": "/tmp/User/settings.json",
            "profile": "default"
        })
    );

    let setting_add = SettingChange {
        file: "settings.json".to_string(),
        key: "editor.tabSize".to_string(),
        action: SettingChangeKind::Add,
        current: None,
        desired: Some(json!(2)),
    };
    assert_eq!(
        serde_json::to_value(&setting_add).expect("ser"),
        json!({
            "file": "settings.json",
            "key": "editor.tabSize",
            "action": "add",
            "desired": 2
        })
    );

    // 3. Real `compute_plan_with_extras` populates `typed_lock_status()` across tiers.
    let mut catalog = load_embedded().expect("embedded catalog");
    let data_dir = TempDir::new().expect("data dir");
    fs::create_dir_all(data_dir.path().join("User/globalStorage")).expect("mkdir");
    fs::write(
        data_dir.path().join("User/globalStorage/storage.json"),
        r#"{"userDataProfiles":[]}"#,
    )
    .expect("write storage");

    // Seed one verified universal Tier 1, one verified host-platform Tier 1, one pending Tier 1.
    let host = TargetPlatform::current();
    if let Some(lockfile) = catalog.lockfile.as_mut() {
        let dummy_digest = LockTargetDigest {
            sha256: Sha256Hex::try_new("a".repeat(64)).expect("sha"),
            vsix_url: MarketplaceVsixUrl::parse(
                "https://marketplace.visualstudio.com/_apis/public/gallery/publishers/x/vsextensions/y/1.0.0/vspackage",
            )
            .expect("url"),
        };
        if let Some(entry) = lockfile.extensions.get_mut("rust-lang.rust-analyzer") {
            let ver = SemverVersion::parse("0.3.2000").expect("ver");
            *entry = match HostPlatform::try_from(host) {
                Ok(hp) => LockEntry::Tier1(Tier1Lock::VerifiedPlatform {
                    version: ver,
                    verified_at: None,
                    targets: BTreeMap::from([(hp, dummy_digest)]),
                    manifest_facts: None,
                    signature_status: None,
                }),
                Err(_) => LockEntry::Tier1(Tier1Lock::VerifiedUniversal {
                    version: ver,
                    digest: dummy_digest,
                    verified_at: None,
                    include_universal_target: false,
                    explicit_universal: true,
                    manifest_facts: None,
                    signature_status: None,
                }),
            };
        }
        if let Some(entry) = lockfile.extensions.get_mut("anthropic.claude-code") {
            *entry = LockEntry::Tier1(Tier1Lock::PendingRefresh {
                universal: Some(false),
                include_empty_targets: false,
            });
        }
        if let Some(entry) = lockfile.extensions.get_mut("tamasfe.even-better-toml") {
            *entry = LockEntry::Tier2(Tier2Lock::Verified {
                universal: Some(true),
                version: SemverVersion::parse("0.21.2").expect("ver"),
                verified_at: None,
            });
        }
    }

    let cfg = parse_user_config(
        r#"{
            "version": 1,
            "profiles": {
                "my-rust-typed": {
                    "extends": "rust",
                    "extraExtensions": ["zz-external.typed-tool"]
                }
            }
        }"#,
        Path::new("config.jsonc"),
    )
    .expect("parse config");
    let overlay = apply_user_config(&mut catalog, &cfg).expect("apply config");

    let plan = compute_plan_with_extras(
        &catalog,
        &PlanOptions {
            profile: Some("my-rust-typed".to_string()),
            with_modules: vec!["themes-pack".to_string()],
            vscode_data_dir: Some(data_dir.path().to_path_buf()),
            user_overlay: overlay,
            ..Default::default()
        },
        &PlanExtras::default(),
    )
    .expect("compute plan");

    let typed_of = |id: &str| -> Option<LockStatus> {
        plan.extension_changes
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(id))
            .and_then(ExtensionChange::typed_lock_status)
    };
    assert_eq!(
        typed_of("rust-lang.rust-analyzer"),
        Some(LockStatus::Verified)
    );
    assert_eq!(typed_of("anthropic.claude-code"), Some(LockStatus::Pending));
    assert_eq!(
        typed_of("tamasfe.even-better-toml"),
        Some(LockStatus::Version)
    );
    assert_eq!(
        typed_of("zz-external.typed-tool"),
        Some(LockStatus::UserUnlocked)
    );
    assert!(plan
        .extension_changes
        .iter()
        .any(|c| c.typed_lock_status() == Some(LockStatus::Unlocked)));

    // Blocked publisher yields `LockStatus::Tier0Blocked`.
    let mut blocked_cat = catalog.clone();
    blocked_cat
        .blocked_publishers
        .insert("catppuccin".to_string());
    let blocked_plan = compute_plan_with_extras(
        &blocked_cat,
        &PlanOptions {
            profile: Some("rust".to_string()),
            vscode_data_dir: Some(data_dir.path().to_path_buf()),
            ..Default::default()
        },
        &PlanExtras::default(),
    )
    .expect("compute blocked plan");
    assert_eq!(
        blocked_plan
            .extension_changes
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case("catppuccin.catppuccin-vsc"))
            .and_then(ExtensionChange::typed_lock_status),
        Some(LockStatus::Tier0Blocked)
    );
}

// ---------------------------------------------------------------------------
// 5. Draft 2020-12 JSON Schema Snapshots (`Plan`, `LockStatus`, `SyncReportKind`, `RawBundleImportDto`)
// ---------------------------------------------------------------------------

fn extract_schema_string_enum(schema: &Value) -> Vec<String> {
    if let Some(arr) = schema.get("enum").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
    }
    if let Some(arr) = schema.get("oneOf").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(|branch| branch.get("const").and_then(Value::as_str))
            .map(ToString::to_string)
            .collect();
    }
    Vec::new()
}

#[test]
fn plan_and_wire_enums_emit_draft_2020_12_json_schemas() {
    // 1. `Plan` (`vsp-plan/v1`)
    let plan_schema: Value = serde_json::to_value(schema_for!(Plan)).expect("Plan schema");
    assert_eq!(
        plan_schema["$schema"],
        json!("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(plan_schema["type"], json!("object"));
    let props = plan_schema["properties"]
        .as_object()
        .expect("Plan properties object");
    for key in [
        "schema",
        "target",
        "resolved_modules",
        "settings_changes",
        "extension_changes",
        "task_changes",
        "has_drift",
        "observation_complete",
        "warnings",
        "would_refuse",
    ] {
        assert!(
            props.contains_key(key),
            "Plan schema missing property '{key}'"
        );
    }
    let required = plan_schema["required"]
        .as_array()
        .expect("Plan required array");
    for req_key in [
        "schema",
        "target",
        "resolved_modules",
        "settings_changes",
        "extension_changes",
        "task_changes",
        "has_drift",
        "observation_complete",
    ] {
        assert!(
            required.iter().any(|v| v.as_str() == Some(req_key)),
            "Plan schema missing required key '{req_key}'"
        );
    }
    // `warnings` and `would_refuse` carry `#[serde(default)]`, so they are optional in schema.
    assert!(!required.iter().any(|v| v.as_str() == Some("warnings")));
    assert!(!required.iter().any(|v| v.as_str() == Some("would_refuse")));

    let defs = plan_schema["$defs"].as_object().expect("Plan $defs object");
    for def_name in [
        "PlanTargetSummary",
        "PlanScopeKind",
        "SettingChange",
        "SettingChangeKind",
        "ExtensionChange",
        "ExtensionChangeKind",
        "TaskChange",
        "TaskChangeKind",
        "UxPreset",
        "AiMode",
    ] {
        assert!(
            defs.contains_key(def_name),
            "Plan schema $defs missing '{def_name}': keys={:?}",
            defs.keys().collect::<Vec<_>>()
        );
    }

    // 2. `LockStatus` enum schema
    let lock_schema: Value =
        serde_json::to_value(schema_for!(LockStatus)).expect("LockStatus schema");
    assert_eq!(
        lock_schema["$schema"],
        json!("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(
        extract_schema_string_enum(&lock_schema),
        vec![
            "verified",
            "version",
            "pending",
            "unlocked",
            "user-unlocked",
            "tier0-blocked"
        ]
    );

    // 3. `SyncReportKind` enum schema
    let kind_schema: Value =
        serde_json::to_value(schema_for!(SyncReportKind)).expect("SyncReportKind schema");
    assert_eq!(
        kind_schema["$schema"],
        json!("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(
        extract_schema_string_enum(&kind_schema),
        vec!["workspace", "profile", "user", "bundle", "sweep"]
    );

    // 4. `RawBundleImportDto` schema (Draft 2020-12, forward-compatible for VS Code extra keys)
    let bundle_schema: Value =
        serde_json::to_value(schema_for!(RawBundleImportDto)).expect("RawBundleImportDto schema");
    assert_eq!(
        bundle_schema["$schema"],
        json!("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(bundle_schema["type"], json!("object"));
    assert_ne!(
        bundle_schema["additionalProperties"],
        json!(false),
        "RawBundleImportDto must stay forward-compatible with VS Code extra bundle keys"
    );
    let bundle_props = bundle_schema["properties"]
        .as_object()
        .expect("bundle properties");
    for key in ["name", "settings", "extensions"] {
        assert!(
            bundle_props.contains_key(key),
            "RawBundleImportDto schema missing '{key}'"
        );
    }
}
