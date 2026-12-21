//! Regression tests for the 10 Wave-2 cross-task integration glue items wired into
//! `release/v3.1.0-rc`:
//! 1. `sync.rs`: `vsp sync --user` writes `"extensions.autoUpdate": "off"` (preserving `v3.1.0`
//!    legacy boolean `false` doctor grace).
//! 2. `sync.rs`: `enforce_autonomy_gate` enforces catalog `autonomyDenyList` rules on bundle
//!    import (`vsp sync --from`) and workspace/profile sync.
//! 3. `sync.rs`: `req.user_overlay.warnings` propagates into `SyncReport.warnings`.
//! 4. `cli.rs`: `vsp detect --explain` prints `Autonomy findings` in plain-text mode for both
//!    0-toolchain and N-toolchain workspaces.
//! 5. `cli.rs`: `vsp show --pack <id>` displays `pinnedByIntent` keys and reasons in text & JSON.
//! 6. `policy.rs`: `audit_settings_inventory` catches redundant top-level keys even when an
//!    earlier `[lang]` override block declares the same inner key.
//! 7. `schema_loader.rs` + `dev_ops.rs`: `LockEntry` round-trips optional `manifestFacts` &
//!    `signatureStatus`, and `vsp dev pins --refresh` persists them and enforces manifest
//!    admission on a cold VSIX cache.
//! 8. `doctor.rs`: wires `evaluate_auto_update_delay` (`>= 24h`), `find_exempt_publisher_drifts`,
//!    signature-unverified/failed lockfile reporting, and `impersonates` security findings.
//! 9. `policy.rs`: enforces compromise/impersonator `advisory`, forbids `supersededByBuiltin` in
//!    active packs, validates `vetting` records strictly, and preserves `v3.1.0` grace on the
//!    shipped catalog.
//! 10. `plan.rs`: surfaces `supersededByBuiltin.feature` name in `Plan.warnings` and plain-text
//!     `vsp diff` output.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::doctor::{
    run_doctor_with_host_and_sandbox, CheckSeverity, DoctorCategory, HostOsInfo,
    SandboxHostCapability,
};
use vsp::model::{BuiltinSupersession, ExtensionRecord, ExtensionStatus, ExtensionVettingRecord};
use vsp::policy::{audit_settings_inventory, validate_repository};
use vsp::resolver::sha256_hex;
use vsp::schema_loader::{load_embedded, parse_lockfile_manifest_bytes, RawLockfileDto};
use vsp::sync::{run_sync, SyncOptions};
use vsp::user_config::{apply_user_config_at_date, parse_user_config};
use vsp::vsix::{ManifestFacts, SignatureStatus};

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

#[cfg(unix)]
fn write_executable_script(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, contents).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

fn build_store_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let offset = u32::try_from(out.len()).expect("zip offset fits u32");
        let crc = crc32(data);
        let len = u32::try_from(data.len()).expect("entry len fits u32");
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).expect("name len fits u16");

        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len()).expect("cd offset fits u32");
    let cd_size = u32::try_from(central.len()).expect("cd size fits u32");
    let count = u16::try_from(entries.len()).expect("entry count fits u16");
    out.extend_from_slice(&central);

    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

struct MockServerGuard {
    addr: SocketAddr,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockServerGuard {
    fn stop_inner(&mut self) {
        if let Some(handle) = self.handle.take() {
            if let Ok(mut s) = TcpStream::connect(self.addr) {
                let _ = s.write_all(b"GET /__shutdown HTTP/1.1\r\nHost: localhost\r\n\r\n");
            }
            let _ = handle.join();
        }
    }
}

impl Drop for MockServerGuard {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn spawn_mock_http_server<F>(max_requests: usize, handler: F) -> (String, MockServerGuard)
where
    F: Fn(&str, &str) -> (u16, &'static str, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}");
    let handle = thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut req_buf = vec![0u8; 64 * 1024];
            let mut total = 0usize;
            while total < req_buf.len() {
                let n = stream.read(&mut req_buf[total..]).unwrap_or(0);
                if n == 0 {
                    break;
                }
                total += n;
                if let Some(hdr_end) = req_buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr_str = String::from_utf8_lossy(&req_buf[..hdr_end]);
                    let content_len: usize = hdr_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if total >= hdr_end + 4 + content_len {
                        break;
                    }
                }
            }
            let head = String::from_utf8_lossy(&req_buf[..total]);
            let mut parts = head.lines().next().unwrap_or("").split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");
            if path == "/__shutdown" {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                break;
            }
            let (status, ctype, body) = handler(method, path);
            let reason = match status {
                200 => "OK",
                404 => "Not Found",
                _ => "Error",
            };
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    (
        base_url,
        MockServerGuard {
            addr,
            handle: Some(handle),
        },
    )
}

fn minimal_catalog_dir(
    extensions_map_json: &str,
    core_profile_exts: &[&str],
    lock_json: &str,
) -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    fs::create_dir_all(tmp.path().join("catalog")).expect("mkdir catalog");
    fs::create_dir_all(tmp.path().join("packs")).expect("mkdir packs");
    let extensions_jsonc = format!(
        r#"{{
  "version": 2,
  "defaults": {{ "capabilities": ["core"], "ux": "crisp" }},
  "groupOrder": ["General"],
  "blockedPublishers": [],
  "extensions": {extensions_map_json}
}}"#
    );
    fs::write(
        tmp.path().join("catalog/extensions.jsonc"),
        extensions_jsonc,
    )
    .expect("write extensions");
    fs::copy(
        repo_root().join("catalog/policy.jsonc"),
        tmp.path().join("catalog/policy.jsonc"),
    )
    .expect("copy policy");
    let core_pack = json!({
        "version": 2,
        "id": "core",
        "kind": "capability",
        "description": "Core",
        "extensions": { "profile": core_profile_exts }
    });
    fs::write(
        tmp.path().join("packs/core.jsonc"),
        serde_json::to_string_pretty(&core_pack).expect("core pack"),
    )
    .expect("write core pack");
    fs::write(
        tmp.path().join("packs/crisp.jsonc"),
        r#"{ "version": 2, "id": "crisp", "kind": "ux", "description": "Crisp" }"#,
    )
    .expect("write crisp pack");
    fs::write(
        tmp.path().join("presets.jsonc"),
        r#"{ "version": 2, "presets": { "general": { "packs": ["core", "crisp"] } }, "legacyAliases": {} }"#,
    )
    .expect("write presets");
    fs::write(tmp.path().join("vsp.lock.json"), lock_json).expect("write lock");
    tmp
}

