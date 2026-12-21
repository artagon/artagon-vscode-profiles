//! Wave 5 CLI wire-envelope, clap guardrail, live-completion, JSON Schema, and `compat_vspcli`
//! integration tests.
//!
//! Verifies:
//! 1. Exact golden JSON key sets and intentional mixed `snake_case`/`camelCase` casing for every
//!    `--json` command (`error`, `list`, `list installed`, `show <preset>`, `show <pack>`, `diff`,
//!    `sync --dry-run`, `init --dry-run` / applied, `self path`, `export --dry-run`, `dev pins`,
//!    `dev docs`, `dev hooks`, `dev compat`, and `dev test`).
//! 2. Clap exit-code guardrails: exit `5` for unsafe `-p`/`use`, exit `2` for unknown
//!    `--preset`/`show`/`export`, exit `4` for missing selector before missing `--config`/`--catalog`,
//!    and exit `4` for invalid `--vscode-version` and conflicting `--check`/`--refresh`,
//!    `--check`/`--write`, or positional `path`/`--workspace`.
//! 3. `command_with_live_values` completion smoke test confirming all 6 arg IDs (`"preset"`,
//!    `"profile"`, `"with"`, `"without"`, `"names"`, `"name"`) attach live candidates cleanly
//!    while `Cli::command()` stays unrestricted.
//! 4. Unit matrices for `AiSelection`, `PruneSelection`, `ShowTarget`, `ValidatedInitRequest`,
//!    and `CompletionShell`.
//! 5. Draft 2020-12 `schemars::schema_for!` validation on typed CLI output DTOs.
//! 6. `LegacyTarget`, `CompletionShell` reuse, and `RuntimeSettings`-backed `compat_vspcli`
//!    translation & env-hint checks.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clap::{CommandFactory as _, Parser as _};
use schemars::schema_for;
use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::cli::{
    command_with_live_values, AiArg, AiSelection, Cli, CompletionShell, DevTestReportDto,
    ExportDistReportDto, InitArgs, InitDryRunDto, InitTarget, JsonErrorDetail, JsonErrorEnvelope,
    ListInstalledDto, ListItemDto, PruneArg, PruneSelection, SelfPathDto, ShowPackDto, ShowTarget,
    ValidatedInitRequest,
};
use vsp::compat_vspcli::{
    env_forced_mode_hint_with_settings, legacy_args_from_argv_with_settings, render_completions,
    render_completions_for_shell, translate, ExitMapping, LegacyTarget, Translation,
    COMPAT_ENV_VAR, COMPAT_SUBCOMMAND,
};
use vsp::exit_codes::ExitCode;
use vsp::model::{AiMode, UxPreset};
use vsp::schema_loader::load_embedded;
use vsp::settings::RuntimeSettings;
use vsp::sync::PruneMode;

fn vsp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vsp")
}

fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir");
        for rel in [
            "cwd",
            "home",
            "config",
            "state",
            "cache",
            "bin",
            "data/User/globalStorage",
            "data/User/profiles",
        ] {
            fs::create_dir_all(root.path().join(rel)).expect("mkdir sandbox");
        }
        Self { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn data_dir_str(&self) -> String {
        self.path("data").to_str().expect("utf8").to_string()
    }

    fn write_default_config(&self, text: &str) -> PathBuf {
        let path = self.path("config/vsp/config.jsonc");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir config");
        }
        fs::write(&path, text).expect("write config");
        path
    }

    #[cfg(unix)]
    fn install_code_stub(&self, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let stub = self.path("bin/code");
        fs::write(&stub, script).expect("write code stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod code stub");
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(vsp_bin());
        cmd.current_dir(self.path("cwd"))
            .env_remove("VSP_COMPAT_VSPCLI")
            .env_remove("VSPCLI_ROOT")
            .env_remove("VSCODE_USER_DIR")
            .env_remove("VSCODE_USER_DATA_DIR")
            .env_remove("ARTAGON_VSCODE_PINS_FILE")
            .env_remove("ARTAGON_VSCODE_ALLOW_UNLOCKED")
            .env_remove("ARTAGON_VSCODE_BYPASS_PINS")
            .env_remove("ARTAGON_VSCODE_TEST_RUNNING")
            .env_remove("VSP_MARKETPLACE_API_URL")
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("VSCODE_USER_DATA_DIR", self.path("data"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            );
        cmd
    }

    fn vsp(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().expect("run vsp")
    }
}

fn assert_exit(out: &Output, expected: i32, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(expected),
        "{ctx}: expected exit {expected}, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid stdout JSON ({err}):\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        )
    })
}

fn stderr_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stderr).unwrap_or_else(|err| {
        panic!(
            "invalid stderr JSON ({err}):\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        )
    })
}

fn assert_exact_keys(val: &Value, expected: &[&str], label: &str) {
    let obj = val
        .as_object()
        .unwrap_or_else(|| panic!("{label}: expected JSON object, got {val}"));
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(
        actual, expected_set,
        "{label}: wire JSON key mismatch\nactual:   {actual:?}\nexpected: {expected_set:?}\npayload:  {val}"
    );
}

