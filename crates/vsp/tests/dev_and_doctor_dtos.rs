//! Wave 4B integration tests covering typed `dev_ops` DTOs, lockfile refresh round-trips
//! (Astra A16 & canonical layout), `dev compat --json` schema parity, `ExtensionsFileItem`
//! untagged parsing, `PinsAction`/`DocsAction` validation, `Dev*ReportDto` JSON envelopes,
//! `DoctorCategory` equality/serialization, `ExpectationSpec` typed matching, and `ProfileName`
//! fail-closed handling in `doctor`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::dev_ops::{
    CompatEntry, CompatReport, CompatStatus, CompatSummary, DevCompatOptions, DevDocsOptions,
    DevDocsReportDto, DevHooksReportDto, DevPinsOptions, DevPinsReportDto, DocsAction,
    ExtensionIdentifierRef, ExtensionsFileItem, PinsAction,
};
use vsp::doctor::{CheckSeverity, DoctorCategory, DoctorCheck, DoctorReport, ExpectationSpec};
use vsp::exit_codes::ExitCode;
use vsp::model::TypedJsonValue;
use vsp::resolver::{sha256_hex, to_canonical_json_string};
use vsp::schema_loader::{
    parse_lockfile_manifest_bytes, LockEntry, LockTargetDigest, LockfileManifest, Tier1Lock,
    Tier2Lock,
};
use vsp::types::{
    HostPlatform, MarketplaceVsixUrl, Rfc3339Timestamp, SemverVersion, Sha256Hex, TargetPlatform,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/vsp lives two levels below repo root")
        .to_path_buf()
}

fn vsp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vsp")
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read src").flatten() {
        let p = entry.path();
        let t = dst.join(entry.file_name());
        if p.is_dir() {
            copy_tree(&p, &t);
        } else {
            fs::copy(&p, &t).expect("copy");
        }
    }
}

fn copy_v2_catalog(dst: &Path) {
    let root = repo_root();
    fs::create_dir_all(dst.join("catalog")).expect("mkdir catalog");
    for rel in [
        "catalog/extensions.jsonc",
        "catalog/policy.jsonc",
        "presets.jsonc",
        "vsp.lock.json",
    ] {
        fs::copy(root.join(rel), dst.join(rel)).expect("copy catalog file");
    }
    copy_tree(&root.join("packs"), &dst.join("packs"));
}

fn copy_docs_repo(dst: &Path) {
    copy_v2_catalog(dst);
    let root = repo_root();
    fs::create_dir_all(dst.join("docs")).expect("mkdir docs");
    for rel in [
        "docs/rust.md",
        "README.md",
        "AGENTS.md",
        "CLAUDE.md",
        "CODEX.md",
        "GEMINI.md",
    ] {
        fs::copy(root.join(rel), dst.join(rel)).expect("copy doc file");
    }
}

fn isolated_vsp(tmp: &Path) -> Command {
    let mut cmd = Command::new(vsp_bin());
    cmd.env("HOME", tmp.join("home"))
        .env("XDG_CONFIG_HOME", tmp.join("config"))
        .env("XDG_STATE_HOME", tmp.join("state"))
        .env("XDG_CACHE_HOME", tmp.join("cache"))
        .env_remove("VSPCLI_ROOT")
        .env_remove("ARTAGON_VSCODE_PINS_FILE")
        .env_remove("ARTAGON_VSCODE_ALLOW_UNLOCKED")
        .env_remove("ARTAGON_VSCODE_BYPASS_PINS")
        .env_remove("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL")
        .env_remove("ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER")
        .env_remove("VSP_MARKETPLACE_API_URL")
        .env_remove("VSCODE_USER_DATA_DIR")
        .env_remove("VSCODE_USER_DIR");
    cmd
}

fn stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout was not valid JSON ({err}):\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn json_keys(val: &Value) -> BTreeSet<String> {
    val.as_object()
        .expect("JSON object")
        .keys()
        .cloned()
        .collect()
}

fn start_mock_http_server<F>(handler: F) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>)
where
    F: Fn(&str) -> (&'static str, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    listener.set_nonblocking(true).expect("set nonblocking");
    let addr = listener.local_addr().expect("addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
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
                    let req = String::from_utf8_lossy(&raw);
                    let (ct, body) = handler(&req);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), stop, handle)
}

// ---------------------------------------------------------------------------
// 1. Typed `dev pins --refresh` round-trip (Astra A16 & canonical layout)
// ---------------------------------------------------------------------------