#[test]
fn glue01_user_sync_writes_autoupdate_off_and_doctor_accepts_legacy_false() {
    let catalog = load_embedded().expect("embedded catalog");
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("vscode-data");

    let opts = SyncOptions {
        user: true,
        preset: Some("general".to_string()),
        vscode_data_dir: Some(data_dir.clone()),
        no_rtk: true,
        ..SyncOptions::default()
    };

    let report = run_sync(&catalog, &opts).expect("user default sync succeeds");
    assert_eq!(report.files_written.len(), 1);
    let written = fs::read_to_string(&report.files_written[0]).expect("read User/settings.json");
    let parsed: Value = serde_json::from_str(&written).expect("valid json");
    assert_eq!(
        parsed.get("extensions.autoUpdate"),
        Some(&json!("off")),
        "vsp sync --user must write string \"off\", not boolean false"
    );

    let host_linux = HostOsInfo {
        os: "linux".to_string(),
        release: "ubuntu-24.04".to_string(),
        arch: "x86_64".to_string(),
    };
    let sandbox_ok = SandboxHostCapability {
        available: true,
        detail: "bwrap available".to_string(),
    };

    // Doctor --strict passes all DefaultProfile checks cleanly on the freshly synced Default profile.
    let doc_off = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(&data_dir),
        true,
        None,
        Some(&host_linux),
        Some(&sandbox_ok),
        None,
    );
    let default_checks_off: Vec<_> = doc_off
        .checks
        .iter()
        .filter(|c| c.category == DoctorCategory::DefaultProfile)
        .collect();
    assert!(
        !default_checks_off.is_empty()
            && default_checks_off
                .iter()
                .all(|c| c.severity == CheckSeverity::Pass),
        "all DefaultProfile checks must pass with extensions.autoUpdate=\"off\": {default_checks_off:?}"
    );
    assert!(default_checks_off
        .iter()
        .any(|c| c.message.contains("extensions.autoUpdate == off")));

    // Legacy boolean `false` now warns (and fails `--strict`) after v3.1.0 migration grace ended.
    let user_settings_path = data_dir.join("User/settings.json");
    let mut legacy_obj = parsed.as_object().expect("object").clone();
    legacy_obj.insert("extensions.autoUpdate".to_string(), json!(false));
    fs::write(
        &user_settings_path,
        serde_json::to_string_pretty(&legacy_obj).expect("ser"),
    )
    .expect("write legacy settings");

    let doc_legacy = run_doctor_with_host_and_sandbox(
        &catalog,
        Some(&data_dir),
        true,
        None,
        Some(&host_linux),
        Some(&sandbox_ok),
        None,
    );
    let default_checks_legacy: Vec<_> = doc_legacy
        .checks
        .iter()
        .filter(|c| c.category == DoctorCategory::DefaultProfile)
        .collect();
    assert!(
        default_checks_legacy.iter().any(|c| {
            c.severity == CheckSeverity::Warn
                && c.message.contains("extensions.autoUpdate=false")
                && c.message.contains("\"off\"")
        }),
        "legacy boolean false must warn/fail --strict after v3.1.0 grace ended: {default_checks_legacy:?}"
    );
    assert!(
        doc_legacy.warns > 0,
        "legacy boolean false must trigger strict doctor failure: {doc_legacy:?}"
    );
}

#[test]
fn glue02_sync_enforce_autonomy_gate_enforces_catalog_policy_on_bundle_and_workspace() {
    let catalog = load_embedded().expect("embedded catalog");
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("vscode-data");

    // Settings that pass the hardcoded floor alone (no `autoApprove`/`skipPermissions`)
    // but violate catalog `policy.jsonc` rules (`denyObjectFields`, `denyPositiveNumberKeys`,
    // `requireValues`, `denyFalseKeys`).
    let unsafe_settings = json!({
        "chat.defaultConfiguration": { "mode": "autopilot" },
        "chat.editing.autoAcceptDelay": 5,
        "chat.mcp.autostart": "newAndOutdated",
        "chat.tools.terminal.enableAutoApprove": true
    });
    let bundle_path = tmp.path().join("unsafe.code-profile");
    let bundle = json!({
        "name": "Unsafe",
        "settings": unsafe_settings,
        "extensions": { "enabled": [] }
    });
    fs::write(
        &bundle_path,
        serde_json::to_string_pretty(&bundle).expect("bundle json"),
    )
    .expect("write bundle");

    let bundle_opts = SyncOptions {
        from_bundle: Some(bundle_path),
        profile: Some("UnsafeImport".to_string()),
        vscode_data_dir: Some(data_dir.clone()),
        no_rtk: true,
        ..SyncOptions::default()
    };

    let err = run_sync(&catalog, &bundle_opts)
        .expect_err("bundle import with catalog-policy autonomy violations must refuse");
    assert_eq!(err.exit_code().as_i32(), 5, "expected exit 5; got: {err}");
    let msg = err.to_string();
    assert!(
        msg.contains("chat.defaultConfiguration")
            && msg.contains("chat.editing.autoAcceptDelay")
            && msg.contains("chat.mcp.autostart"),
        "error must cite catalog-policy violations; got: {msg}"
    );
    assert!(
        !data_dir.join("User/globalStorage/storage.json").exists(),
        "refused sync must not mutate storage.json"
    );

    // Also verify workspace sync's own `enforce_autonomy_gate` enforces catalog-policy-only rules
    // (e.g. `denyPositiveNumberKeys`) independently of user-config validation.
    let ws_dir = tmp.path().join("ws");
    fs::create_dir_all(&ws_dir).expect("mkdir ws");
    let mut ws_catalog = catalog.clone();
    ws_catalog
        .modules
        .get_mut("core-editor")
        .expect("core-editor")
        .workspace_settings
        .as_mut()
        .expect("workspace settings")
        .insert("chat.editing.autoAcceptDelay".to_string(), json!(2));

    let ws_opts = SyncOptions {
        workspace_path: Some(ws_dir.clone()),
        preset: Some("general".to_string()),
        no_rtk: true,
        ..SyncOptions::default()
    };

    let ws_err = run_sync(&ws_catalog, &ws_opts)
        .expect_err("workspace sync with catalog-policy autonomy violation must refuse");
    assert_eq!(ws_err.exit_code().as_i32(), 5);
    assert!(
        ws_err.to_string().contains("chat.editing.autoAcceptDelay"),
        "expected autoAcceptDelay refusal; got: {ws_err}"
    );
    assert!(
        !ws_dir.join(".vscode/settings.json").exists(),
        "refused workspace sync must not write .vscode/settings.json"
    );
}