fn start_mock_http_server<F>(handler: F) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>)
where
    F: Fn(&str) -> (&'static str, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http");
    listener
        .set_nonblocking(true)
        .expect("set_nonblocking mock http");
    let addr = listener.local_addr().expect("local_addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Accepted sockets inherit O_NONBLOCK from a non-blocking listener on
                    // macOS/BSD. Switch to blocking mode and drain the complete HTTP headers
                    // and `Content-Length` body before replying so closing the socket never
                    // triggers TCP RST ("Peer disconnected") on the client.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let header_str = String::from_utf8_lossy(&raw[..head_end]);
                            let cl = header_str
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if raw.len() >= head_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    let req = String::from_utf8_lossy(&raw).to_string();
                    let (content_type, body) = handler(&req);
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                    let _ = stream.shutdown(Shutdown::Write);
                    // Wait briefly for the client to read the response and close its side.
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                    let mut drain = [0u8; 256];
                    while stream.read(&mut drain).unwrap_or(0) > 0 {}
                }
                Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), stop, handle)
}

// ---------------------------------------------------------------------------
// 1. Golden JSON key-set & exact mixed-casing tests for EVERY `--json` command
// ---------------------------------------------------------------------------

#[test]
fn golden_json_key_sets_and_exact_casing_for_all_cli_commands() {
    let sb = Sandbox::new();
    let root = repo_root();
    let catalog_str = root.to_str().expect("utf8 catalog");
    let data_dir = sb.data_dir_str();

    #[cfg(unix)]
    sb.install_code_stub("#!/bin/sh\nexit 0\n");

    // 1a. `error` envelope (clap exit 4, target_missing exit 2, safety_refusal exit 5).
    for (args, expected_code, expected_kind) in [
        (vec!["--json", "--no-such-flag"], 4, "usage_or_config"),
        (
            vec!["--json", "show", "nonexistent-wire-check"],
            2,
            "target_missing",
        ),
        (
            vec!["--json", "diff", "-p", "../evil-profile"],
            5,
            "safety_refusal",
        ),
    ] {
        let out = sb.vsp(&args);
        assert_exit(&out, expected_code, &format!("error json {args:?}"));
        assert!(out.stdout.is_empty(), "stdout must stay empty on error");
        let err = stderr_json(&out);
        assert_exact_keys(&err, &["error"], "JsonErrorEnvelope");
        assert_exact_keys(
            &err["error"],
            &["code", "kind", "message"],
            "JsonErrorDetail",
        );
        assert_eq!(err["error"]["code"], expected_code);
        assert_eq!(err["error"]["kind"], expected_kind);
    }

    // 1b. `list` (`presets`, `packs`, `ux`) + `list installed`.
    for sub in ["presets", "packs", "ux"] {
        let out = sb.vsp(&["list", sub, "--json"]);
        assert_exit(&out, 0, &format!("list {sub} --json"));
        let items = stdout_json(&out);
        let arr = items.as_array().expect("list array");
        assert!(!arr.is_empty(), "list {sub} must not be empty");
        assert_exact_keys(
            &arr[0],
            &["description", "id", "kind"],
            &format!("list {sub}"),
        );
    }

    fs::write(
        sb.path("data/User/globalStorage/storage.json"),
        r#"{"userDataProfiles":[{"name":"rust","location":"rust0001"}]}"#,
    )
    .expect("seed storage.json");
    let installed = sb.vsp(&[
        "--vscode-data-dir",
        &data_dir,
        "list",
        "installed",
        "--json",
    ]);
    assert_exit(&installed, 0, "list installed --json");
    let installed_val = stdout_json(&installed);
    assert_exact_keys(
        &installed_val,
        &["kind", "profiles", "user_dir"],
        "ListInstalledDto",
    );
    assert_eq!(installed_val["kind"], "installed");
    assert_eq!(installed_val["profiles"], json!(["default", "rust"]));

    // 1c. `show <preset>` (built-in preset, legacy alias, and custom user profile).
    let show_preset = sb.vsp(&["show", "rust", "--json"]);
    assert_exit(&show_preset, 0, "show rust --json");
    let sp_val = stdout_json(&show_preset);
    assert_exact_keys(
        &sp_val,
        &[
            "description",
            "excludeModules",
            "extensions",
            "kind",
            "modules",
            "name",
            "resolvedModules",
            "settingsCount",
            "useDefaults",
        ],
        "ShowPresetDto (built-in)",
    );
    assert_eq!(sp_val["kind"], "preset");
    assert_eq!(sp_val["name"], "rust");

    let show_alias = sb.vsp(&["show", "ai-profile-crisp", "--json"]);
    assert_exit(&show_alias, 0, "show ai-profile-crisp --json");
    let sa_val = stdout_json(&show_alias);
    assert_exact_keys(
        &sa_val,
        &[
            "alias",
            "description",
            "excludeModules",
            "extensions",
            "kind",
            "modules",
            "name",
            "resolvedModules",
            "settingsCount",
            "useDefaults",
        ],
        "ShowPresetDto (legacy alias)",
    );
    assert_eq!(sa_val["name"], "ai-copilot");
    assert!(sa_val["alias"]
        .as_str()
        .expect("alias str")
        .contains("ai-profile-crisp"));

    let custom_cfg = sb.write_default_config(
        r#"{
          "version": 1,
          "profiles": {
            "my-wire-rust": {
              "description": "Wire schema test",
              "extends": "rust",
              "with": ["git-pro"],
              "extraExtensions": ["zz-external.wire-tool"]
            }
          }
        }"#,
    );
    let show_user = sb.vsp(&[
        "--config",
        custom_cfg.to_str().expect("utf8"),
        "show",
        "my-wire-rust",
        "--json",
    ]);
    assert_exit(&show_user, 0, "show my-wire-rust --json");
    let su_val = stdout_json(&show_user);
    assert_exact_keys(
        &su_val,
        &[
            "description",
            "excludeModules",
            "extends",
            "extensions",
            "extraExtensions",
            "kind",
            "modules",
            "name",
            "resolvedModules",
            "settingsCount",
            "useDefaults",
        ],
        "ShowPresetDto (user-profile)",
    );
    assert_eq!(su_val["kind"], "user-profile");
    assert_eq!(su_val["extends"], "rust");
    assert_exact_keys(
        &su_val["extraExtensions"][0],
        &["id", "tier"],
        "ExtraExtension",
    );

    // 1d. `show <pack>` (`--pack rust` and `pack:rust`).
    for show_pack_args in [
        vec!["show", "--pack", "rust", "--json"],
        vec!["show", "pack:rust", "--json"],
    ] {
        let out = sb.vsp(&show_pack_args);
        assert_exit(&out, 0, &format!("{show_pack_args:?}"));
        let val = stdout_json(&out);
        assert_exact_keys(
            &val,
            &[
                "conflicts",
                "defaultWith",
                "description",
                "extensions",
                "hasDetect",
                "hasTasks",
                "id",
                "kind",
                "pinnedByIntent",
                "profileSettingsCount",
                "requires",
                "workspaceSettingsCount",
            ],
            "ShowPackDto",
        );
        assert_exact_keys(
            &val["extensions"],
            &["profile", "unwanted", "workspace"],
            "ShowPackDto.extensions",
        );
        assert_eq!(val["id"], "rust");
    }

    // 1e. `diff` & `sync --dry-run` (plan mode parity + meta dry-run `--all` & `--from`).
    let diff_out = sb.vsp(&[
        "--vscode-data-dir",
        &data_dir,
        "diff",
        "-p",
        "rust",
        "--allow-unlocked",
        "--json",
    ]);
    assert_exit(&diff_out, 0, "diff -p rust --json");
    let diff_val = stdout_json(&diff_out);
    assert_exact_keys(
        &diff_val,
        &[
            "extension_changes",
            "has_drift",
            "keybinding_changes",
            "observation_complete",
            "resolved_modules",
            "schema",
            "settings_changes",
            "target",
            "task_changes",
        ],
        "Plan (diff --json)",
    );
    assert_eq!(diff_val["schema"], "vsp-plan/v1");

    let sync_dry_plan = sb.vsp(&[
        "--vscode-data-dir",
        &data_dir,
        "--dry-run",
        "sync",
        "-p",
        "rust",
        "--allow-unlocked",
        "--json",
    ]);
    assert_exit(&sync_dry_plan, 0, "sync --dry-run -p rust --json");
    assert_eq!(
        sync_dry_plan.stdout, diff_out.stdout,
        "diff and sync --dry-run must emit byte-identical Plan JSON"
    );

    let sync_dry_all = sb.vsp(&[
        "--vscode-data-dir",
        &data_dir,
        "--dry-run",
        "sync",
        "--all",
        "--json",
    ]);
    assert_exit(&sync_dry_all, 0, "sync --dry-run --all --json");
    let sda_val = stdout_json(&sync_dry_all);
    assert_exact_keys(
        &sda_val,
        &["all", "compromised_only", "dry_run"],
        "SyncDryRunMetaDto (--all)",
    );
    assert_eq!(sda_val["all"], true);
    assert_eq!(sda_val["compromised_only"], false);
    assert_eq!(sda_val["dry_run"], true);

    let bundle_path = sb.path("sample.code-profile");
    fs::write(
        &bundle_path,
        r#"{"name":"imported","settings":{"editor.fontSize":14},"extensions":{"enabled":["editorconfig.editorconfig"]}}"#,
    )
    .expect("write bundle");
    let sync_dry_from = sb.vsp(&[
        "--vscode-data-dir",
        &data_dir,
        "--dry-run",
        "sync",
        "--from",
        bundle_path.to_str().expect("utf8"),
        "-p",
        "imported",
        "--json",
    ]);
    assert_exit(&sync_dry_from, 0, "sync --dry-run --from --json");
    let sdf_val = stdout_json(&sync_dry_from);
    assert_exact_keys(
        &sdf_val,
        &[
            "all",
            "bundle",
            "compromised_only",
            "dry_run",
            "from",
            "profile",
        ],
        "SyncDryRunMetaDto (--from)",
    );
    assert_exact_keys(
        &sdf_val["bundle"],
        &[
            "installIds",
            "profileName",
            "publisherTrustBypass",
            "settingsCount",
            "ux",
            "warnings",
        ],
        "BundleImportPlan",
    );

    // 1f. `init --dry-run`, `init` (fresh), and `init --force` (with backup).
    let init_cfg = sb.path("init-wire.jsonc");
    let init_cfg_str = init_cfg.to_str().expect("utf8");
    let init_dry = sb.vsp(&["--config", init_cfg_str, "--dry-run", "--json", "init"]);
    assert_exit(&init_dry, 0, "init --dry-run --json");
    assert_exact_keys(
        &stdout_json(&init_dry),
        &["applied", "content", "created", "dry_run", "path"],
        "InitDryRunDto",
    );

    let init_first = sb.vsp(&["--config", init_cfg_str, "--json", "init"]);
    assert_exit(&init_first, 0, "init --json");
    assert_exact_keys(
        &stdout_json(&init_first),
        &["applied", "created", "dry_run", "path"],
        "InitAppliedDto (fresh)",
    );

    let init_force = sb.vsp(&["--config", init_cfg_str, "--json", "init", "--force"]);
    assert_exit(&init_force, 0, "init --force --json");
    assert_exact_keys(
        &stdout_json(&init_force),
        &["applied", "backup", "created", "dry_run", "path"],
        "InitAppliedDto (forced with backup)",
    );

    let init_apply = sb.vsp(&[
        "--config",
        init_cfg_str,
        "--vscode-data-dir",
        &data_dir,
        "--json",
        "init",
        "--force",
        "--apply",
        "--user",
        "--ai",
        "off",
    ]);
    assert_exit(&init_apply, 0, "init --force --apply --user --json");
    let init_apply_val = stdout_json(&init_apply);
    assert_exact_keys(
        &init_apply_val,
        &["applied", "backup", "created", "dry_run", "path", "sync"],
        "InitAppliedDto (forced with backup + sync)",
    );
    assert_eq!(init_apply_val["applied"], true);
    assert_eq!(init_apply_val["sync"]["kind"], "user");

    // 1g. `self path --json`.
    let self_path = sb.vsp(&["self", "path", "--json"]);
    assert_exit(&self_path, 0, "self path --json");
    assert_exact_keys(&stdout_json(&self_path), &["path"], "SelfPathDto");

    // 1h. `export --dry-run --json`.
    let export_dir = sb.path("wire-exports");
    let export_dry = sb.vsp(&[
        "--dry-run",
        "--json",
        "export",
        "rust",
        "--out",
        export_dir.to_str().expect("utf8"),
    ]);
    assert_exit(&export_dry, 0, "export --dry-run --json");
    assert_exact_keys(
        &stdout_json(&export_dry),
        &[
            "alias_bundles",
            "canonical_bundles",
            "checksum_count",
            "dry_run",
            "out_dir",
            "planned_paths",
            "sha256sums",
        ],
        "ExportDistReportDto",
    );

    // 1i. `dev pins`, `dev docs`, `dev hooks`, `dev compat`, and `dev test`.
    let dev_pins = sb.vsp(&["--catalog", catalog_str, "dev", "pins", "--check", "--json"]);
    assert_exit(&dev_pins, 0, "dev pins --check --json");
    assert_exact_keys(
        &stdout_json(&dev_pins),
        &[
            "count",
            "errors",
            "pendingTier1",
            "pendingTier2",
            "pinRequired",
            "source",
            "status",
            "strictReleaseGate",
            "verified",
        ],
        "DevPinsReportDto",
    );

    let dev_docs = sb.vsp(&["--catalog", catalog_str, "dev", "docs", "--check", "--json"]);
    assert_exit(&dev_docs, 0, "dev docs --check --json");
    assert_exact_keys(
        &stdout_json(&dev_docs),
        &["drifts", "dryRun", "inSync", "mode", "updated"],
        "DevDocsReportDto",
    );

    let dev_hooks = sb.vsp(&[
        "--catalog",
        catalog_str,
        "--dry-run",
        "dev",
        "hooks",
        "--json",
    ]);
    assert_exit(&dev_hooks, 0, "dev hooks --dry-run --json");
    assert_exact_keys(
        &stdout_json(&dev_hooks),
        &["dryRun", "hooksPath", "status"],
        "DevHooksReportDto",
    );

    let (base_url, stop, handle) = start_mock_http_server(|_| {
        let body = json!({
            "results": [{
                "extensions": [{
                    "publisher": {"publisherName": "editorconfig"},
                    "extensionName": "editorconfig",
                    "versions": [{
                        "version": "0.17.4",
                        "properties": [
                            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.80.0"}
                        ]
                    }]
                }]
            }]
        });
        ("application/json", body.to_string().into_bytes())
    });
    let exts_file = sb.path("compat-exts.txt");
    fs::write(&exts_file, "editorconfig.editorconfig\n").expect("write exts");
    let dev_compat = sb
        .cmd()
        .env("VSP_MARKETPLACE_API_URL", format!("{base_url}/query"))
        .args([
            "--catalog",
            catalog_str,
            "--json",
            "dev",
            "compat",
            "--extensions-file",
            exts_file.to_str().expect("utf8"),
            "--vscode-version",
            "v1.147.0-insider",
        ])
        .output()
        .expect("run dev compat");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    assert_exit(&dev_compat, 0, "dev compat --json");
    let compat_val = stdout_json(&dev_compat);
    assert_exact_keys(
        &compat_val,
        &["extensions", "summary", "vscode_version"],
        "CompatReport",
    );
    assert_exact_keys(
        &compat_val["summary"],
        &["compatible", "incompatible", "not_found", "total"],
        "CompatSummary",
    );
    // CleanSemver normalizes `v1.147.0-insider` -> `1.147.0` at the clap boundary!
    assert_eq!(compat_val["vscode_version"], "1.147.0");

    let dev_test = sb.vsp(&["dev", "test", "--json"]);
    assert_exit(&dev_test, 0, "dev test --json");
    assert_exact_keys(
        &stdout_json(&dev_test),
        &["bats_suite", "rust_suite"],
        "DevTestReportDto",
    );
}