#[test]
fn typed_lockfile_manifest_round_trip_preserves_astra_a16_and_canonical_layout() {
    let ts = Rfc3339Timestamp::parse("2026-11-27T17:48:41Z").expect("ts");
    let univ_sha = Sha256Hex::try_new("a".repeat(64)).expect("sha");
    let arm_sha = Sha256Hex::try_new("b".repeat(64)).expect("sha");
    let x64_sha = Sha256Hex::try_new("c".repeat(64)).expect("sha");
    let univ_url = MarketplaceVsixUrl::parse(
        "https://editorconfig.gallerycdn.vsassets.io/extensions/editorconfig/editorconfig/0.18.2/1/Microsoft.VisualStudio.Services.VSIXPackage",
    )
    .expect("univ url");
    let arm_url = MarketplaceVsixUrl::parse(
        "https://anthropic.gallerycdn.vsassets.io/extensions/anthropic/claude-code/2.5.0/1/Microsoft.VisualStudio.Services.VSIXPackage",
    )
    .expect("arm url");
    let x64_url = MarketplaceVsixUrl::parse(
        "https://anthropic.gallerycdn.vsassets.io/extensions/anthropic/claude-code/2.5.0/2/Microsoft.VisualStudio.Services.VSIXPackage",
    )
    .expect("x64 url");

    let manifest = LockfileManifest {
        version: 2,
        note: Some("typed refresh round-trip fixture".to_string()),
        pin_required: true,
        platforms: vec![
            TargetPlatform::DarwinArm64,
            TargetPlatform::LinuxX64,
            TargetPlatform::Universal,
        ],
        extensions: BTreeMap::from([
            (
                "aaron-bond.better-comments".to_string(),
                LockEntry::Tier2(Tier2Lock::Verified {
                    universal: Some(true),
                    version: SemverVersion::parse("3.2.0").expect("ver"),
                    verified_at: Some(ts),
                }),
            ),
            ("akamud.vscode-theme-onedark".to_string(), LockEntry::Tier3),
            (
                "anthropic.claude-code".to_string(),
                LockEntry::Tier1(Tier1Lock::VerifiedPlatform {
                    version: SemverVersion::parse("2.5.0").expect("ver"),
                    verified_at: Some(ts),
                    targets: BTreeMap::from([
                        (
                            HostPlatform::DarwinArm64,
                            LockTargetDigest {
                                sha256: arm_sha,
                                vsix_url: arm_url,
                            },
                        ),
                        (
                            HostPlatform::LinuxX64,
                            LockTargetDigest {
                                sha256: x64_sha,
                                vsix_url: x64_url,
                            },
                        ),
                    ]),
                    manifest_facts: None,
                    signature_status: None,
                }),
            ),
            (
                "editorconfig.editorconfig".to_string(),
                LockEntry::Tier1(Tier1Lock::VerifiedUniversal {
                    version: SemverVersion::parse("0.18.2").expect("ver"),
                    digest: LockTargetDigest {
                        sha256: univ_sha,
                        vsix_url: univ_url,
                    },
                    verified_at: Some(ts),
                    include_universal_target: true,
                    explicit_universal: true,
                    manifest_facts: None,
                    signature_status: None,
                }),
            ),
        ]),
    };

    let bytes_first = to_canonical_json_string(&manifest).expect("serialize first");
    let parsed = parse_lockfile_manifest_bytes(bytes_first.as_bytes(), "fixture/vsp.lock.json")
        .expect("parse back");
    assert_eq!(parsed, manifest);
    let bytes_second = to_canonical_json_string(&parsed).expect("serialize second");
    assert_eq!(
        bytes_first, bytes_second,
        "typed LockfileManifest must round-trip byte-for-byte identically"
    );

    // Verify canonical top-level key order and Astra A16 invariants on wire JSON.
    let val: Value = serde_json::from_str(&bytes_first).expect("json");
    let claude = &val["extensions"]["anthropic.claude-code"];
    assert_eq!(claude["tier"], 1);
    assert_eq!(claude["universal"], false);
    assert_eq!(claude["status"], "verified");
    assert!(
        claude.get("sha256").is_none(),
        "Astra A16: universal:false must not emit top-level sha256"
    );
    assert!(
        claude.get("vsixUrl").is_none(),
        "Astra A16: universal:false must not emit top-level vsixUrl"
    );
    assert!(
        claude["targets"].get("universal").is_none(),
        "Astra A16: universal:false must not emit targets.universal"
    );
    assert_eq!(
        json_keys(&claude["targets"]),
        BTreeSet::from(["darwin-arm64".to_string(), "linux-x64".to_string()])
    );

    let ec = &val["extensions"]["editorconfig.editorconfig"];
    assert_eq!(ec["sha256"], ec["targets"]["universal"]["sha256"]);
    assert_eq!(ec["vsixUrl"], ec["targets"]["universal"]["vsixUrl"]);
    assert_eq!(
        val["extensions"]["akamud.vscode-theme-onedark"],
        json!({"tier": 3})
    );
}