#[test]
fn glue03_sync_propagates_user_overlay_warnings_into_sync_report() {
    let mut catalog = load_embedded().expect("embedded catalog");
    let tmp = TempDir::new().expect("tempdir");

    // Pre-removal deprecated setting in user config emits a deprecation warning on 2026-12-01.
    let cfg = parse_user_config(
        r#"{
            "version": 1,
            "profiles": {
                "warn-prof": {
                    "extends": "general",
                    "overrides": {
                        "chat.detectParticipant.enabled": false,
                        "chat.useNestedAgentsMdFiles": false
                    }
                }
            }
        }"#,
        Path::new("<test-user-config>"),
    )
    .expect("parse user config");
    let overlay = apply_user_config_at_date(&mut catalog, &cfg, "2026-12-01").expect("overlay");
    assert!(
        !overlay.warnings.is_empty(),
        "pre-removal deprecated settings must produce user_overlay.warnings"
    );

    // 1. Workspace sync propagates overlay warnings.
    let ws_dir = tmp.path().join("ws");
    fs::create_dir_all(&ws_dir).expect("mkdir ws");
    let ws_opts = SyncOptions {
        workspace_path: Some(ws_dir),
        preset: Some("warn-prof".to_string()),
        user_overlay: overlay.clone(),
        no_rtk: true,
        ..SyncOptions::default()
    };

    let ws_report = run_sync(&catalog, &ws_opts).expect("workspace sync succeeds");
    assert!(
        ws_report
            .warnings
            .iter()
            .any(|w| w.contains("chat.detectParticipant.enabled")),
        "workspace SyncReport.warnings must include user_overlay warnings; got: {:?}",
        ws_report.warnings
    );

    // 2. Default user sync propagates overlay warnings.
    let data_dir = tmp.path().join("vscode-data");
    let user_opts = SyncOptions {
        user: true,
        preset: Some("warn-prof".to_string()),
        vscode_data_dir: Some(data_dir),
        user_overlay: overlay,
        no_rtk: true,
        ..SyncOptions::default()
    };

    let user_report = run_sync(&catalog, &user_opts).expect("user sync succeeds");
    assert!(
        user_report
            .warnings
            .iter()
            .any(|w| w.contains("chat.useNestedAgentsMdFiles")),
        "user SyncReport.warnings must include user_overlay warnings; got: {:?}",
        user_report.warnings
    );
}