// ---------------------------------------------------------------------------
// 2. Clap exit-code regression guardrails (5 vs 2 vs 4)
// ---------------------------------------------------------------------------

#[test]
fn clap_exit_code_guardrails_preserve_exit_5_exit_2_and_exit_4_ordering() {
    let sb = Sandbox::new();
    let data = sb.data_dir_str();

    // A. Exit 5 (SafetyRefusal) for unsafe profile names — NEVER clap exit 4!
    for args in [
        vec!["--vscode-data-dir", &data, "diff", "-p", "../evil"],
        vec!["--vscode-data-dir", &data, "diff", "--profile=-bad"],
        vec!["--vscode-data-dir", &data, "sync", "-p", "../evil"],
        vec![
            "--vscode-data-dir",
            &data,
            "--dry-run",
            "sync",
            "-p",
            "../evil",
        ],
        vec!["--vscode-data-dir", &data, "open", "-p", "../evil"],
        vec!["--vscode-data-dir", &data, "use", "../evil"],
        vec!["--vscode-data-dir", &data, "use", "--", "-bad"],
        vec!["--vscode-data-dir", &data, "use", ""],
    ] {
        let out = sb.vsp(&args);
        assert_exit(&out, 5, &format!("unsafe profile exit 5: {args:?}"));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("unsafe VS Code profile name"),
            "expected SafetyRefusal message for {args:?}, got: {err}"
        );
    }

    // B. Exit 2 (TargetMissing) for unknown catalog preset/pack/export names — NEVER clap exit 4!
    for args in [
        vec![
            "--vscode-data-dir",
            &data,
            "diff",
            "--preset",
            "not-a-real-preset",
        ],
        vec![
            "--vscode-data-dir",
            &data,
            "--dry-run",
            "sync",
            "--preset",
            "not-a-real-preset",
        ],
        vec!["show", "not-a-real-target"],
        vec!["show", "--pack", "not-a-real-pack"],
        vec!["show", "--preset", "not-a-real-preset"],
        vec!["--dry-run", "export", "not-a-real-profile"],
    ] {
        let out = sb.vsp(&args);
        assert_exit(&out, 2, &format!("unknown target exit 2: {args:?}"));
    }

    // C. Exit 4 (UsageOrConfig) for missing/conflicting selectors BEFORE missing --config/--catalog.
    let diff_missing_sel = sb.vsp(&["--config", "/nonexistent/missing.jsonc", "diff"]);
    assert_exit(&diff_missing_sel, 4, "diff missing selector before config");
    assert!(
        String::from_utf8_lossy(&diff_missing_sel.stderr).contains("selector"),
        "expected 'selector' hint, got: {}",
        String::from_utf8_lossy(&diff_missing_sel.stderr)
    );

    for args in [
        vec!["--catalog", "/nonexistent/catalog", "diff"],
        vec!["--config", "/nonexistent/missing.jsonc", "sync"],
        vec!["--config", "/nonexistent/missing.jsonc", "open"],
        vec![
            "--config",
            "/nonexistent/missing.jsonc",
            "diff",
            "--user",
            "-p",
            "rust",
        ],
        vec![
            "--config",
            "/nonexistent/missing.jsonc",
            "diff",
            "-p",
            "rust",
            "--ai",
            "full",
            "--no-ai",
        ],
        vec![
            "--config",
            "/nonexistent/missing.jsonc",
            "sync",
            "--all",
            "-p",
            "rust",
        ],
        vec![
            "--config",
            "/nonexistent/missing.jsonc",
            "init",
            "--ai",
            "full",
            "--no-ai",
        ],
        vec![
            "--config",
            "/nonexistent/missing.jsonc",
            "init",
            "--rtk-terminal",
            "--no-rtk",
        ],
    ] {
        let out = sb.vsp(&args);
        assert_exit(&out, 4, &format!("pre-config validation exit 4: {args:?}"));
    }

    // D. Exit 4 for exit-4-safe clap tightening (`--vscode-version`, `--check`/`--refresh`,
    //    `--check`/`--write`, `path`/`--workspace`, `--pack`/`--preset`).
    for args in [
        vec!["dev", "compat", "--vscode-version", "not-a-semver"],
        vec![
            "--json",
            "dev",
            "compat",
            "--vscode-version",
            "not-a-semver",
        ],
        vec!["dev", "pins", "--check", "--refresh"],
        vec!["dev", "docs", "--check", "--write"],
        vec!["diff", ".", "--workspace", "."],
        vec!["sync", ".", "--workspace", "."],
        vec!["show", "--pack", "--preset", "rust"],
        vec!["show", "--preset", "pack:rust"],
        vec!["show", "--pack", "preset:rust"],
        vec!["show", "pack:"],
        vec!["show", "preset:"],
    ] {
        let out = sb.vsp(&args);
        assert_exit(&out, 4, &format!("clap tightening exit 4: {args:?}"));
    }
}