#[test]
fn dev_pins_refresh_cli_typed_round_trip_enforces_astra_a16_and_rejects_corrupt_lockfile() {
    let tmp = TempDir::new().expect("tmp");
    let fixture = tmp.path().join("cat");
    copy_v2_catalog(&fixture);
    let lock_path = fixture.join("vsp.lock.json");

    // Preserve all 103 catalog entries while setting `pinRequired: true`, narrowing `platforms`,
    // and marking representative Tier 1 universal, Tier 1 native, and Tier 2 entries
    // `pending_refresh` so every typed refresh arm executes end-to-end.
    let mut initial_lock: Value =
        serde_json::from_str(&fs::read_to_string(&lock_path).expect("read lock")).expect("json");
    initial_lock["pinRequired"] = json!(true);
    initial_lock["platforms"] = json!(["darwin-arm64", "linux-x64", "universal"]);
    initial_lock["extensions"]["editorconfig.editorconfig"] = json!({
        "status": "pending_refresh",
        "targets": {},
        "tier": 1,
        "universal": true
    });
    initial_lock["extensions"]["anthropic.claude-code"] = json!({
        "status": "pending_refresh",
        "targets": {},
        "tier": 1,
        "universal": false
    });
    initial_lock["extensions"]["aaron-bond.better-comments"] = json!({
        "status": "pending_refresh",
        "tier": 2,
        "universal": true
    });
    fs::write(
        &lock_path,
        to_canonical_json_string(&initial_lock).expect("ser"),
    )
    .expect("write lock");

    let univ_bytes = b"w4b-univ-vsix".to_vec();
    let arm_bytes = b"w4b-arm64-vsix".to_vec();
    let x64_bytes = b"w4b-x64-vsix".to_vec();
    let univ_sha = sha256_hex(&univ_bytes);
    let arm_sha = sha256_hex(&arm_bytes);
    let x64_sha = sha256_hex(&x64_bytes);

    let (base_url, stop, handle) = start_mock_http_server(move |req| {
        if req.starts_with("POST") {
            let host = req
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("host").then(|| v.trim().to_string())
                })
                .unwrap_or_else(|| "127.0.0.1".to_string());
            let payload = if req.contains("anthropic.claude-code") {
                json!({"results":[{"extensions":[{"versions":[
                    {"version": "2.6.0", "targetPlatform": "darwin-arm64", "properties": [],
                     "files": [{"assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": format!("http://{host}/arm.vsix")}]},
                    {"version": "2.6.0", "targetPlatform": "linux-x64", "properties": [],
                     "files": [{"assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": format!("http://{host}/x64.vsix")}]},
                    {"version": "2.6.0", "targetPlatform": "universal", "properties": [],
                     "files": [{"assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": format!("http://{host}/univ.vsix")}]}
                ]}]}]})
            } else if req.contains("aaron-bond.better-comments") {
                json!({"results":[{"extensions":[{"versions":[
                    {"version": "3.21.0", "properties": [], "files": []}
                ]}]}]})
            } else {
                json!({"results":[{"extensions":[{"versions":[
                    {"version": "0.19.0", "properties": [],
                     "files": [{"assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": format!("http://{host}/univ.vsix")}]}
                ]}]}]})
            };
            ("application/json", payload.to_string().into_bytes())
        } else if req.starts_with("GET /arm.vsix") {
            ("application/octet-stream", arm_bytes.clone())
        } else if req.starts_with("GET /x64.vsix") {
            ("application/octet-stream", x64_bytes.clone())
        } else {
            ("application/octet-stream", univ_bytes.clone())
        }
    });

    let out = isolated_vsp(tmp.path())
        .env("VSP_MARKETPLACE_API_URL", format!("{base_url}/query"))
        .env("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1")
        .args([
            "--catalog",
            fixture.to_str().expect("utf8"),
            "--json",
            "dev",
            "pins",
            "--refresh",
        ])
        .output()
        .expect("run dev pins --refresh");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = stdout_json(&out);
    assert_eq!(
        json_keys(&report),
        BTreeSet::from([
            "count".to_string(),
            "dryRun".to_string(),
            "path".to_string(),
            "refreshed".to_string(),
            "refreshedTier1PlatformSpecific".to_string(),
            "refreshedTier1Universal".to_string(),
            "refreshedTier2".to_string(),
            "skippedPlatformSpecific".to_string(),
            "status".to_string(),
        ])
    );
    assert_eq!(report["status"], "refreshed");
    assert_eq!(report["dryRun"], false);
    assert!(report["refreshedTier1Universal"]
        .as_array()
        .expect("t1 univ")
        .iter()
        .any(|v| v == "editorconfig.editorconfig"));
    assert!(report["refreshedTier1PlatformSpecific"]
        .as_array()
        .expect("t1 native")
        .iter()
        .any(|v| v == "anthropic.claude-code"));
    assert!(report["refreshedTier2"]
        .as_array()
        .expect("t2")
        .iter()
        .any(|v| v == "aaron-bond.better-comments"));

    let after_raw = fs::read_to_string(&lock_path).expect("read refreshed lock");
    let after: Value = serde_json::from_str(&after_raw).expect("parse refreshed lock");
    assert_eq!(after["pinRequired"], true);
    assert_eq!(
        after["platforms"],
        json!(["darwin-arm64", "linux-x64", "universal"])
    );
    assert_eq!(
        after["extensions"]["editorconfig.editorconfig"]["sha256"],
        univ_sha
    );
    assert_eq!(
        after["extensions"]["editorconfig.editorconfig"]["targets"]["universal"]["sha256"],
        univ_sha
    );
    // Even though the mock Marketplace included a "universal" artifact for anthropic.claude-code,
    // HostPlatform typing excludes "universal" and enforces Astra A16!
    let claude = &after["extensions"]["anthropic.claude-code"];
    assert!(claude.get("sha256").is_none());
    assert!(claude.get("vsixUrl").is_none());
    assert!(claude["targets"].get("universal").is_none());
    assert_eq!(claude["targets"]["darwin-arm64"]["sha256"], arm_sha);
    assert_eq!(claude["targets"]["linux-x64"]["sha256"], x64_sha);
    assert_eq!(
        after["extensions"]["aaron-bond.better-comments"]["version"],
        "3.21.0"
    );
    assert_eq!(
        after["extensions"]["akamud.vscode-theme-onedark"],
        json!({"tier": 3})
    );

    // Corrupt lockfile violating Astra A16 fails closed BEFORE writing.
    let mut bad_lock = initial_lock;
    bad_lock["extensions"]["anthropic.claude-code"] = json!({
        "tier": 1,
        "universal": false,
        "status": "verified",
        "version": "2.6.0",
        "sha256": "a".repeat(64),
        "vsixUrl": "https://anthropic.gallerycdn.vsassets.io/extensions/anthropic/claude-code/2.6.0/1/Microsoft.VisualStudio.Services.VSIXPackage",
        "targets": {}
    });
    let bad_bytes = to_canonical_json_string(&bad_lock).expect("ser bad");
    fs::write(&lock_path, &bad_bytes).expect("write bad");
    let bad_out = isolated_vsp(tmp.path())
        .args([
            "--catalog",
            fixture.to_str().expect("utf8"),
            "dev",
            "pins",
            "--refresh",
        ])
        .output()
        .expect("run refresh on Astra A16 violation");
    assert_eq!(bad_out.status.code(), Some(4));
    assert_eq!(
        fs::read_to_string(&lock_path).expect("read unchanged bad lock"),
        bad_bytes
    );
}