#[test]
fn glue04_detect_explain_emits_autonomy_findings_in_text_mode_for_zero_and_nonzero_toolchains() {
    let tmp = TempDir::new().expect("tempdir");

    // Case A: 0 detected toolchains + unsafe `.vscode/settings.json` -> exit 3 AND stdout lists findings.
    let empty_ws = tmp.path().join("empty-unsafe");
    fs::create_dir_all(empty_ws.join(".vscode")).expect("mkdir .vscode");
    fs::write(
        empty_ws.join(".vscode/settings.json"),
        r#"{ "chat.tools.global.autoApprove": true }"#,
    )
    .expect("write unsafe settings");

    let out_zero = Command::new(vsp_bin())
        .args(["detect", "--explain", empty_ws.to_str().expect("utf8")])
        .output()
        .expect("run vsp detect --explain (0 toolchains)");
    assert_eq!(
        out_zero.status.code(),
        Some(3),
        "0 toolchains must exit 3; stdout={}, stderr={}",
        String::from_utf8_lossy(&out_zero.stdout),
        String::from_utf8_lossy(&out_zero.stderr)
    );
    let stdout_zero = String::from_utf8_lossy(&out_zero.stdout);
    assert!(
        stdout_zero.contains("Autonomy findings (1):")
            && stdout_zero.contains("chat.tools.global.autoApprove"),
        "plain-text detect --explain must print autonomy findings even with 0 toolchains; stdout={stdout_zero}"
    );

    // Case B: Rust workspace + catalog-policy unsafe setting -> exit 0 AND stdout lists findings.
    let rust_ws = tmp.path().join("rust-unsafe");
    fs::create_dir_all(rust_ws.join(".vscode")).expect("mkdir .vscode");
    fs::write(
        rust_ws.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(
        rust_ws.join(".vscode/settings.json"),
        r#"{ "chat.defaultConfiguration": { "mode": "autopilot" } }"#,
    )
    .expect("write unsafe rust settings");

    let out_rust = Command::new(vsp_bin())
        .args(["detect", "--explain", rust_ws.to_str().expect("utf8")])
        .output()
        .expect("run vsp detect --explain (rust)");
    assert!(
        out_rust.status.success(),
        "rust workspace detect failed: {}",
        String::from_utf8_lossy(&out_rust.stderr)
    );
    let stdout_rust = String::from_utf8_lossy(&out_rust.stdout);
    assert!(
        stdout_rust.contains("Autonomy findings (1):")
            && stdout_rust.contains("chat.defaultConfiguration"),
        "plain-text detect --explain must print autonomy findings for detected workspaces; stdout={stdout_rust}"
    );
}

#[test]
fn glue05_show_pack_surfaces_pinned_by_intent_in_text_and_json() {
    // Text output for `rust` pack must surface `pinnedByIntent` key and reason.
    let text_out = Command::new(vsp_bin())
        .args(["show", "--pack", "rust"])
        .output()
        .expect("run vsp show --pack rust");
    assert!(
        text_out.status.success(),
        "show --pack rust failed: {}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let stdout_text = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        stdout_text.contains("Pinned by intent (1):")
            && stdout_text.contains("rust-analyzer.diagnostics.experimental.enable"),
        "text output must show pinnedByIntent section and key; got:\n{stdout_text}"
    );

    // JSON output for `rust` pack must include `pinnedByIntent` map.
    let json_out = Command::new(vsp_bin())
        .args(["show", "--pack", "rust", "--json"])
        .output()
        .expect("run vsp show --pack rust --json");
    assert!(json_out.status.success());
    let parsed: Value = serde_json::from_slice(&json_out.stdout).expect("parse json");
    let reason = parsed["pinnedByIntent"]["rust-analyzer.diagnostics.experimental.enable"]
        .as_str()
        .expect("pinnedByIntent entry in JSON");
    assert!(!reason.trim().is_empty());

    // Pack with no `pinnedByIntent` omits the optional JSON field cleanly.
    let core_out = Command::new(vsp_bin())
        .args(["show", "--pack", "core-editor", "--json"])
        .output()
        .expect("run vsp show --pack core-editor --json");
    assert!(core_out.status.success());
    let core_json: Value = serde_json::from_slice(&core_out.stdout).expect("parse core json");
    assert!(
        core_json.get("pinnedByIntent").is_none(),
        "empty pinnedByIntent must be omitted in JSON: {core_json}"
    );
}

#[test]
fn glue06_audit_settings_inventory_decoupled_from_lang_block_seen_keys() {
    let mut catalog = load_embedded().expect("embedded catalog");
    let inv = catalog
        .settings_inventory
        .clone()
        .expect("settings inventory");

    // Insert the default-valued key BOTH inside `[rust]` (ASCII '[' = 91 sorts before 'r' = 114
    // in BTreeMap!) AND at top-level workspace scope of `rust` pack.
    let ws_settings = catalog
        .modules
        .get_mut("rust")
        .expect("rust module")
        .workspace_settings
        .as_mut()
        .expect("rust workspace settings");
    ws_settings.insert(
        "[rust]".to_string(),
        json!({ "rust-analyzer.cachePriming.numThreads": "physical" }),
    );
    ws_settings.insert(
        "rust-analyzer.cachePriming.numThreads".to_string(),
        json!("physical"),
    );

    let audit = audit_settings_inventory(&catalog, &inv);
    assert!(
        audit
            .redundant_keys
            .iter()
            .any(|(pack, key)| pack == "rust" && key == "rust-analyzer.cachePriming.numThreads"),
        "top-level redundant key must still be flagged when an earlier [rust] block declares the same key; got: {:?}",
        audit.redundant_keys
    );
    assert!(
        audit
            .violations
            .iter()
            .any(|v| v.message.contains("rust-analyzer.cachePriming.numThreads")),
        "rust pack must emit a hard violation for the redundant top-level key; got: {:?}",
        audit.violations
    );
}

#[test]
fn glue07_lockfile_manifest_facts_and_signature_status_roundtrip_and_cold_cache_refresh() {
    let sha_a = "a".repeat(64);
    let url_a = "https://acme.gallerycdn.vsassets.io/extensions/acme/tool/1.0.0/1/Microsoft.VisualStudio.Services.VSIXPackage";

    // 1. Legacy lockfile without manifestFacts/signatureStatus parses cleanly and omits them on write.
    let legacy_json = serde_json::to_vec(&json!({
        "extensions": {
            "acme.tool": {
                "sha256": sha_a,
                "status": "verified",
                "targets": { "universal": { "sha256": sha_a, "vsixUrl": url_a } },
                "tier": 1,
                "universal": true,
                "verifiedAt": "2026-12-01T00:00:00Z",
                "version": "1.0.0",
                "vsixUrl": url_a
            }
        },
        "pinRequired": true,
        "platforms": ["darwin-arm64"],
        "version": 2
    }))
    .expect("ser legacy");
    let legacy_manifest = parse_lockfile_manifest_bytes(&legacy_json, "<legacy>").expect("parse");
    let legacy_entry = &legacy_manifest.extensions["acme.tool"];
    assert!(legacy_entry.manifest_facts().is_none());
    assert!(legacy_entry.signature_status().is_none());
    let reserialized_legacy =
        serde_json::to_value(RawLockfileDto::from(&legacy_manifest)).expect("ser dto");
    assert!(reserialized_legacy["extensions"]["acme.tool"]
        .get("manifestFacts")
        .is_none());
    assert!(reserialized_legacy["extensions"]["acme.tool"]
        .get("signatureStatus")
        .is_none());

    // 2. Populated manifestFacts + signatureStatus round-trips identically.
    let v1_facts = ManifestFacts {
        activation_events: vec!["onLanguage:rust".to_string()],
        browser: None,
        extension_dependencies: Vec::new(),
        extension_pack: Vec::new(),
        license: Some("MIT".to_string()),
        main: Some("./out/extension.js".to_string()),
        native_binaries: Vec::new(),
    };
    let enriched_json = serde_json::to_vec(&json!({
        "extensions": {
            "acme.tool": {
                "manifestFacts": v1_facts,
                "sha256": sha_a,
                "signatureStatus": "verified",
                "status": "verified",
                "targets": { "universal": { "sha256": sha_a, "vsixUrl": url_a } },
                "tier": 1,
                "universal": true,
                "verifiedAt": "2026-12-01T00:00:00Z",
                "version": "1.0.0",
                "vsixUrl": url_a
            }
        },
        "pinRequired": true,
        "platforms": ["darwin-arm64"],
        "version": 2
    }))
    .expect("ser enriched");
    let enriched_manifest =
        parse_lockfile_manifest_bytes(&enriched_json, "<enriched>").expect("parse enriched");
    let enriched_entry = &enriched_manifest.extensions["acme.tool"];
    assert_eq!(enriched_entry.manifest_facts(), Some(&v1_facts));
    assert_eq!(
        enriched_entry.signature_status(),
        Some(SignatureStatus::Verified)
    );

    // 3. End-to-end `vsp dev pins --refresh` on a COLD VSIX cache (v1.vsix is NOT in cache_dir!):
    //    `dev_ops.rs` must compare against lockfile `manifestFacts` and refuse `sneaky.dep` (exit 5),
    //    then persist `manifestFacts` + `signatureStatus` when accepted.
    let v2_vsix = build_store_zip(&[(
        "extension/package.json",
        br#"{"publisher":"acme","name":"tool","version":"2.0.0","license":"MIT","extensionDependencies":["sneaky.dep"]}"#,
    )]);
    let v2_sha = sha256_hex(&v2_vsix);
    let initial_lock_str = String::from_utf8(enriched_json).expect("utf8");
    let tmp = minimal_catalog_dir(
        r#"{ "acme.tool": { "publisher": "acme", "group": "General", "status": "active", "universal": true } }"#,
        &["acme.tool"],
        &initial_lock_str,
    );
    let cold_cache = tmp.path().join("cold-vsix-cache");
    fs::create_dir_all(&cold_cache).expect("mkdir cold cache");

    let v2_arc = Arc::new(v2_vsix);
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_for_handler = Arc::clone(&base_holder);
    let v2_for_handler = Arc::clone(&v2_arc);

    let (base_url, _server) = spawn_mock_http_server(8, move |_method, path| {
        let base = base_for_handler.lock().expect("lock base").clone();
        if path == "/extensionquery-sig" {
            let body = serde_json::to_vec(&json!({
                "results": [{
                    "extensions": [{
                        "publisher": { "publisherName": "acme" },
                        "extensionName": "tool",
                        "versions": [{
                            "version": "2.0.0",
                            "targetPlatform": "universal",
                            "properties": [],
                            "files": [
                                { "assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": format!("{base}/v2.vsix") },
                                { "assetType": "Microsoft.VisualStudio.Services.VsixSignature", "source": format!("{base}/v2.sigzip") }
                            ]
                        }]
                    }]
                }]
            }))
            .expect("json");
            (200, "application/json", body)
        } else if path == "/extensionquery" {
            let body = serde_json::to_vec(&json!({
                "results": [{
                    "extensions": [{
                        "publisher": { "publisherName": "acme" },
                        "extensionName": "tool",
                        "versions": [{
                            "version": "2.0.0",
                            "targetPlatform": "universal",
                            "properties": [],
                            "files": [
                                { "assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": format!("{base}/v2.vsix") }
                            ]
                        }]
                    }]
                }]
            }))
            .expect("json");
            (200, "application/json", body)
        } else if path == "/v2.vsix" {
            (200, "application/octet-stream", (*v2_for_handler).clone())
        } else if path == "/v2.sigzip" {
            (200, "application/octet-stream", b"fake-sigzip".to_vec())
        } else {
            (404, "text/plain", b"not found".to_vec())
        }
    });
    *base_holder.lock().expect("set base") = base_url.clone();

    // 3a. Cold-cache refusal without `--accept-manifest-changes` -> exit 5!
    let refused = Command::new(vsp_bin())
        .args([
            "--catalog",
            tmp.path().to_str().expect("utf8"),
            "dev",
            "pins",
            "--refresh",
        ])
        .env(
            "VSP_MARKETPLACE_API_URL",
            format!("{base_url}/extensionquery"),
        )
        .env("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1")
        .env("VSCODE_VSIX_CACHE_DIR", &cold_cache)
        .env("VSP_VSCE_SIGN_BIN", "none")
        .output()
        .expect("run cold-cache pins --refresh");
    assert_eq!(
        refused.status.code(),
        Some(5),
        "cold-cache refresh must refuse added dependency via lockfile manifestFacts; stderr={}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("sneaky.dep"));

    // 3b. Accepted refresh with `VSP_VSCE_SIGN_BIN=none` persists `manifestFacts` + `signatureStatus: "unverified"`.
    let accepted_unverified = Command::new(vsp_bin())
        .args([
            "--catalog",
            tmp.path().to_str().expect("utf8"),
            "dev",
            "pins",
            "--refresh",
            "--accept-manifest-changes",
        ])
        .env(
            "VSP_MARKETPLACE_API_URL",
            format!("{base_url}/extensionquery"),
        )
        .env("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1")
        .env("VSCODE_VSIX_CACHE_DIR", &cold_cache)
        .env("VSP_VSCE_SIGN_BIN", "none")
        .output()
        .expect("run accepted unverified refresh");
    assert!(
        accepted_unverified.status.success(),
        "accepted refresh failed: {}",
        String::from_utf8_lossy(&accepted_unverified.stderr)
    );
    let lock_after_unverified: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join("vsp.lock.json")).expect("read lock"),
    )
    .expect("parse lock");
    let entry_unverified = &lock_after_unverified["extensions"]["acme.tool"];
    assert_eq!(entry_unverified["sha256"].as_str(), Some(v2_sha.as_str()));
    assert_eq!(
        entry_unverified["signatureStatus"].as_str(),
        Some("unverified")
    );
    assert_eq!(
        entry_unverified["manifestFacts"]["extensionDependencies"],
        json!(["sneaky.dep"])
    );

    // 3c. With stub passing `vsce-sign` + `.sigzip` asset -> persists `signatureStatus: "verified"`.
    #[cfg(unix)]
    {
        fs::write(tmp.path().join("vsp.lock.json"), &initial_lock_str).expect("restore lock");
        let ok_sign = tmp.path().join("ok-vsce-sign");
        write_executable_script(&ok_sign, "#!/bin/sh\nexit 0\n");
        let accepted_verified = Command::new(vsp_bin())
            .args([
                "--catalog",
                tmp.path().to_str().expect("utf8"),
                "dev",
                "pins",
                "--refresh",
                "--accept-manifest-changes",
            ])
            .env(
                "VSP_MARKETPLACE_API_URL",
                format!("{base_url}/extensionquery-sig"),
            )
            .env("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1")
            .env("VSCODE_VSIX_CACHE_DIR", &cold_cache)
            .env("VSP_VSCE_SIGN_BIN", &ok_sign)
            .output()
            .expect("run verified refresh");
        assert!(
            accepted_verified.status.success(),
            "verified refresh failed: {}",
            String::from_utf8_lossy(&accepted_verified.stderr)
        );
        let lock_after_verified: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("vsp.lock.json")).expect("read lock"),
        )
        .expect("parse lock");
        assert_eq!(
            lock_after_verified["extensions"]["acme.tool"]["signatureStatus"].as_str(),
            Some("verified")
        );
    }
}