// ---------------------------------------------------------------------------
// 3. `command_with_live_values` completion smoke test across all 6 arg IDs
// ---------------------------------------------------------------------------

#[test]
fn command_with_live_values_attaches_all_six_arg_ids_while_cli_stays_unrestricted() {
    let catalog = load_embedded().expect("embedded catalog");
    let live_cmd = command_with_live_values(&catalog);
    let raw_cmd = Cli::command();

    let expected_bindings: &[(&str, &str, &str)] = &[
        ("diff", "preset", "rust"),
        ("diff", "profile", "rust-profile-crisp"),
        ("diff", "with", "git-pro"),
        ("diff", "without", "git-pro"),
        ("sync", "preset", "rust"),
        ("sync", "profile", "rust"),
        ("sync", "with", "git-pro"),
        ("sync", "without", "git-pro"),
        ("init", "preset", "rust"),
        ("init", "profile", "rust"),
        ("init", "with", "git-pro"),
        ("init", "without", "git-pro"),
        ("open", "profile", "rust"),
        ("use", "profile", "rust"),
        ("export", "names", "rust"),
        ("show", "name", "git-pro"),
    ];

    let mut covered_ids = BTreeSet::new();
    for &(sub_name, arg_id, sample_value) in expected_bindings {
        covered_ids.insert(arg_id);

        let live_sub = live_cmd
            .find_subcommand(sub_name)
            .unwrap_or_else(|| panic!("missing live subcommand '{sub_name}'"));
        let live_arg = live_sub
            .get_arguments()
            .find(|a| a.get_id().as_str() == arg_id)
            .unwrap_or_else(|| panic!("missing arg id '{arg_id}' on '{sub_name}'"));
        let vals: Vec<String> = live_arg
            .get_possible_values()
            .into_iter()
            .map(|pv| pv.get_name().to_string())
            .collect();
        assert!(
            vals.iter().any(|v| v == sample_value),
            "subcommand '{sub_name}' arg '{arg_id}' missing live candidate '{sample_value}'"
        );

        let raw_sub = raw_cmd
            .find_subcommand(sub_name)
            .unwrap_or_else(|| panic!("missing raw subcommand '{sub_name}'"));
        let raw_arg = raw_sub
            .get_arguments()
            .find(|a| a.get_id().as_str() == arg_id)
            .unwrap_or_else(|| panic!("missing raw arg id '{arg_id}' on '{sub_name}'"));
        assert!(
            raw_arg.get_possible_values().is_empty(),
            "raw Cli '{sub_name}' arg '{arg_id}' MUST NOT restrict parsing to catalog names"
        );
    }

    assert_eq!(
        covered_ids,
        BTreeSet::from(["name", "names", "preset", "profile", "with", "without"]),
        "all 6 completion arg IDs must be verified"
    );
}