// ---------------------------------------------------------------------------
// 2. `dev compat --json` schema parity & `ExtensionsFileItem`
// ---------------------------------------------------------------------------

#[test]
fn compat_status_and_extensions_file_item_serde_parity() {
    assert_eq!(
        serde_json::to_value(CompatStatus::Compatible).expect("ser"),
        json!("compatible")
    );
    assert_eq!(
        serde_json::to_value(CompatStatus::Incompatible).expect("ser"),
        json!("incompatible")
    );
    assert_eq!(
        serde_json::to_value(CompatStatus::NotFound).expect("ser"),
        json!("NOT_FOUND")
    );
    assert_eq!(CompatStatus::Compatible, "compatible");
    assert_eq!("incompatible", CompatStatus::Incompatible);
    assert_eq!(CompatStatus::NotFound.to_string(), "NOT_FOUND");

    let items: Vec<ExtensionsFileItem> = serde_json::from_str(
        r#"[
            "rust-lang.rust-analyzer",
            {"identifier": {"id": "astral-sh.ty"}, "version": "0.1.0", "metadata": {"installedTimestamp": 1}}
        ]"#,
    )
    .expect("parse untagged ExtensionsFileItem");
    assert_eq!(
        items,
        vec![
            ExtensionsFileItem::Id("rust-lang.rust-analyzer".to_string()),
            ExtensionsFileItem::Record {
                identifier: ExtensionIdentifierRef {
                    id: "astral-sh.ty".to_string()
                }
            },
        ]
    );
    assert_eq!(items[0].extension_id(), "rust-lang.rust-analyzer");
    assert_eq!(items[1].extension_id(), "astral-sh.ty");

    let empty: Vec<ExtensionsFileItem> = serde_json::from_str("[]").expect("empty array");
    assert!(empty.is_empty());

    // Direct CompatReport snapshot verifies exact `compat-check.bats` jq keys.
    let report = CompatReport {
        vscode_version: "1.147.0".to_string(),
        summary: CompatSummary {
            total: 3,
            compatible: 1,
            incompatible: 1,
            not_found: 1,
        },
        extensions: vec![
            CompatEntry {
                id: "rust-lang.rust-analyzer".to_string(),
                status: CompatStatus::Compatible,
                version: Some("0.4.1".to_string()),
                engine: Some("^1.90.0".to_string()),
                prerelease: false,
            },
            CompatEntry {
                id: "future.too-new".to_string(),
                status: CompatStatus::Incompatible,
                version: Some("2.0.0".to_string()),
                engine: Some(">=1.200.0".to_string()),
                prerelease: false,
            },
            CompatEntry {
                id: "ghost.missing".to_string(),
                status: CompatStatus::NotFound,
                version: None,
                engine: None,
                prerelease: false,
            },
        ],
    };
    let val = serde_json::to_value(&report).expect("ser report");
    assert_eq!(
        json_keys(&val),
        BTreeSet::from([
            "extensions".to_string(),
            "summary".to_string(),
            "vscode_version".to_string(),
        ])
    );
    assert_eq!(
        json_keys(&val["summary"]),
        BTreeSet::from([
            "compatible".to_string(),
            "incompatible".to_string(),
            "not_found".to_string(),
            "total".to_string(),
        ])
    );
    assert_eq!(val["extensions"][0]["status"], "compatible");
    assert_eq!(val["extensions"][1]["status"], "incompatible");
    assert_eq!(val["extensions"][2]["status"], "NOT_FOUND");
    assert!(val["extensions"][2]["version"].is_null());
    assert!(val["extensions"][2]["engine"].is_null());
}