#[cfg(unix)]
#[test]
fn glue08_doctor_auto_update_delay_exempt_drift_signature_unverified_and_impersonates() {
    let sha_a = "a".repeat(64);
    let url_a = "https://acme.gallerycdn.vsassets.io/extensions/acme/tool/1.0.0/1/Microsoft.VisualStudio.Services.VSIXPackage";
    let url_ms = "https://ms-vscode.gallerycdn.vsassets.io/extensions/ms-vscode/cpptools/1.20.0/1/Microsoft.VisualStudio.Services.VSIXPackage";

    let extensions_map_json = r#"{
        "acme.tool": {
            "publisher": "acme",
            "group": "General",
            "status": "active",
            "universal": true
        },
        "ms-vscode.cpptools": {
            "publisher": "ms-vscode",
            "group": "General",
            "status": "active",
            "universal": true
        },
        "evil.rust-analyzer": {
            "publisher": "evil",
            "group": "General",
            "status": "compromised",
            "advisory": "https://example.invalid/advisories/evil-rust-analyzer",
            "impersonates": "rust-lang.rust-analyzer",
            "universal": true
        }
    }"#;
    let lock_json = serde_json::to_string_pretty(&json!({
        "extensions": {
            "acme.tool": {
                "sha256": sha_a,
                "signatureStatus": "unverified",
                "status": "verified",
                "targets": { "universal": { "sha256": sha_a, "vsixUrl": url_a } },
                "tier": 1,
                "universal": true,
                "verifiedAt": "2026-12-01T00:00:00Z",
                "version": "1.0.0",
                "vsixUrl": url_a
            },
            "ms-vscode.cpptools": {
                "sha256": sha_a,
                "signatureStatus": "verified",
                "status": "verified",
                "targets": { "universal": { "sha256": sha_a, "vsixUrl": url_ms } },
                "tier": 1,
                "universal": true,
                "verifiedAt": "2026-12-01T00:00:00Z",
                "version": "1.20.0",
                "vsixUrl": url_ms
            }
        },
        "pinRequired": true,
        "platforms": ["darwin-arm64"],
        "version": 2
    }))
    .expect("lock json");

    let tmp = minimal_catalog_dir(
        extensions_map_json,
        &["acme.tool", "ms-vscode.cpptools"],
        &lock_json,
    );
    let data_dir = tmp.path().join("vscode-data");
    fs::create_dir_all(data_dir.join("User")).expect("mkdir User");
    fs::write(
        data_dir.join("User/settings.json"),
        serde_json::to_string_pretty(&json!({
            "telemetry.telemetryLevel": "off",
            "security.workspace.trust.untrustedFiles": "prompt",
            "extensions.autoUpdate": "off",
            "extensions.autoUpdateDelay": 2
        }))
        .expect("settings json"),
    )
    .expect("write default settings");

    // Fake `code` binary reporting a drifted exempt-publisher extension and an impersonator.
    let bin_dir = tmp.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir fake-bin");
    write_executable_script(
        &bin_dir.join("code"),
        "#!/bin/sh\n\
         case \"$*\" in\n\
           *--version*) printf '1.115.0\\nabcdef\\narm64\\n' ;;\n\
           *--list-extensions*) printf 'ms-vscode.cpptools@1.21.0\\nevil.rust-analyzer@0.1.0\\n' ;;\n\
         esac\n",
    );
    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let out = Command::new(vsp_bin())
        .args([
            "--catalog",
            tmp.path().to_str().expect("utf8"),
            "--vscode-data-dir",
            data_dir.to_str().expect("utf8"),
            "doctor",
            "--strict",
            "--json",
        ])
        .env("PATH", &path_env)
        .output()
        .expect("run vsp doctor --strict --json");
    assert_eq!(
        out.status.code(),
        Some(1),
        "doctor --strict must exit 1 on impersonator + warnings; stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("parse doctor json");
    let checks = report["checks"].as_array().expect("checks array");

    // 1. `extensions.autoUpdateDelay: 2` warns stating minimum 24 hours.
    assert!(
        checks.iter().any(|c| c["category"] == "default-profile"
            && c["severity"] == "warn"
            && c["message"]
                .as_str()
                .is_some_and(|m| m.contains("autoUpdateDelay") && m.contains("24 hours"))),
        "missing autoUpdateDelay < 24h warning in checks: {checks:?}"
    );

    // 2. Lockfile `signatureStatus: "unverified"` warns under lockfile category.
    assert!(
        checks.iter().any(|c| c["category"] == "lockfile"
            && c["severity"] == "warn"
            && c["message"]
                .as_str()
                .is_some_and(|m| m.contains("signature-unverified") && m.contains("acme.tool"))),
        "missing signature-unverified lockfile warning in checks: {checks:?}"
    );

    // 3. Exempt-publisher drift warns naming extension, installed & locked versions, and exemption
    //    (exactly once — deduplicated against generic pin drift).
    let cpptools_pin_warns: Vec<&Value> = checks
        .iter()
        .filter(|c| {
            c["category"] == "pins"
                && c["severity"] == "warn"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("ms-vscode.cpptools"))
        })
        .collect();
    assert_eq!(
        cpptools_pin_warns.len(),
        1,
        "expected exactly 1 deduplicated exempt-publisher drift warning: {cpptools_pin_warns:?}"
    );
    let drift_msg = cpptools_pin_warns[0]["message"].as_str().expect("msg");
    assert!(
        drift_msg.contains("1.21.0")
            && drift_msg.contains("1.20.0")
            && drift_msg.contains("exempt"),
        "exempt drift message must cite both versions and exemption: {drift_msg}"
    );
    assert!(
        checks.iter().any(|c| c["category"] == "extensions"
            && c["severity"] == "pass"
            && c["message"].as_str().is_some_and(
                |m| m.contains("autoUpdateDelay-exempt") && m.contains("ms-vscode.cpptools")
            )),
        "doctor should list installed autoUpdateDelay-exempt publisher extensions: {checks:?}"
    );

    // 4. Impersonator extension emits Fail under Security naming imitated ID + uninstall hint.
    assert!(
        checks.iter().any(|c| c["category"] == "security"
            && c["severity"] == "fail"
            && c["message"]
                .as_str()
                .is_some_and(|m| m.contains("evil.rust-analyzer")
                    && m.contains("rust-lang.rust-analyzer")
                    && m.contains("--uninstall-extension evil.rust-analyzer"))),
        "missing impersonator security fail in checks: {checks:?}"
    );
}