// ---------------------------------------------------------------------------
// 4. Typed CLI request/selection helper unit matrix
// ---------------------------------------------------------------------------

#[test]
fn cli_selection_and_request_types_validate_cleanly() {
    // AiSelection
    assert_eq!(
        AiSelection::from_flags(None, false).expect("unspecified"),
        AiSelection::Unspecified
    );
    assert_eq!(
        AiSelection::from_flags(Some(AiArg::Full), false).expect("full"),
        AiSelection::Explicit(AiMode::Full)
    );
    assert_eq!(
        AiSelection::from_flags(Some(AiArg::Off), true).expect("off+no-ai"),
        AiSelection::Explicit(AiMode::Off)
    );
    assert_eq!(
        AiSelection::from_flags(Some(AiArg::Copilot), true)
            .expect_err("conflict")
            .exit_code(),
        ExitCode::UsageOrConfig
    );

    // PruneSelection
    assert_eq!(
        PruneSelection::from_flags(None, None, false, false),
        PruneSelection::None
    );
    assert_eq!(
        PruneSelection::from_flags(Some(PruneArg::Retired), None, false, false),
        PruneSelection::Retired
    );
    assert_eq!(
        PruneSelection::from_flags(Some(PruneArg::All), None, false, false),
        PruneSelection::Unmanaged
    );
    assert_eq!(
        PruneSelection::from_flags(
            Some(PruneArg::Retired),
            Some(PruneArg::Unmanaged),
            false,
            false
        ),
        PruneSelection::Unmanaged
    );
    assert_eq!(
        PruneSelection::from_flags(None, None, true, true),
        PruneSelection::Unmanaged
    );
    assert_eq!(
        PruneSelection::from_flags(None, None, true, false).into_option(),
        Some(PruneMode::Retired)
    );

    // ShowTarget
    assert_eq!(
        ShowTarget::parse("rust", false, false).expect("auto"),
        ShowTarget::Auto("rust".to_string())
    );
    assert_eq!(
        ShowTarget::parse("pack:rust", false, false).expect("pack prefix"),
        ShowTarget::Pack("rust".to_string())
    );
    assert_eq!(
        ShowTarget::parse("preset:rust", false, false).expect("preset prefix"),
        ShowTarget::Preset("rust".to_string())
    );
    assert_eq!(
        ShowTarget::parse("rust", true, true)
            .expect_err("both flags")
            .exit_code(),
        ExitCode::UsageOrConfig
    );
    assert_eq!(
        ShowTarget::parse("pack:", false, false)
            .expect_err("empty pack")
            .exit_code(),
        ExitCode::UsageOrConfig
    );

    // CompletionShell
    for (raw, expected) in [
        ("bash", CompletionShell::Bash),
        ("zsh", CompletionShell::Zsh),
        ("fish", CompletionShell::Fish),
    ] {
        let parsed = CompletionShell::parse(raw).expect("valid shell");
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), raw);
        assert_eq!(parsed.to_string(), raw);
        assert_eq!(raw.parse::<CompletionShell>().expect("from_str"), expected);
    }
    assert_eq!(
        CompletionShell::parse("pwsh")
            .expect_err("unsupported")
            .exit_code(),
        ExitCode::UsageOrConfig
    );

    // ValidatedInitRequest
    let parsed_cli = Cli::try_parse_from([
        "vsp",
        "init",
        "-p",
        "my-rust",
        "--preset",
        "rust",
        "--with",
        "git-pro,shell",
        "--ux",
        "retina",
        "--no-ai",
        "--rtk-terminal",
    ])
    .expect("parse init");
    let vsp::cli::Command::Init(init_args) = parsed_cli.command else {
        panic!("expected Command::Init");
    };
    let init_req = ValidatedInitRequest::try_from(&init_args).expect("valid init req");
    assert_eq!(init_req.target, InitTarget::Profile("my-rust".to_string()));
    assert_eq!(init_req.ux, Some(UxPreset::Retina));
    assert_eq!(init_req.ai, AiSelection::Explicit(AiMode::Off));
    assert_eq!(init_req.rtk_terminal, Some(true));
    assert_eq!(init_req.with, vec!["git-pro", "shell"]);
    assert!(init_req.has_composition());

    let bad_init = InitArgs {
        apply: true,
        force: false,
        profile: None,
        preset: None,
        user: false,
        with: Vec::new(),
        without: Vec::new(),
        ux: None,
        ai: None,
        no_ai: false,
        rtk_terminal: false,
        no_rtk: false,
    };
    assert_eq!(
        ValidatedInitRequest::try_from(&bad_init)
            .expect_err("apply without target")
            .exit_code(),
        ExitCode::UsageOrConfig
    );
}