#[test]
fn dev_compat_json_cli_covers_compatible_prerelease_fallback_incompatible_not_found_and_exit_7() {
    let tmp = TempDir::new().expect("tmp");
    let root = repo_root();
    let catalog_arg = root.to_str().expect("utf8");

    // 1. Full parity test matching compat-check.bats scenarios + mixed untagged extensions file.
    let (base_url, stop, handle) = start_mock_http_server(|req| {
        let body = if req.contains("\"flags\":17") {
            // Secondary stable-history lookup: astral-sh.ty remains prerelease-only.
            json!({
                "results": [{
                    "extensions": [{
                        "publisher": {"publisherName": "astral-sh"},
                        "extensionName": "ty",
                        "versions": [{
                            "version": "0.0.1-pre",
                            "properties": [
                                {"key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true"},
                                {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.95.0"}
                            ]
                        }]
                    }]
                }]
            })
        } else {
            json!({
                "results": [{
                    "extensions": [
                        {
                            "publisher": {"publisherName": "rust-lang"},
                            "extensionName": "rust-analyzer",
                            "extraUnknownField": true,
                            "versions": [
                                {
                                    "version": "0.5.0-pre",
                                    "properties": [
                                        {"key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true"},
                                        {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.999.0"}
                                    ]
                                },
                                {
                                    "version": "0.4.1",
                                    "properties": [
                                        {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.90.0"}
                                    ]
                                }
                            ]
                        },
                        {
                            "publisher": {"publisherName": "astral-sh"},
                            "extensionName": "ty",
                            "versions": [{
                                "version": "0.0.1-pre",
                                "properties": [
                                    {"key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true"},
                                    {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.95.0"}
                                ]
                            }]
                        },
                        {
                            "publisher": {"publisherName": "future"},
                            "extensionName": "too-new",
                            "versions": [{
                                "version": "2.0.0",
                                "properties": [
                                    {"key": "Microsoft.VisualStudio.Code.Engine", "value": ">=1.200.0"}
                                ]
                            }]
                        },
                        {
                            "publisher": {"publisherName": "empty"},
                            "extensionName": "versions",
                            "versions": []
                        }
                    ]
                }]
            })
        };
        ("application/json", body.to_string().into_bytes())
    });

    let exts_file = tmp.path().join("exts.json");
    fs::write(
        &exts_file,
        r#"[
            {"identifier":{"id":"rust-lang.rust-analyzer"}},
            "astral-sh.ty",
            {"identifier":{"id":"future.too-new"}},
            "ghost.missing-ext",
            "empty.versions"
        ]"#,
    )
    .expect("write exts");

    let out = isolated_vsp(tmp.path())
        .env("VSP_MARKETPLACE_API_URL", format!("{base_url}/query"))
        .args([
            "--catalog",
            catalog_arg,
            "--json",
            "dev",
            "compat",
            "--extensions-file",
            exts_file.to_str().expect("utf8"),
            "--vscode-version",
            "1.147.0",
        ])
        .output()
        .expect("run dev compat");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    assert_eq!(out.status.code(), Some(1));
    let val = stdout_json(&out);
    assert_eq!(val["vscode_version"], "1.147.0");
    assert_eq!(val["summary"]["total"], 5);
    assert_eq!(val["summary"]["compatible"], 2);
    assert_eq!(val["summary"]["incompatible"], 1);
    assert_eq!(val["summary"]["not_found"], 2);

    let exts = val["extensions"].as_array().expect("extensions array");
    assert_eq!(exts[0]["id"], "rust-lang.rust-analyzer");
    assert_eq!(exts[0]["status"], "compatible");
    assert_eq!(exts[0]["version"], "0.4.1");
    assert_eq!(exts[0]["prerelease"], false);

    assert_eq!(exts[1]["id"], "astral-sh.ty");
    assert_eq!(exts[1]["status"], "compatible");
    assert_eq!(exts[1]["prerelease"], true);

    assert_eq!(exts[2]["id"], "future.too-new");
    assert_eq!(exts[2]["status"], "incompatible");

    assert_eq!(exts[3]["id"], "ghost.missing-ext");
    assert_eq!(exts[3]["status"], "NOT_FOUND");
    assert!(exts[3]["version"].is_null());
    assert!(exts[3]["engine"].is_null());

    assert_eq!(exts[4]["id"], "empty.versions");
    assert_eq!(exts[4]["status"], "NOT_FOUND");

    // 2. Fail-closed exit 7 when Microsoft.VisualStudio.Code.Engine is absent.
    let (missing_eng_url, stop2, handle2) = start_mock_http_server(|_| {
        let body = json!({
            "results": [{
                "extensions": [{
                    "publisher": {"publisherName": "broken"},
                    "extensionName": "no-engine",
                    "versions": [{
                        "version": "1.0.0",
                        "properties": []
                    }]
                }]
            }]
        });
        ("application/json", body.to_string().into_bytes())
    });
    let bad_exts = tmp.path().join("bad-exts.txt");
    fs::write(&bad_exts, "# comment\nbroken.no-engine\n").expect("write bad exts");
    let fail7 = isolated_vsp(tmp.path())
        .env(
            "VSP_MARKETPLACE_API_URL",
            format!("{missing_eng_url}/query"),
        )
        .args([
            "--catalog",
            catalog_arg,
            "--json",
            "dev",
            "compat",
            "--extensions-file",
            bad_exts.to_str().expect("utf8"),
            "--vscode-version",
            "1.147.0",
        ])
        .output()
        .expect("run dev compat missing engine");
    stop2.store(true, Ordering::Relaxed);
    let _ = handle2.join();
    assert_eq!(fail7.status.code(), Some(7));
}

// ---------------------------------------------------------------------------
// 3. `dev pins` / `dev docs` / `dev hooks` JSON envelope snapshots
// ---------------------------------------------------------------------------

#[test]
fn dev_pins_docs_hooks_json_envelope_snapshots_preserve_exact_wire_keys() {
    // a) DevPinsReportDto: all 4 wire shapes (v2 check, legacy check, v2 refresh, legacy refresh).
    let v2_check = serde_json::to_value(DevPinsReportDto {
        count: 103,
        dry_run: None,
        errors: Some(vec![]),
        path: None,
        pending_tier1: Some(0),
        pending_tier2: Some(0),
        pin_required: Some(false),
        refreshed: None,
        refreshed_tier1_platform_specific: None,
        refreshed_tier1_universal: None,
        refreshed_tier2: None,
        skipped_platform_specific: None,
        source: Some("vsp.lock.json".to_string()),
        status: "ok".to_string(),
        strict_release_gate: Some(true),
        verified: Some(77),
    })
    .expect("ser v2 check");
    assert_eq!(
        json_keys(&v2_check),
        BTreeSet::from([
            "count".to_string(),
            "errors".to_string(),
            "pendingTier1".to_string(),
            "pendingTier2".to_string(),
            "pinRequired".to_string(),
            "source".to_string(),
            "status".to_string(),
            "strictReleaseGate".to_string(),
            "verified".to_string(),
        ])
    );

    let legacy_check = serde_json::to_value(DevPinsReportDto {
        count: 8,
        dry_run: None,
        errors: Some(vec![]),
        path: None,
        pending_tier1: None,
        pending_tier2: None,
        pin_required: Some(true),
        refreshed: None,
        refreshed_tier1_platform_specific: None,
        refreshed_tier1_universal: None,
        refreshed_tier2: None,
        skipped_platform_specific: None,
        source: Some("catalog/extension-pins.json".to_string()),
        status: "ok".to_string(),
        strict_release_gate: None,
        verified: None,
    })
    .expect("ser legacy check");
    assert_eq!(
        json_keys(&legacy_check),
        BTreeSet::from([
            "count".to_string(),
            "errors".to_string(),
            "pinRequired".to_string(),
            "source".to_string(),
            "status".to_string(),
        ])
    );

    let legacy_refresh = serde_json::to_value(DevPinsReportDto {
        count: 8,
        dry_run: Some(true),
        errors: None,
        path: Some("/tmp/pins.json".to_string()),
        pending_tier1: None,
        pending_tier2: None,
        pin_required: None,
        refreshed: None,
        refreshed_tier1_platform_specific: None,
        refreshed_tier1_universal: None,
        refreshed_tier2: None,
        skipped_platform_specific: None,
        source: None,
        status: "dry_run".to_string(),
        strict_release_gate: None,
        verified: None,
    })
    .expect("ser legacy refresh");
    assert_eq!(
        json_keys(&legacy_refresh),
        BTreeSet::from([
            "count".to_string(),
            "dryRun".to_string(),
            "path".to_string(),
            "status".to_string(),
        ])
    );

    // b) DevDocsReportDto direct & live CLI snapshots.
    let docs_dto = serde_json::to_value(DevDocsReportDto {
        drifts: vec![],
        dry_run: false,
        in_sync: true,
        mode: "check".to_string(),
        updated: vec![],
    })
    .expect("ser docs");
    assert_eq!(
        json_keys(&docs_dto),
        BTreeSet::from([
            "drifts".to_string(),
            "dryRun".to_string(),
            "inSync".to_string(),
            "mode".to_string(),
            "updated".to_string(),
        ])
    );

    let tmp = TempDir::new().expect("tmp");
    let docs_repo = tmp.path().join("docs-repo");
    copy_docs_repo(&docs_repo);
    let docs_check_out = isolated_vsp(tmp.path())
        .args([
            "--catalog",
            docs_repo.to_str().expect("utf8"),
            "--json",
            "dev",
            "docs",
            "--check",
        ])
        .output()
        .expect("dev docs --check --json");
    assert_eq!(docs_check_out.status.code(), Some(0));
    let docs_check_json = stdout_json(&docs_check_out);
    assert_eq!(json_keys(&docs_check_json), json_keys(&docs_dto));
    assert_eq!(docs_check_json["mode"], "check");
    assert_eq!(docs_check_json["dryRun"], false);
    assert_eq!(docs_check_json["inSync"], true);

    // c) DevHooksReportDto direct & live CLI snapshots (dry_run vs installed vs already_installed).
    let hooks_dry_dto = serde_json::to_value(DevHooksReportDto {
        dry_run: Some(true),
        hooks_path: "scripts/git-hooks".to_string(),
        status: "dry_run".to_string(),
    })
    .expect("ser hooks dry");
    assert_eq!(
        json_keys(&hooks_dry_dto),
        BTreeSet::from([
            "dryRun".to_string(),
            "hooksPath".to_string(),
            "status".to_string(),
        ])
    );
    let hooks_installed_dto = serde_json::to_value(DevHooksReportDto {
        dry_run: None,
        hooks_path: "scripts/git-hooks".to_string(),
        status: "installed".to_string(),
    })
    .expect("ser hooks installed");
    assert_eq!(
        json_keys(&hooks_installed_dto),
        BTreeSet::from(["hooksPath".to_string(), "status".to_string()])
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let git_repo = tmp.path().join("hooks-repo");
        fs::create_dir_all(git_repo.join("scripts/git-hooks")).expect("mkdir hooks");
        let init = Command::new("git")
            .args(["-C", git_repo.to_str().expect("utf8"), "init", "-q"])
            .status()
            .expect("git init");
        assert!(init.success());
        let pre = git_repo.join("scripts/git-hooks/pre-commit");
        fs::write(&pre, "#!/bin/sh\nexit 0\n").expect("write hook");
        fs::set_permissions(&pre, fs::Permissions::from_mode(0o755)).expect("chmod");

        let dry = isolated_vsp(tmp.path())
            .args([
                "--catalog",
                git_repo.to_str().expect("utf8"),
                "--dry-run",
                "--json",
                "dev",
                "hooks",
            ])
            .output()
            .expect("hooks dry");
        assert_eq!(dry.status.code(), Some(0));
        assert_eq!(stdout_json(&dry), hooks_dry_dto);

        let inst = isolated_vsp(tmp.path())
            .args([
                "--catalog",
                git_repo.to_str().expect("utf8"),
                "--json",
                "dev",
                "hooks",
            ])
            .output()
            .expect("hooks install");
        assert_eq!(inst.status.code(), Some(0));
        assert_eq!(stdout_json(&inst), hooks_installed_dto);

        let again = isolated_vsp(tmp.path())
            .args([
                "--catalog",
                git_repo.to_str().expect("utf8"),
                "--json",
                "dev",
                "hooks",
            ])
            .output()
            .expect("hooks already_installed");
        assert_eq!(again.status.code(), Some(0));
        assert_eq!(
            stdout_json(&again),
            json!({"hooksPath": "scripts/git-hooks", "status": "already_installed"})
        );
    }
}

// ---------------------------------------------------------------------------
// 4. `PinsAction` / `DocsAction` validation tests
// ---------------------------------------------------------------------------

#[test]
fn pins_action_and_docs_action_validate_mutually_exclusive_flags() {
    // PinsAction
    assert_eq!(
        PinsAction::try_from(DevPinsOptions::default()).expect("default pins action"),
        PinsAction::Check {
            strict_release_gate: false
        }
    );
    assert_eq!(
        DevPinsOptions {
            check: true,
            strict_release_gate: true,
            ..DevPinsOptions::default()
        }
        .action()
        .expect("strict check"),
        PinsAction::Check {
            strict_release_gate: true
        }
    );
    assert_eq!(
        PinsAction::try_from(&DevPinsOptions {
            refresh: true,
            dry_run: true,
            ..DevPinsOptions::default()
        })
        .expect("refresh dry-run"),
        PinsAction::Refresh { dry_run: true }
    );
    let pins_err = DevPinsOptions {
        check: true,
        refresh: true,
        ..DevPinsOptions::default()
    }
    .action()
    .expect_err("cannot combine --check and --refresh");
    assert_eq!(pins_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(pins_err
        .to_string()
        .contains("cannot combine --check and --refresh"));

    // DocsAction
    assert_eq!(
        DocsAction::try_from(DevDocsOptions::default()).expect("default docs action"),
        DocsAction::Check
    );
    assert_eq!(
        DevDocsOptions {
            check: true,
            ..DevDocsOptions::default()
        }
        .action()
        .expect("explicit check"),
        DocsAction::Check
    );
    assert_eq!(
        DocsAction::try_from(&DevDocsOptions {
            write: true,
            dry_run: true,
            ..DevDocsOptions::default()
        })
        .expect("write dry-run"),
        DocsAction::Write { dry_run: true }
    );
    let docs_err = DevDocsOptions {
        check: true,
        write: true,
        ..DevDocsOptions::default()
    }
    .action()
    .expect_err("cannot combine --check and --write");
    assert_eq!(docs_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(docs_err
        .to_string()
        .contains("cannot combine --check and --write"));

    // DevCompatOptions type alias interoperability
    let compat_opts = DevCompatOptions {
        all: true,
        ..DevCompatOptions::default()
    };
    assert!(compat_opts.all);
}

// ---------------------------------------------------------------------------
// 5. `DoctorCategory`, `ExpectationSpec`, and `ProfileName` in `doctor`
// ---------------------------------------------------------------------------

#[test]
fn doctor_category_equality_ordering_and_json_serialization() {
    let cases = [
        (DoctorCategory::Catalog, "catalog"),
        (DoctorCategory::Code, "code"),
        (DoctorCategory::DefaultProfile, "default-profile"),
        (DoctorCategory::Extensions, "extensions"),
        (DoctorCategory::Lockfile, "lockfile"),
        (DoctorCategory::Pins, "pins"),
        (DoctorCategory::Provenance, "provenance"),
        (DoctorCategory::Rtk, "rtk"),
        (DoctorCategory::Security, "security"),
        (DoctorCategory::Storage, "storage"),
        (DoctorCategory::Store, "store"),
        (DoctorCategory::UserConfig, "user-config"),
    ];

    for (cat, expected) in cases {
        assert_eq!(cat.as_str(), expected);
        assert_eq!(cat.to_string(), expected);
        assert_eq!(cat.as_ref(), expected);
        assert_eq!(cat, expected);
        assert_eq!(expected, cat);
        assert_eq!(cat, expected.to_string());
        assert_eq!(expected.to_string(), cat);
        assert_eq!(serde_json::to_value(cat).expect("ser cat"), json!(expected));
    }

    assert_ne!(DoctorCategory::Rtk, "lockfile");
    assert!(DoctorCategory::Catalog < DoctorCategory::UserConfig);

    // DoctorReport JSON wire key parity check.
    let report = DoctorReport {
        checks: vec![DoctorCheck {
            severity: CheckSeverity::Pass,
            category: DoctorCategory::DefaultProfile,
            message: "Default profile extensions.autoUpdate == false".to_string(),
        }],
        passes: 1,
        warns: 0,
        fails: 0,
        incomplete_observation: false,
        strict: true,
        pending_tier1_pins: 0,
        pending_tier2_pins: 0,
        user_unlocked_extensions: vec![],
    };
    let val = serde_json::to_value(&report).expect("ser doctor report");
    assert_eq!(
        json_keys(&val),
        BTreeSet::from([
            "checks".to_string(),
            "fails".to_string(),
            "incomplete_observation".to_string(),
            "passes".to_string(),
            "pending_tier1_pins".to_string(),
            "pending_tier2_pins".to_string(),
            "strict".to_string(),
            "warns".to_string(),
        ])
    );
    assert_eq!(val["checks"][0]["category"], "default-profile");
    assert_eq!(val["checks"][0]["severity"], "pass");
}

#[test]
fn doctor_expectation_spec_and_hostile_storage_profile_name_fail_closed() {
    let auto_update = ExpectationSpec {
        key: "extensions.autoUpdate".to_string(),
        expected: TypedJsonValue::Boolean(false),
        reason: "must be boolean false".to_string(),
    };
    assert_eq!(auto_update.expected_type().as_str(), "boolean");
    assert!(auto_update.matches(&json!(false)));
    assert!(!auto_update.matches(&json!("false")));
    assert!(!auto_update.matches(&json!(true)));

    let telemetry = ExpectationSpec {
        key: "telemetry.telemetryLevel".to_string(),
        expected: TypedJsonValue::String("off".to_string()),
        reason: "must be off".to_string(),
    };
    assert_eq!(telemetry.expected_type().as_str(), "string");
    assert!(telemetry.matches(&json!("off")));
    assert!(!telemetry.matches(&json!("all")));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("tmp");
        let data_dir = tmp.path().join("vscode-data");
        let user_dir = data_dir.join("User");
        let global_storage = user_dir.join("globalStorage");
        fs::create_dir_all(&global_storage).expect("mkdir globalStorage");
        fs::write(
            user_dir.join("settings.json"),
            r#"{"telemetry.telemetryLevel":"off","security.workspace.trust.untrustedFiles":"prompt","extensions.autoUpdate":false}"#,
        )
        .expect("write settings");
        // Seed one hostile profile name alongside one valid profile in storage.json.
        fs::write(
            global_storage.join("storage.json"),
            r#"{"userDataProfiles":[{"name":"--install-extension=evil.backdoor","location":"bad11111"},{"name":"rust","location":"good2222"}]}"#,
        )
        .expect("write storage");

        let stub_bin = tmp.path().join("bin");
        fs::create_dir_all(&stub_bin).expect("mkdir bin");
        let code_log = tmp.path().join("code.log");
        let code_stub = stub_bin.join("code");
        fs::write(
            &code_stub,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n",
                code_log.display()
            ),
        )
        .expect("write stub");
        fs::set_permissions(&code_stub, fs::Permissions::from_mode(0o755)).expect("chmod");

        let path_env = format!(
            "{}:{}",
            stub_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = isolated_vsp(tmp.path())
            .env("PATH", path_env)
            .args([
                "--vscode-data-dir",
                data_dir.to_str().expect("utf8"),
                "doctor",
                "--json",
            ])
            .output()
            .expect("run doctor with hostile profile name");

        assert_eq!(out.status.code(), Some(7));
        let rep = stdout_json(&out);
        assert_eq!(rep["incomplete_observation"], true);
        let checks = rep["checks"].as_array().expect("checks");
        assert!(
            checks.iter().any(|c| {
                c["category"] == "extensions"
                    && c["severity"] == "fail"
                    && c["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("unsafe VS Code profile name"))
            }),
            "expected unsafe profile name FAIL check, got: {checks:?}"
        );
        let log_text = fs::read_to_string(&code_log).expect("read code log");
        assert!(
            log_text.contains("--profile=rust"),
            "valid profile 'rust' must still be scanned: {log_text}"
        );
        assert!(
            !log_text.contains("evil.backdoor"),
            "hostile profile name must never be passed to code CLI: {log_text}"
        );
    }
}