#[test]
fn glue09_policy_compromise_advisory_superseded_by_builtin_and_vetting_enforcement() {
    let base = load_embedded().expect("embedded catalog");

    // 1. Shipped catalog passes validate_repository with 0 violations and 0 warnings (all 103 active extensions vetted).
    let base_report = validate_repository(&base);
    assert!(
        base_report.is_ok(),
        "shipped catalog must remain valid; violations={:?}",
        base_report.violations
    );
    assert!(
        base_report.warnings.is_empty(),
        "batch vetting rollout complete — expected 0 warnings; warnings={:?}",
        base_report.warnings
    );

    // 2. Compromised record without `advisory` fails validation.
    let mut no_advisory = base.clone();
    no_advisory
        .extensions
        .extensions
        .get_mut("jscearcy.rust-doc-viewer")
        .expect("rust-doc-viewer")
        .advisory = None;
    let rep_adv = validate_repository(&no_advisory);
    assert!(
        rep_adv
            .violations
            .iter()
            .any(|v| v.message.contains("jscearcy.rust-doc-viewer")
                && v.message.contains("advisory")),
        "missing compromise advisory must fail; violations={:?}",
        rep_adv.violations
    );

    // 3. Impersonator record without `advisory` fails validation.
    let mut imp_no_adv = base.clone();
    imp_no_adv.extensions.extensions.insert(
        "evil.fake-ext".to_string(),
        ExtensionRecord {
            publisher: "evil".to_string(),
            group: "General".to_string(),
            status: ExtensionStatus::Retired,
            universal: true,
            replaced_by: None,
            pack_members: Vec::new(),
            theme_labels: Vec::new(),
            notes: None,
            compromised_versions: Vec::new(),
            advisory: None,
            impersonates: Some("rust-lang.rust-analyzer".to_string()),
            superseded_by_builtin: None,
            vetting: None,
        },
    );
    let rep_imp = validate_repository(&imp_no_adv);
    assert!(
        rep_imp
            .violations
            .iter()
            .any(|v| v.message.contains("evil.fake-ext") && v.message.contains("advisory")),
        "impersonator missing advisory must fail; violations={:?}",
        rep_imp.violations
    );

    // 4. Active pack extension marked `supersededByBuiltin` fails validation naming the feature.
    let mut builtin_in_pack = base.clone();
    let sample_active_id = "rust-lang.rust-analyzer".to_string();
    builtin_in_pack
        .extensions
        .extensions
        .get_mut(&sample_active_id)
        .expect("active ext")
        .superseded_by_builtin = Some(BuiltinSupersession {
        feature: "Built-in Cargo Runner".to_string(),
        since_version: "1.120.0".to_string(),
    });
    let rep_builtin = validate_repository(&builtin_in_pack);
    assert!(
        rep_builtin
            .violations
            .iter()
            .any(|v| v.message.contains("Built-in Cargo Runner")
                && v.message.contains(&sample_active_id)),
        "supersededByBuiltin active pack extension must fail; violations={:?}",
        rep_builtin.violations
    );

    // 5. Malformed vetting record triggers hard violations, and removing `vetting` from any
    //    active pack extension is also rejected.
    let mut bad_vetting = base.clone();
    bad_vetting
        .extensions
        .extensions
        .get_mut("editorconfig.editorconfig")
        .expect("editorconfig")
        .vetting = None;
    bad_vetting
        .extensions
        .extensions
        .get_mut(&sample_active_id)
        .expect("active ext")
        .vetting = Some(ExtensionVettingRecord {
        publisher: "wrong-publisher".to_string(),
        license: Some("   ".to_string()),
        maintenance_status: "unknown-posture".to_string(),
        registries: vec!["untrusted-registry".to_string()],
        known_incidents: Vec::new(),
        reviewed_at: None,
    });
    let rep_vet = validate_repository(&bad_vetting);
    assert!(rep_vet
        .violations
        .iter()
        .any(|v| v.path.as_deref()
            == Some(&format!("extensions.{sample_active_id}.vetting.publisher"))));
    assert!(rep_vet
        .violations
        .iter()
        .any(|v| v.path.as_deref()
            == Some(&format!("extensions.{sample_active_id}.vetting.license"))));
    assert!(rep_vet.violations.iter().any(|v| v.path.as_deref()
        == Some(&format!(
            "extensions.{sample_active_id}.vetting.maintenanceStatus"
        ))));
    assert!(rep_vet
        .violations
        .iter()
        .any(|v| v.path.as_deref()
            == Some(&format!("extensions.{sample_active_id}.vetting.registries"))));
    assert!(
        rep_vet
            .violations
            .iter()
            .any(|v| v.message.contains("missing a required vetting record")),
        "populated catalog must enforce vetting on other active extensions; violations={:?}",
        rep_vet.violations
    );
}