// ---------------------------------------------------------------------------
// 5. Draft 2020-12 JSON Schema verification on typed CLI output DTOs
// ---------------------------------------------------------------------------

#[test]
fn typed_cli_output_dtos_emit_valid_draft_2020_12_json_schemas() {
    fn assert_schema_props(schema_val: &Value, expected_props: &[&str], label: &str) {
        assert_eq!(
            schema_val["$schema"], "https://json-schema.org/draft/2020-12/schema",
            "{label} must emit Draft 2020-12 schema"
        );
        let props = schema_val["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{label}: missing schema properties in {schema_val}"));
        let actual: BTreeSet<&str> = props.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = expected_props.iter().copied().collect();
        assert_eq!(actual, expected, "{label}: schema property mismatch");
    }

    assert_schema_props(
        &serde_json::to_value(schema_for!(JsonErrorEnvelope)).expect("ser"),
        &["error"],
        "JsonErrorEnvelope",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(JsonErrorDetail)).expect("ser"),
        &["code", "kind", "message"],
        "JsonErrorDetail",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(InitDryRunDto)).expect("ser"),
        &["applied", "content", "created", "dry_run", "path"],
        "InitDryRunDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(SelfPathDto)).expect("ser"),
        &["path"],
        "SelfPathDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(ListInstalledDto)).expect("ser"),
        &["kind", "profiles", "user_dir"],
        "ListInstalledDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(ListItemDto)).expect("ser"),
        &["description", "id", "kind"],
        "ListItemDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(ShowPackDto)).expect("ser"),
        &[
            "conflicts",
            "defaultWith",
            "description",
            "extensions",
            "hasDetect",
            "hasTasks",
            "id",
            "kind",
            "pinnedByIntent",
            "profileSettingsCount",
            "requires",
            "workspaceSettingsCount",
        ],
        "ShowPackDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(ExportDistReportDto)).expect("ser"),
        &[
            "alias_bundles",
            "canonical_bundles",
            "checksum_count",
            "dry_run",
            "out_dir",
            "planned_paths",
            "sha256sums",
        ],
        "ExportDistReportDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(DevTestReportDto)).expect("ser"),
        &["bats_suite", "rust_suite"],
        "DevTestReportDto",
    );
}

// ---------------------------------------------------------------------------
// 6. `LegacyTarget` + `compat_vspcli` + `RuntimeSettings` tests
// ---------------------------------------------------------------------------

#[test]
fn legacy_target_completion_shell_and_runtime_settings_compat_translations() {
    // LegacyTarget parse / Display / FromStr / Default
    assert_eq!(LegacyTarget::default(), LegacyTarget::Workspace);
    for (raw, expected) in [
        ("workspace", LegacyTarget::Workspace),
        ("profile", LegacyTarget::Profile),
        ("global", LegacyTarget::Global),
    ] {
        let parsed = LegacyTarget::parse(raw).expect("valid target");
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), raw);
        assert_eq!(parsed.to_string(), raw);
        assert_eq!(raw.parse::<LegacyTarget>().expect("from_str"), expected);
    }
    let bad_target = LegacyTarget::parse("invalid").expect_err("invalid target");
    assert_eq!(bad_target.exit_code(), ExitCode::UsageOrConfig);
    assert!(bad_target
        .to_string()
        .contains("apply: invalid --target 'invalid'"));

    // Translation coverage across LegacyTarget variants and rejections
    let s = |items: &[&str]| -> Vec<String> { items.iter().map(|x| (*x).to_string()).collect() };
    assert_eq!(
        translate(&s(&["apply", "--target=workspace", "./repo"])),
        Translation::Vsp {
            argv: s(&["sync", "--", "./repo"]),
            exit: ExitMapping::PassThrough,
            notes: Vec::new(),
        }
    );
    assert_eq!(
        translate(&s(&["apply", "--target=profile", "--profile", "rust"])),
        Translation::Vsp {
            argv: s(&["sync", "-p", "rust"]),
            exit: ExitMapping::PassThrough,
            notes: Vec::new(),
        }
    );
    assert_eq!(
        translate(&s(&["apply", "--target=global", "--dry-run"])),
        Translation::Vsp {
            argv: s(&["--dry-run", "sync", "--user"]),
            exit: ExitMapping::PassThrough,
            notes: Vec::new(),
        }
    );
    assert!(matches!(
        translate(&s(&["apply", "--target=workspace", "--profile", "rust"])),
        Translation::Reject(msg) if msg.contains("--profile requires --target=profile")
    ));
    assert!(matches!(
        translate(&s(&["apply", "--target=profile", "./repo"])),
        Translation::Reject(msg) if msg.contains("--target=profile requires --profile")
    ));
    assert!(matches!(
        translate(&s(&["apply", "--target=global", "./repo"])),
        Translation::Reject(msg) if msg.contains("--target=global accepts no --profile and no path")
    ));
    assert!(matches!(
        translate(&s(&["apply", "--target=bogus"])),
        Translation::Reject(msg) if msg.contains("invalid --target 'bogus'")
    ));

    // CompletionShell reuse parity in compat_vspcli
    let catalog = load_embedded().expect("embedded catalog");
    for shell in [
        CompletionShell::Bash,
        CompletionShell::Zsh,
        CompletionShell::Fish,
    ] {
        let via_str = render_completions(shell.as_str(), &catalog).expect("via str");
        let via_enum = render_completions_for_shell(shell, &catalog);
        assert_eq!(via_str, via_enum);
    }
    assert_eq!(
        render_completions("csh", &catalog)
            .expect_err("invalid shell")
            .exit_code(),
        ExitCode::UsageOrConfig
    );

    // Pure RuntimeSettings-backed compat detection & env-forced hint (zero env mutation)
    let forced = RuntimeSettings::from_map(&HashMap::from([(
        COMPAT_ENV_VAR.to_string(),
        "1".to_string(),
    )]));
    let not_forced = RuntimeSettings::from_map(&HashMap::from([(
        COMPAT_ENV_VAR.to_string(),
        "true".to_string(),
    )]));
    let os_args = |items: &[&str]| -> Vec<OsString> { items.iter().map(OsString::from).collect() };

    let native_argv = os_args(&["/usr/local/bin/vsp", "sync", "-p", "rust"]);
    assert_eq!(
        legacy_args_from_argv_with_settings(&native_argv, &not_forced),
        None
    );
    assert_eq!(
        legacy_args_from_argv_with_settings(&native_argv, &forced),
        Some(os_args(&["sync", "-p", "rust"]))
    );
    assert!(env_forced_mode_hint_with_settings(&native_argv, &forced)
        .expect("hint when env forced")
        .contains("VSP_COMPAT_VSPCLI=1 is set"));
    assert_eq!(
        env_forced_mode_hint_with_settings(&native_argv, &not_forced),
        None
    );

    let symlink_argv = os_args(&["/usr/local/bin/vspcli", "--list"]);
    assert_eq!(
        legacy_args_from_argv_with_settings(&symlink_argv, &not_forced),
        Some(os_args(&["--list"]))
    );
    assert_eq!(
        env_forced_mode_hint_with_settings(&symlink_argv, &forced),
        None,
        "argv[0]=vspcli should not emit env-forced hint"
    );

    let subcmd_argv = os_args(&["vsp", COMPAT_SUBCOMMAND, "--list"]);
    assert_eq!(
        legacy_args_from_argv_with_settings(&subcmd_argv, &not_forced),
        Some(os_args(&["--list"]))
    );
    assert_eq!(
        env_forced_mode_hint_with_settings(&subcmd_argv, &forced),
        None,
        "explicit compat-vspcli subcommand should not emit env-forced hint"
    );
}