#[cfg(unix)]
#[test]
fn glue10_plan_diff_surfaces_superseded_by_builtin_feature_name() {
    let sha_a = "a".repeat(64);
    let url_a = "https://acme.gallerycdn.vsassets.io/extensions/acme/tool/1.0.0/1/Microsoft.VisualStudio.Services.VSIXPackage";
    let extensions_map_json = r#"{
        "acme.tool": {
            "publisher": "acme",
            "group": "General",
            "status": "active",
            "universal": true
        },
        "acme.old-blame": {
            "publisher": "acme",
            "group": "General",
            "status": "superseded",
            "supersededByBuiltin": {
                "feature": "Built-in Git Blame Lens",
                "sinceVersion": "1.150.0"
            },
            "universal": true
        }
    }"#;
    let lock_json = serde_json::to_string_pretty(&json!({
        "extensions": {
            "acme.tool": {
                "sha256": sha_a,
                "status": "verified",
                "targets": { "universal": { "sha256": sha_a, "vsixUrl": url_a } },
                "tier": 1,
                "universal": true,
                "verifiedAt": "2026-12-01T00:00:00Z",
                "version": "1.0.0",
                "vsixUrl": url_a
            }
        },
        "pinRequired": true,
        "platforms": ["darwin-arm64"],
        "version": 2
    }))
    .expect("lock json");

    let tmp = minimal_catalog_dir(extensions_map_json, &["acme.tool"], &lock_json);
    let data_dir = tmp.path().join("vscode-data");
    fs::create_dir_all(data_dir.join("User/globalStorage")).expect("mkdir globalStorage");
    fs::write(
        data_dir.join("User/globalStorage/storage.json"),
        r#"{ "userDataProfiles": [ { "location": "prof1", "name": "TestProf" } ] }"#,
    )
    .expect("write storage.json");
    fs::create_dir_all(data_dir.join("User/profiles/prof1")).expect("mkdir prof1");
    fs::write(data_dir.join("User/profiles/prof1/settings.json"), "{}").expect("write settings");

    let bin_dir = tmp.path().join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir fake-bin");
    write_executable_script(
        &bin_dir.join("code"),
        "#!/bin/sh\n\
         case \"$*\" in\n\
           *--version*) printf '1.150.0\\nabcdef\\narm64\\n' ;;\n\
           *--list-extensions*) printf 'acme.tool@1.0.0\\nacme.old-blame@0.9.0\\n' ;;\n\
         esac\n",
    );
    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // 1. Plain-text `vsp diff --check` surfaces the built-in feature name and uninstall action (exit 3 = drift).
    let text_out = Command::new(vsp_bin())
        .args([
            "--catalog",
            tmp.path().to_str().expect("utf8"),
            "diff",
            "--check",
            "-p",
            "TestProf",
            "--preset",
            "general",
            "--vscode-data-dir",
            data_dir.to_str().expect("utf8"),
        ])
        .env("PATH", &path_env)
        .output()
        .expect("run vsp diff (text)");
    assert_eq!(
        text_out.status.code(),
        Some(3),
        "diff --check with unwanted superseded extension must exit 3 (drift); stdout={}, stderr={}",
        String::from_utf8_lossy(&text_out.stdout),
        String::from_utf8_lossy(&text_out.stderr)
    );
    let stdout_text = String::from_utf8_lossy(&text_out.stdout);
    let stderr_text = String::from_utf8_lossy(&text_out.stderr);
    assert!(
        stdout_text.contains("acme.old-blame")
            && stderr_text.contains("Built-in Git Blame Lens")
            && stderr_text.contains("1.150.0"),
        "plain-text vsp diff must surface supersededByBuiltin.feature; stdout:\n{stdout_text}\nstderr:\n{stderr_text}"
    );

    // 2. JSON `vsp diff --check --json` includes both Uninstall extension change and feature warning.
    let json_out = Command::new(vsp_bin())
        .args([
            "--catalog",
            tmp.path().to_str().expect("utf8"),
            "diff",
            "--check",
            "-p",
            "TestProf",
            "--preset",
            "general",
            "--json",
            "--vscode-data-dir",
            data_dir.to_str().expect("utf8"),
        ])
        .env("PATH", &path_env)
        .output()
        .expect("run vsp diff --json");
    assert_eq!(json_out.status.code(), Some(3));
    let plan: Value = serde_json::from_slice(&json_out.stdout).expect("parse plan json");
    assert!(plan["extension_changes"]
        .as_array()
        .expect("ext changes")
        .iter()
        .any(|c| c["id"] == "acme.old-blame" && c["action"] == "uninstall"));
    assert!(plan["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .any(|w| w
            .as_str()
            .is_some_and(|s| s.contains("Built-in Git Blame Lens") && s.contains("1.150.0"))));
}
