//! Integration and contract tests for `T2.3` (Group 5: Extension Vetting & Admission):
//! - `vsp dev audit` (mock Marketplace + Open VSX registries, offline/outage exit `7`,
//!   startup `*` activation audit, atomic `--out`, JSON wire contract + Draft 2020-12 schemas)
//! - VSIX bounded extraction, manifest diffing, `--accept-manifest-changes` refusal/acceptance
//! - `vsce-sign` VSIX signature probing and verification (verified / failed exit `5` / unverified)
//! - Deterministic `extensions-allowed.json` emission in `vsp dev dist` (separate from 37 bundles)
//! - Version-scoped `compromisedVersions` Step 0 removal, advisory check, and built-in supersession
//! - `extensions.autoUpdateDelay >= 24`, exempt publisher drift, and registry preference rules.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};
use tempfile::TempDir;
use vsp::dev_ops::{DevAuditReportDto, ExtensionAuditRecordDto};
use vsp::exit_codes::ExitCode;
use vsp::marketplace::{select_preferred_registry, RegistryPreferenceDecision, RegistrySource};
use vsp::model::{BuiltinSupersession, ExtensionRecord, ExtensionStatus, ExtensionVettingRecord};
use vsp::resolver::{
    compile_code_profile_bundle, compile_extensions_allowed_fragment, sha256_hex,
    EXTENSIONS_ALLOWED_FILENAME,
};
use vsp::schema_loader::load_embedded;
use vsp::vscode::InstalledExtension;
use vsp::vsix::{
    compare_manifest_facts, enforce_manifest_admission, evaluate_auto_update_delay,
    extract_vsix_manifest_facts, extract_vsix_manifest_facts_from_bytes,
    find_exempt_publisher_drifts, probe_vsix_signature_verifier, verify_vsix_signature,
    AutoUpdateDelayAssessment, ExemptPublisherDrift, ManifestDiff, ManifestFacts, SignatureStatus,
    SignatureVerificationReport, MAX_VSIX_MANIFEST_BYTES, MAX_VSIX_ZIP_ENTRIES,
    MIN_AUTO_UPDATE_DELAY_HOURS,
};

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

/// Builds a valid uncompressed (STORE, method 0) ZIP archive in pure Rust with CRC-32 so
/// `unzip -Z1` and `unzip -p` read it natively on every OS without requiring a `zip` binary.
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

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: STORE
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method: STORE
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len()).expect("cd offset fits u32");
    let cd_size = u32::try_from(central.len()).expect("cd size fits u32");
    let count = u16::try_from(entries.len()).expect("entry count fits u16");
    out.extend_from_slice(&central);

    // End of central directory record
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

struct MockServerGuard {
    addr: SocketAddr,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockServerGuard {
    fn join(mut self) {
        self.stop_inner();
    }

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

/// Spawns a single-purpose loopback HTTP/1.1 mock server serving up to `max_requests` requests via
/// `handler(method, path) -> (status_code, content_type, body_bytes)`, shutting down cleanly on
/// `GET /__shutdown` (automatically sent when [`MockServerGuard`] drops or `.join()` is called).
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
            let req_str = String::from_utf8_lossy(&req_buf[..total]);
            let first_line = req_str.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");
            if path == "/__shutdown" {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                break;
            }
            let (status, ct, body) = handler(method, path);
            let reason = match status {
                200 => "OK",
                404 => "Not Found",
                503 => "Service Unavailable",
                _ => "Error",
            };
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

#[cfg(unix)]
fn write_executable_script(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, content).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

#[test]
fn dev_audit_mock_registries_collects_metadata_startup_activation_and_registry_preference() {
    let tmp = TempDir::new().expect("temp dir");
    let ext_list = tmp.path().join("exts.txt");
    fs::write(&ext_list, "rust-lang.rust-analyzer\nexample.startup-ext\n").expect("write exts");

    // Seed local extension manifest with eager `*` activation event.
    let ext_dir = tmp.path().join("local-exts");
    let startup_dir = ext_dir.join("example.startup-ext-1.0.0");
    fs::create_dir_all(&startup_dir).expect("mkdir startup ext");
    fs::write(
        startup_dir.join("package.json"),
        r#"{"publisher":"example","name":"startup-ext","version":"1.0.0","license":"Apache-2.0","activationEvents":["*"]}"#,
    )
    .expect("write startup pkg");

    let mp_body = serde_json::to_vec(&json!({
        "results": [{
            "extensions": [
                {
                    "publisher": {
                        "publisherName": "rust-lang",
                        "displayName": "rust-lang",
                        "isDomainVerified": true
                    },
                    "extensionName": "rust-analyzer",
                    "lastUpdated": "2026-12-01T00:00:00Z",
                    "statistics": [
                        { "statisticName": "install", "value": 5000000.0 }
                    ],
                    "versions": [{
                        "version": "0.4.3134",
                        "lastUpdated": "2026-12-01T00:00:00Z",
                        "properties": [
                            { "key": "Microsoft.VisualStudio.Services.Links.License", "value": "https://example.org/mit" }
                        ],
                        "files": []
                    }]
                },
                {
                    "publisher": {
                        "publisherName": "example",
                        "isDomainVerified": false
                    },
                    "extensionName": "startup-ext",
                    "lastUpdated": "2026-11-15T00:00:00Z",
                    "statistics": [
                        { "statisticName": "install", "value": 42 }
                    ],
                    "versions": [{
                        "version": "1.0.0",
                        "lastUpdated": "2026-11-15T00:00:00Z",
                        "properties": [],
                        "files": []
                    }]
                }
            ]
        }]
    }))
    .expect("serialize mp");

    let (mp_base, mp_handle) = spawn_mock_http_server(1, move |_method, _path| {
        (200, "application/json", mp_body.clone())
    });

    let (ovsx_base, ovsx_handle) = spawn_mock_http_server(2, |_method, path| {
        if path.ends_with("/rust-lang/rust-analyzer") {
            let body = serde_json::to_vec(&json!({
                "namespace": "rust-lang",
                "name": "rust-analyzer",
                "version": "0.4.3134",
                "timestamp": "2026-12-01T00:00:00Z",
                "license": "MIT",
                "downloadCount": 250000,
                "verified": false,
                "namespaceAccess": "public"
            }))
            .expect("serialize ovsx");
            (200, "application/json", body)
        } else {
            (
                404,
                "application/json",
                b"{\"error\":\"not found\"}".to_vec(),
            )
        }
    });

    let out_file = tmp.path().join("audit-out.json");
    let output = Command::new(vsp_bin())
        .args([
            "--catalog",
            ".",
            "dev",
            "audit",
            "--extensions-file",
            ext_list.to_str().expect("utf8"),
            "--marketplace-url",
            &format!("{mp_base}/extensionquery"),
            "--openvsx-url",
            &ovsx_base,
            "--extensions-dir",
            ext_dir.to_str().expect("utf8"),
            "--out",
            out_file.to_str().expect("utf8"),
            "--json",
        ])
        .current_dir(repo_root())
        .env("VSP_VSCE_SIGN_BIN", "none")
        .output()
        .expect("run vsp dev audit");

    mp_handle.join();
    ovsx_handle.join();

    assert!(
        output.status.success(),
        "expected exit 0, got {:?}, stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let written_bytes = fs::read(&out_file).expect("read --out file");
    assert_eq!(written_bytes, output.stdout, "--out matches stdout exactly");

    let parsed: Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    let obj = parsed.as_object().expect("JSON object");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "auditedAt",
            "catalogExtensionCount",
            "incompleteObservation",
            "marketplaceReachable",
            "openVsxReachable",
            "records",
            "signatureVerifierAvailable",
            "signatureVerifierPath",
            "startupActivationExtensions",
            "unvettedExtensions",
            "warnings",
        ]
    );
    assert_eq!(obj["incompleteObservation"], false);
    assert_eq!(obj["marketplaceReachable"], true);
    assert_eq!(obj["openVsxReachable"], true);
    assert_eq!(obj["signatureVerifierAvailable"], false);
    assert_eq!(
        obj["startupActivationExtensions"],
        json!(["example.startup-ext"])
    );

    let records = obj["records"].as_array().expect("records array");
    assert_eq!(records.len(), 2);
    let ra = records
        .iter()
        .find(|r| r["id"] == "rust-lang.rust-analyzer")
        .expect("rust-analyzer record");
    assert_eq!(ra["installCount"], 5_000_000);
    assert_eq!(ra["marketplaceAvailable"], true);
    assert_eq!(ra["marketplaceVerifiedPublisher"], true);
    assert_eq!(ra["openVsxAvailable"], true);
    assert_eq!(ra["openVsxNamespaceVerified"], false);
    assert_eq!(ra["preferredRegistry"], "marketplace");
    assert_eq!(ra["license"], "MIT");

    let startup = records
        .iter()
        .find(|r| r["id"] == "example.startup-ext")
        .expect("startup-ext record");
    assert_eq!(startup["startupActivation"], true);
    assert_eq!(startup["license"], "Apache-2.0");
    assert_eq!(startup["openVsxAvailable"], false);
    assert_eq!(startup["preferredRegistry"], "marketplace");

    // Verify Draft 2020-12 JSON Schema generation for all T2.3 DTOs.
    for schema in [
        serde_json::to_value(schemars::schema_for!(DevAuditReportDto)).expect("audit dto"),
        serde_json::to_value(schemars::schema_for!(ExtensionAuditRecordDto)).expect("rec dto"),
        serde_json::to_value(schemars::schema_for!(ManifestFacts)).expect("facts"),
        serde_json::to_value(schemars::schema_for!(ManifestDiff)).expect("diff"),
        serde_json::to_value(schemars::schema_for!(SignatureVerificationReport)).expect("sig"),
        serde_json::to_value(schemars::schema_for!(AutoUpdateDelayAssessment)).expect("delay"),
        serde_json::to_value(schemars::schema_for!(ExemptPublisherDrift)).expect("drift"),
        serde_json::to_value(schemars::schema_for!(RegistryPreferenceDecision)).expect("reg"),
        serde_json::to_value(schemars::schema_for!(BuiltinSupersession)).expect("builtin"),
        serde_json::to_value(schemars::schema_for!(ExtensionVettingRecord)).expect("vetting"),
    ] {
        assert_eq!(
            schema.get("$schema").and_then(Value::as_str),
            Some("https://json-schema.org/draft/2020-12/schema")
        );
    }

    // Symlink `--out` fails closed with exit 5 (SafetyRefusal).
    #[cfg(unix)]
    {
        let target = tmp.path().join("target.json");
        let link = tmp.path().join("link.json");
        fs::write(&target, "{}").expect("write target");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");
        let sym_out = Command::new(vsp_bin())
            .args([
                "--catalog",
                ".",
                "dev",
                "audit",
                "--offline",
                "--out",
                link.to_str().expect("utf8"),
            ])
            .current_dir(repo_root())
            .output()
            .expect("run dev audit with symlink out");
        assert_eq!(sym_out.status.code(), Some(5));
    }
}

#[test]
fn dev_audit_offline_and_registry_outage_exit_7_with_unobserved_fields() {
    let tmp = TempDir::new().expect("temp dir");
    let ext_list = tmp.path().join("one.txt");
    fs::write(&ext_list, "rust-lang.rust-analyzer\n").expect("write one");

    // 1. Explicit `--offline` -> exit 7 with every registry field null (unobserved).
    let offline_out = Command::new(vsp_bin())
        .args([
            "--catalog",
            ".",
            "dev",
            "audit",
            "--offline",
            "--extensions-file",
            ext_list.to_str().expect("utf8"),
            "--json",
        ])
        .current_dir(repo_root())
        .output()
        .expect("run dev audit --offline");
    assert_eq!(
        offline_out.status.code(),
        Some(7),
        "offline audit must exit 7"
    );
    let off_json: Value = serde_json::from_slice(&offline_out.stdout).expect("valid JSON");
    assert_eq!(off_json["incompleteObservation"], true);
    assert_eq!(off_json["marketplaceReachable"], false);
    assert_eq!(off_json["openVsxReachable"], false);
    let rec = &off_json["records"][0];
    assert!(rec["installCount"].is_null());
    assert!(rec["lastReleaseDate"].is_null());
    assert!(rec["marketplaceAvailable"].is_null());
    assert!(rec["openVsxAvailable"].is_null());
    assert!(rec["verifiedPublisher"].is_null());

    // 2. Partial outage (Marketplace HTTP 200, Open VSX HTTP 503) -> exit 7, Marketplace
    //    observed while Open VSX marked unobserved.
    let mp_body = serde_json::to_vec(&json!({
        "results": [{
            "extensions": [{
                "publisher": { "publisherName": "rust-lang", "isDomainVerified": true },
                "extensionName": "rust-analyzer",
                "statistics": [{ "statisticName": "install", "value": 999 }],
                "versions": [{ "version": "0.4.3134", "lastUpdated": "2026-12-01T00:00:00Z", "properties": [], "files": [] }]
            }]
        }]
    }))
    .expect("mp json");
    let (mp_base, mp_handle) =
        spawn_mock_http_server(1, move |_, _| (200, "application/json", mp_body.clone()));
    let (ovsx_base, ovsx_handle) = spawn_mock_http_server(1, |_, _| {
        (503, "text/plain", b"service unavailable".to_vec())
    });

    let partial_out = Command::new(vsp_bin())
        .args([
            "--catalog",
            ".",
            "dev",
            "audit",
            "--extensions-file",
            ext_list.to_str().expect("utf8"),
            "--marketplace-url",
            &format!("{mp_base}/extensionquery"),
            "--openvsx-url",
            &ovsx_base,
            "--json",
        ])
        .current_dir(repo_root())
        .output()
        .expect("run dev audit partial outage");

    mp_handle.join();
    ovsx_handle.join();

    assert_eq!(
        partial_out.status.code(),
        Some(7),
        "Open VSX 503 outage must exit 7"
    );
    let p_json: Value = serde_json::from_slice(&partial_out.stdout).expect("valid JSON");
    assert_eq!(p_json["incompleteObservation"], true);
    assert_eq!(p_json["marketplaceReachable"], true);
    assert_eq!(p_json["openVsxReachable"], false);
    assert_eq!(p_json["records"][0]["installCount"], 999);
    assert!(p_json["records"][0]["openVsxAvailable"].is_null());
}

#[test]
fn vsix_manifest_admission_diff_refusal_acceptance_and_bounded_zip_safety() {
    let tmp = TempDir::new().expect("temp dir");
    let v1_bytes = build_store_zip(&[(
        "extension/package.json",
        br#"{"publisher":"acme","name":"tool","version":"1.0.0","main":"./dist/index.js","activationEvents":["onLanguage:rust"]}"#,
    )]);
    let v2_bytes = build_store_zip(&[
        (
            "extension/package.json",
            br#"{"publisher":"acme","name":"tool","version":"2.0.0","main":"./dist/v2.js","activationEvents":["*"],"extensionDependencies":["sneaky.dep"],"extensionPack":["extra.pack"]}"#,
        ),
        ("extension/bin/helper.node", b"fake-binary"),
    ]);

    let v1_path = tmp.path().join("acme.tool-1.0.0.vsix");
    let v2_path = tmp.path().join("acme.tool-2.0.0.vsix");
    fs::write(&v1_path, &v1_bytes).expect("write v1");
    fs::write(&v2_path, &v2_bytes).expect("write v2");

    let f1 = extract_vsix_manifest_facts(&v1_path).expect("extract v1 facts");
    let f2 = extract_vsix_manifest_facts(&v2_path).expect("extract v2 facts");
    assert!(!f1.has_startup_activation());
    assert!(f2.has_startup_activation());
    assert_eq!(f2.extension_dependencies, vec!["sneaky.dep"]);
    assert_eq!(f2.extension_pack, vec!["extra.pack"]);
    assert_eq!(f2.native_binaries, vec!["extension/bin/helper.node"]);

    // Unchanged manifest passes without acceptance flag.
    let same_diff = compare_manifest_facts(&f1, &f1);
    assert!(same_diff.is_empty());
    assert!(!enforce_manifest_admission("acme.tool", &same_diff, false).expect("unchanged ok"));

    // Added dependency & pack member refused with exit 5 unless explicitly accepted.
    let diff = compare_manifest_facts(&f1, &f2);
    assert!(diff.has_unaccepted_additions());
    assert!(diff.main_changed);
    let err = enforce_manifest_admission("acme.tool", &diff, false)
        .expect_err("unaccepted dependency/pack addition must fail closed");
    assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
    assert!(err.to_string().contains("sneaky.dep"));
    assert!(err.to_string().contains("extra.pack"));
    assert!(err.to_string().contains("--accept-manifest-changes"));

    // Explicit acceptance succeeds and reports accepted = true.
    assert!(enforce_manifest_admission("acme.tool", &diff, true).expect("accepted ok"));

    // Bounded extraction guards reject traversal, absolute paths, entry flood, and oversize manifest.
    let trav_err =
        extract_vsix_manifest_facts_from_bytes(b"{}", &["extension/../../evil.so".to_string()])
            .expect_err("traversal must fail closed");
    assert_eq!(trav_err.exit_code(), ExitCode::SafetyRefusal);

    let abs_err = extract_vsix_manifest_facts_from_bytes(b"{}", &["/etc/passwd".to_string()])
        .expect_err("absolute path must fail closed");
    assert_eq!(abs_err.exit_code(), ExitCode::SafetyRefusal);

    let many: Vec<String> = (0..=MAX_VSIX_ZIP_ENTRIES)
        .map(|i| format!("extension/f{i}.txt"))
        .collect();
    let flood_err = extract_vsix_manifest_facts_from_bytes(b"{}", &many)
        .expect_err("entry flood must fail closed");
    assert_eq!(flood_err.exit_code(), ExitCode::SafetyRefusal);

    let huge = vec![b' '; (MAX_VSIX_MANIFEST_BYTES as usize) + 1];
    let size_err = extract_vsix_manifest_facts_from_bytes(&huge, &[])
        .expect_err("oversize manifest must fail closed");
    assert_eq!(size_err.exit_code(), ExitCode::SafetyRefusal);

    // Regression (#161 fix 1): on-disk VSIX with traversal entry and NO extension/package.json
    // must fail closed with SafetyRefusal (exit 5) BEFORE attempting `unzip -p`.
    let trav_zip = build_store_zip(&[("../evil.so", b"bad-payload")]);
    let trav_path = tmp.path().join("malicious-traversal.vsix");
    fs::write(&trav_path, &trav_zip).expect("write traversal vsix");
    let disk_trav_err = extract_vsix_manifest_facts(&trav_path)
        .expect_err("on-disk traversal archive without package.json must fail closed with exit 5");
    assert_eq!(disk_trav_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(
        disk_trav_err.to_string().contains("traversal"),
        "expected traversal safety refusal: {disk_trav_err}"
    );
}

#[test]
fn dev_pins_refresh_enforces_manifest_admission_and_bad_signature_exit_5() {
    let tmp = TempDir::new().expect("temp dir");
    let cache_dir = tmp.path().join("vsix-cache");
    fs::create_dir_all(&cache_dir).expect("mkdir cache");

    // Minimal v2.2 catalog with 1 Tier 1 universal extension.
    fs::create_dir_all(tmp.path().join("catalog")).expect("mkdir catalog");
    fs::create_dir_all(tmp.path().join("packs")).expect("mkdir packs");
    fs::write(
        tmp.path().join("catalog/extensions.jsonc"),
        r#"{
  "version": 2,
  "defaults": { "capabilities": ["core"], "ux": "crisp" },
  "groupOrder": ["General"],
  "blockedPublishers": [],
  "extensions": {
    "acme.tool": { "publisher": "acme", "group": "General", "status": "active", "universal": true }
  }
}"#,
    )
    .expect("write extensions");
    fs::copy(
        repo_root().join("catalog/policy.jsonc"),
        tmp.path().join("catalog/policy.jsonc"),
    )
    .expect("copy policy");
    fs::write(
        tmp.path().join("packs/core.jsonc"),
        r#"{ "version": 2, "id": "core", "kind": "capability", "description": "Core", "extensions": { "profile": ["acme.tool"] } }"#,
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

    let v1_vsix = build_store_zip(&[(
        "extension/package.json",
        br#"{"publisher":"acme","name":"tool","version":"1.0.0"}"#,
    )]);
    let v1_sha = sha256_hex(&v1_vsix);
    fs::write(cache_dir.join(format!("acme.tool-{v1_sha}.vsix")), &v1_vsix).expect("seed v1 cache");

    let v2_vsix = build_store_zip(&[(
        "extension/package.json",
        br#"{"publisher":"acme","name":"tool","version":"2.0.0","extensionDependencies":["sneaky.dep"]}"#,
    )]);
    let v2_sha = sha256_hex(&v2_vsix);

    let lock_path = tmp.path().join("vsp.lock.json");
    let initial_lock = format!(
        r#"{{
  "extensions": {{
    "acme.tool": {{
      "sha256": "{v1_sha}",
      "status": "verified",
      "targets": {{
        "universal": {{
          "sha256": "{v1_sha}",
          "vsixUrl": "https://acme.gallerycdn.vsassets.io/extensions/acme/tool/1.0.0/1/Microsoft.VisualStudio.Services.VSIXPackage"
        }}
      }},
      "tier": 1,
      "universal": true,
      "verifiedAt": "2026-12-01T00:00:00Z",
      "version": "1.0.0",
      "vsixUrl": "https://acme.gallerycdn.vsassets.io/extensions/acme/tool/1.0.0/1/Microsoft.VisualStudio.Services.VSIXPackage"
    }}
  }},
  "pinRequired": true,
  "platforms": ["darwin-arm64"],
  "version": 2
}}
"#
    );
    fs::write(&lock_path, &initial_lock).expect("write initial lock");

    let v2_arc = Arc::new(v2_vsix);
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_for_handler = Arc::clone(&base_holder);
    let v2_for_handler = Arc::clone(&v2_arc);

    // Server serves 5 scenarios:
    // 1. manifest refusal (query + vsix = 2 reqs)
    // 2. manifest accepted (query + vsix = 2 reqs)
    // 3. bad signature refusal (query + vsix + sigzip = 3 reqs)
    // 4. stale `.sigzip.tmp` leftover does not block unique-staging verified refresh (query + vsix + sigzip = 3 reqs)
    // 5. unsafe off-host URL refusal (query = 1 req, no allow_test_pin_urls)
    let (base_url, handle) = spawn_mock_http_server(11, move |_method, path| {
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
        } else if path == "/extensionquery-unsafe" {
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
                                { "assetType": "Microsoft.VisualStudio.Services.VSIXPackage", "source": "https://evil.example.invalid/v2.vsix" }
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
            (
                200,
                "application/octet-stream",
                b"fake-sigzip-bytes".to_vec(),
            )
        } else {
            (404, "text/plain", b"not found".to_vec())
        }
    });
    *base_holder.lock().expect("set base") = base_url.clone();

    // 1. Without `--accept-manifest-changes` -> exit 5, names `sneaky.dep`, lockfile untouched!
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
        .env("VSCODE_VSIX_CACHE_DIR", &cache_dir)
        .env("VSP_VSCE_SIGN_BIN", "none")
        .output()
        .expect("run pins --refresh without accept");
    assert_eq!(
        refused.status.code(),
        Some(5),
        "unaccepted manifest dependency must refuse with exit 5; stderr={}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("sneaky.dep"));
    assert_eq!(
        fs::read_to_string(&lock_path).expect("read lock"),
        initial_lock,
        "refused pin bump must leave vsp.lock.json unchanged"
    );

    // 2. With `--accept-manifest-changes` -> exit 0 and updates lockfile to v2!
    let accepted = Command::new(vsp_bin())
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
        .env("VSCODE_VSIX_CACHE_DIR", &cache_dir)
        .env("VSP_VSCE_SIGN_BIN", "none")
        .output()
        .expect("run pins --refresh --accept-manifest-changes");
    assert!(
        accepted.status.success(),
        "accepted pin refresh failed: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    let updated_lock = fs::read_to_string(&lock_path).expect("read updated lock");
    assert!(
        updated_lock.contains(&v2_sha),
        "lockfile updated to v2 sha256"
    );

    // 3. Bad signature via stub `vsce-sign` returning 35 (`EntryIsTampered`) -> exit 5!
    #[cfg(unix)]
    {
        fs::write(&lock_path, &initial_lock).expect("restore initial lock");
        let bad_sign = tmp.path().join("fake-vsce-sign");
        write_executable_script(&bad_sign, "#!/bin/sh\necho 'entry tampered' >&2\nexit 35\n");
        let sig_fail = Command::new(vsp_bin())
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
            .env("VSCODE_VSIX_CACHE_DIR", &cache_dir)
            .env("VSP_VSCE_SIGN_BIN", &bad_sign)
            .output()
            .expect("run pins --refresh with failing vsce-sign");
        assert_eq!(
            sig_fail.status.code(),
            Some(5),
            "bad VSIX signature must refuse with exit 5; stderr={}",
            String::from_utf8_lossy(&sig_fail.stderr)
        );
        assert!(String::from_utf8_lossy(&sig_fail.stderr).contains("EntryIsTampered"));
        assert_eq!(
            fs::read_to_string(&lock_path).expect("lock unchanged"),
            initial_lock
        );

        // 4. Regression (#161 fix 3): pre-existing leftover `.sigzip.tmp` does not cause EEXIST
        //    because signature downloads use a unique PID+counter staging filename.
        let leftover_sig = cache_dir.join(format!("acme.tool-{v2_sha}.sigzip.tmp"));
        fs::write(&leftover_sig, b"stale-partial-sigzip").expect("seed leftover sigzip.tmp");
        let ok_sign = tmp.path().join("ok-vsce-sign");
        write_executable_script(&ok_sign, "#!/bin/sh\nexit 0\n");
        let sig_ok = Command::new(vsp_bin())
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
            .env("VSCODE_VSIX_CACHE_DIR", &cache_dir)
            .env("VSP_VSCE_SIGN_BIN", &ok_sign)
            .output()
            .expect("run pins --refresh with valid vsce-sign and stale sigzip.tmp");
        assert!(
            sig_ok.status.success(),
            "refresh with unique sigzip staging must succeed despite stale .sigzip.tmp; stderr={}",
            String::from_utf8_lossy(&sig_ok.stderr)
        );
        // Unique staging file must have been cleaned up (only our manually seeded stale file remains).
        let remaining_sigzips: Vec<String> = fs::read_dir(&cache_dir)
            .expect("ls cache")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".sigzip.tmp"))
            .collect();
        assert_eq!(
            remaining_sigzips,
            vec![format!("acme.tool-{v2_sha}.sigzip.tmp")],
            "unique PID+counter sigzip staging file must be cleaned up"
        );
    }

    // 5. Unsafe off-host VSIX URL -> exit 5 (SafetyRefusal)!
    let unsafe_out = Command::new(vsp_bin())
        .args([
            "--catalog",
            tmp.path().to_str().expect("utf8"),
            "dev",
            "pins",
            "--refresh",
        ])
        .env(
            "VSP_MARKETPLACE_API_URL",
            format!("{base_url}/extensionquery-unsafe"),
        )
        .env("VSCODE_VSIX_CACHE_DIR", &cache_dir)
        .env("VSP_VSCE_SIGN_BIN", "none")
        .output()
        .expect("run pins --refresh with unsafe off-host URL");
    assert_eq!(
        unsafe_out.status.code(),
        Some(5),
        "off-host VSIX URL must refuse with exit 5; stderr={}",
        String::from_utf8_lossy(&unsafe_out.stderr)
    );

    handle.join();
}

#[test]
fn vsix_signature_verification_distinguishes_verified_failed_and_unverified() {
    let tmp = TempDir::new().expect("temp dir");
    let vsix = tmp.path().join("pkg.vsix");
    let sig = tmp.path().join("pkg.sigzip");
    fs::write(&vsix, b"zip").expect("write vsix");
    fs::write(&sig, b"sig").expect("write sig");

    // 1. Missing signature archive -> Unverified disclosure (not error).
    let no_sig = verify_vsix_signature("acme.tool", &vsix, None, Some(Path::new("/usr/bin/true")))
        .expect("missing signature is unverified");
    assert_eq!(no_sig.status, SignatureStatus::Unverified);
    assert!(no_sig.detail.contains("signature-unverified"));

    // 2. Missing verifier binary -> Unverified disclosure (not error).
    let no_bin =
        verify_vsix_signature("acme.tool", &vsix, Some(&sig), None).expect("missing verifier ok");
    assert_eq!(no_bin.status, SignatureStatus::Unverified);
    assert!(no_bin.detail.contains("no vsce-sign verifier"));

    // 3. Probe override honors missing path as None.
    assert!(
        probe_vsix_signature_verifier(Some(&tmp.path().join("nonexistent-vsce-sign"))).is_none()
    );

    #[cfg(unix)]
    {
        let ok_bin = tmp.path().join("ok-vsce-sign");
        write_executable_script(&ok_bin, "#!/bin/sh\nexit 0\n");
        let verified = verify_vsix_signature("acme.tool", &vsix, Some(&sig), Some(&ok_bin))
            .expect("exit 0 verifies");
        assert_eq!(verified.status, SignatureStatus::Verified);
        assert_eq!(verified.return_code, Some(0));
        assert_eq!(verified.return_code_name.as_deref(), Some("Success"));

        let revoked_bin = tmp.path().join("revoked-vsce-sign");
        write_executable_script(&revoked_bin, "#!/bin/sh\nexit 37\n");
        let err = verify_vsix_signature("acme.tool", &vsix, Some(&sig), Some(&revoked_bin))
            .expect_err("exit 37 must fail closed");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
        assert!(err.to_string().contains("37"));
        assert!(err.to_string().contains("CertificateRevoked"));
    }
}

#[test]
fn extensions_allowed_dist_is_byte_identical_and_keeps_golden_bundles_untouched() {
    let empty_cwd = TempDir::new().expect("empty cwd");
    let dist_a = TempDir::new().expect("dist a");
    let dist_b = TempDir::new().expect("dist b");

    for dist_dir in [dist_a.path(), dist_b.path()] {
        let out = Command::new(vsp_bin())
            .args(["dev", "dist", "--out", dist_dir.to_str().expect("utf8")])
            .current_dir(empty_cwd.path())
            .output()
            .expect("run vsp dev dist from empty cwd");
        assert!(
            out.status.success(),
            "vsp dev dist failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let bytes_a =
        fs::read(dist_a.path().join(EXTENSIONS_ALLOWED_FILENAME)).expect("read dist_a allowed");
    let bytes_b =
        fs::read(dist_b.path().join(EXTENSIONS_ALLOWED_FILENAME)).expect("read dist_b allowed");
    assert_eq!(
        bytes_a, bytes_b,
        "two empty-cwd vsp dev dist runs must emit byte-identical extensions-allowed.json"
    );

    let parsed: Value = serde_json::from_slice(&bytes_a).expect("valid extensions-allowed.json");
    let allowed = parsed["extensions.allowed"]
        .as_object()
        .expect("extensions.allowed object");
    assert_eq!(allowed.get("*"), Some(&json!(false)));
    assert_eq!(allowed.get("github"), Some(&json!(true)));
    assert_eq!(allowed.get("ms-python"), Some(&json!(true)));
    assert_eq!(allowed.get("ms-vscode"), Some(&json!(true)));
    assert_eq!(allowed.get("jscearcy"), Some(&json!(false)));
    assert_eq!(
        allowed.get("rust-lang.rust-analyzer"),
        Some(&json!(["0.4.3134"]))
    );
    assert_eq!(
        allowed.get("anthropic.claude-code"),
        Some(&json!(["2.1.332"]))
    );

    // SHA256SUMS covers strictly the 37 `.code-profile` bundles (separate from extensions-allowed.json).
    let sums_a = fs::read_to_string(dist_a.path().join("SHA256SUMS")).expect("read SHA256SUMS");
    let sums_b = fs::read_to_string(dist_b.path().join("SHA256SUMS")).expect("read SHA256SUMS");
    assert_eq!(sums_a, sums_b);
    assert_eq!(sums_a.lines().count(), 37);
    assert!(!sums_a.contains(EXTENSIONS_ALLOWED_FILENAME));

    // Verify `extensions.allowed` is NEVER emitted into any compiled profile or workspace settings.
    let catalog = load_embedded().expect("embedded catalog");
    assert_eq!(
        compile_extensions_allowed_fragment(&catalog),
        parsed,
        "library API matches CLI emitted fragment"
    );
    for profile in catalog.profiles.keys() {
        let bundle = compile_code_profile_bundle(&catalog, profile).expect("compile bundle");
        assert!(
            !bundle.settings.contains_key("extensions.allowed"),
            "profile '{profile}' must never write extensions.allowed into user settings"
        );
    }
}

#[test]
fn version_scoped_compromise_advisory_and_builtin_supersession() {
    let base_rec = ExtensionRecord {
        publisher: "acme".to_string(),
        group: "General".to_string(),
        status: ExtensionStatus::Active,
        universal: true,
        replaced_by: None,
        pack_members: Vec::new(),
        theme_labels: Vec::new(),
        notes: None,
        compromised_versions: vec!["1.2.3".to_string()],
        advisory: Some("https://github.com/advisories/GHSA-1111-2222-3333".to_string()),
        impersonates: None,
        superseded_by_builtin: None,
        vetting: None,
    };
    assert!(base_rec.has_valid_compromise_advisory());
    assert!(base_rec.requires_step0_removal(Some("1.2.3")));
    assert!(!base_rec.requires_step0_removal(Some("1.2.4")));
    assert!(!base_rec.requires_step0_removal(None));

    // Missing advisory fails advisory validation invariant.
    let missing_adv = ExtensionRecord {
        advisory: None,
        ..base_rec.clone()
    };
    assert!(!missing_adv.has_valid_compromise_advisory());

    // Outright compromise removes any version.
    let outright = ExtensionRecord {
        status: ExtensionStatus::Compromised,
        compromised_versions: Vec::new(),
        ..base_rec.clone()
    };
    assert!(outright.requires_step0_removal(Some("9.9.9")));
    assert!(outright.requires_step0_removal(None));

    // Built-in supersession + version-scoped compromise verified end-to-end via `vsp diff`.
    #[cfg(unix)]
    {
        let tmp = TempDir::new().expect("temp catalog");
        fs::create_dir_all(tmp.path().join("catalog")).expect("mkdir catalog");
        fs::create_dir_all(tmp.path().join("packs")).expect("mkdir packs");
        fs::write(
            tmp.path().join("catalog/extensions.jsonc"),
            r#"{
  "version": 2,
  "defaults": { "capabilities": ["core"], "ux": "crisp" },
  "groupOrder": ["General"],
  "blockedPublishers": [],
  "extensions": {
    "acme.versioned": {
      "publisher": "acme",
      "group": "General",
      "status": "active",
      "universal": true,
      "compromisedVersions": ["1.2.3"],
      "advisory": "https://github.com/advisories/GHSA-1111-2222-3333"
    },
    "acme.pdf-viewer": {
      "publisher": "acme",
      "group": "General",
      "status": "superseded",
      "universal": true,
      "supersededByBuiltin": {
        "feature": "VS Code built-in PDF preview",
        "sinceVersion": "1.150.0"
      }
    },
    "acme.retired-pdf": {
      "publisher": "acme",
      "group": "General",
      "status": "retired",
      "universal": true,
      "supersededByBuiltin": {
        "feature": "VS Code built-in PDF preview",
        "sinceVersion": "1.150.0"
      }
    }
  }
}"#,
        )
        .expect("write extensions");
        fs::copy(
            repo_root().join("catalog/policy.jsonc"),
            tmp.path().join("catalog/policy.jsonc"),
        )
        .expect("copy policy");
        fs::write(
            tmp.path().join("packs/core.jsonc"),
            r#"{ "version": 2, "id": "core", "kind": "capability", "description": "Core" }"#,
        )
        .expect("write core");
        fs::write(
            tmp.path().join("packs/crisp.jsonc"),
            r#"{ "version": 2, "id": "crisp", "kind": "ux", "description": "Crisp" }"#,
        )
        .expect("write crisp");
        fs::write(
            tmp.path().join("presets.jsonc"),
            r#"{ "version": 2, "presets": { "general": { "packs": ["core", "crisp"] } }, "legacyAliases": {} }"#,
        )
        .expect("write presets");
        fs::write(
            tmp.path().join("vsp.lock.json"),
            r#"{
  "version": 2,
  "pinRequired": false,
  "platforms": ["darwin-arm64"],
  "extensions": {
    "acme.versioned": { "tier": 3 }
  }
}"#,
        )
        .expect("write lock");

        let fake_data = TempDir::new().expect("fake data dir");
        fs::create_dir_all(fake_data.path().join("User/globalStorage")).expect("mkdir storage");
        fs::write(
            fake_data.path().join("User/globalStorage/storage.json"),
            r#"{"userDataProfiles":[{"name":"general","location":"loc-general"}]}"#,
        )
        .expect("write storage.json");
        fs::create_dir_all(fake_data.path().join("User/profiles/loc-general"))
            .expect("mkdir profile dir");

        let fake_bin = TempDir::new().expect("fake bin");
        let path_env = format!(
            "{}:{}",
            fake_bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );

        // 1. Profile with compromised release 1.2.3 + built-in superseded PDF viewers (both
        //    `superseded` and `retired` statuses): `vsp diff` plans uninstall AND `vsp sync`
        //    (without `--prune`) executes both removals (regression for #161 fix 2).
        let code_log = tmp.path().join("code-invocations.log");
        write_executable_script(
            &fake_bin.path().join("code"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"--list-extensions\" ]; then\n    printf 'acme.versioned@1.2.3\\nacme.pdf-viewer@0.5.0\\nacme.retired-pdf@0.4.0\\n'\n    exit 0\n  fi\ndone\nexit 0\n",
                code_log.display()
            ),
        );
        let diff_bad = Command::new(vsp_bin())
            .args([
                "--catalog",
                tmp.path().to_str().expect("utf8"),
                "diff",
                "--profile",
                "general",
                "--preset",
                "general",
                "--vscode-data-dir",
                fake_data.path().to_str().expect("utf8"),
                "--json",
            ])
            .env("PATH", &path_env)
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run diff with compromised version");
        assert!(
            diff_bad.status.success(),
            "diff failed: {}",
            String::from_utf8_lossy(&diff_bad.stderr)
        );
        let plan_bad: Value = serde_json::from_slice(&diff_bad.stdout).expect("plan json");
        let ext_changes_bad = plan_bad["extension_changes"]
            .as_array()
            .expect("extension_changes");
        assert!(
            ext_changes_bad
                .iter()
                .any(|c| c["id"] == "acme.versioned" && c["action"] == "uninstall_compromised"),
            "compromised version 1.2.3 must schedule uninstall-compromised: {ext_changes_bad:?}"
        );
        assert!(
            ext_changes_bad
                .iter()
                .any(|c| c["id"] == "acme.pdf-viewer" && c["action"] == "uninstall"),
            "built-in superseded extension must schedule uninstall: {ext_changes_bad:?}"
        );
        assert!(
            ext_changes_bad
                .iter()
                .any(|c| c["id"] == "acme.retired-pdf" && c["action"] == "uninstall"),
            "retired built-in superseded extension must schedule uninstall: {ext_changes_bad:?}"
        );

        let state_home = tmp.path().join("xdg-state");
        let sync_bad = Command::new(vsp_bin())
            .args([
                "--catalog",
                tmp.path().to_str().expect("utf8"),
                "sync",
                "--profile",
                "general",
                "--preset",
                "general",
                "--vscode-data-dir",
                fake_data.path().to_str().expect("utf8"),
                "--json",
            ])
            .env("PATH", &path_env)
            .env("XDG_STATE_HOME", &state_home)
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run sync without --prune");
        assert!(
            sync_bad.status.success(),
            "sync failed: {}",
            String::from_utf8_lossy(&sync_bad.stderr)
        );
        let log_contents = fs::read_to_string(&code_log).expect("read code log");
        assert!(
            log_contents.contains("--uninstall-extension acme.versioned"),
            "sync Step 0 must uninstall compromised version 1.2.3: {log_contents}"
        );
        assert!(
            log_contents.contains("--uninstall-extension acme.retired-pdf"),
            "sync without --prune must align with diff and uninstall retired superseded-by-builtin: {log_contents}"
        );

        // 2. Profile with clean release 1.2.4: acme.versioned stays installed with no finding!
        write_executable_script(
            &fake_bin.path().join("code"),
            "#!/bin/sh\nprintf 'acme.versioned@1.2.4\\n'\n",
        );
        let diff_ok = Command::new(vsp_bin())
            .args([
                "--catalog",
                tmp.path().to_str().expect("utf8"),
                "diff",
                "--profile",
                "general",
                "--preset",
                "general",
                "--vscode-data-dir",
                fake_data.path().to_str().expect("utf8"),
                "--json",
            ])
            .env("PATH", &path_env)
            .env("VSP_DISABLE_USER_CONFIG", "1")
            .output()
            .expect("run diff with clean version");
        assert!(
            diff_ok.status.success(),
            "diff ok failed: {}",
            String::from_utf8_lossy(&diff_ok.stderr)
        );
        let plan_ok: Value = serde_json::from_slice(&diff_ok.stdout).expect("plan ok json");
        let ext_changes_ok = plan_ok["extension_changes"]
            .as_array()
            .expect("extension_changes");
        assert!(
            !ext_changes_ok.iter().any(|c| c["id"] == "acme.versioned"),
            "clean version 1.2.4 must stay installed with no finding: {ext_changes_ok:?}"
        );
    }
}

#[test]
fn auto_update_delay_and_exempt_publisher_drift_checks() {
    assert_eq!(MIN_AUTO_UPDATE_DELAY_HOURS, 24);

    let low = evaluate_auto_update_delay(Some(&json!(2)));
    assert!(!low.compliant);
    assert!(low.message.contains("24"));

    let unset = evaluate_auto_update_delay(None);
    assert!(!unset.compliant);
    assert!(unset.message.contains("24"));

    let ok24 = evaluate_auto_update_delay(Some(&json!(24)));
    assert!(ok24.compliant);
    assert_eq!(ok24.observed_hours, Some(24));

    let catalog = load_embedded().expect("embedded catalog");
    let lockfile = catalog.lockfile.as_ref().expect("lockfile");
    let locked_py = lockfile
        .extensions
        .get("ms-python.python")
        .and_then(|e| e.version())
        .expect("ms-python.python locked")
        .as_str()
        .to_string();

    let drifts = find_exempt_publisher_drifts(
        &[
            InstalledExtension {
                id: "ms-python.python".to_string(),
                version: Some("2099.1.0".to_string()),
            },
            InstalledExtension {
                id: "rust-lang.rust-analyzer".to_string(),
                version: Some("9.9.9".to_string()),
            },
        ],
        lockfile,
    );
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].extension_id, "ms-python.python");
    assert_eq!(drifts[0].installed_version, "2099.1.0");
    assert_eq!(drifts[0].locked_version, locked_py);
    assert!(drifts[0].message.contains("exempt"));

    let no_drift = find_exempt_publisher_drifts(
        &[InstalledExtension {
            id: "ms-python.python".to_string(),
            version: Some(locked_py),
        }],
        lockfile,
    );
    assert!(no_drift.is_empty());
}

#[test]
fn registry_preference_prefers_marketplace_over_unverified_open_vsx() {
    // Both available, Open VSX unverified -> Marketplace ALWAYS wins.
    let unverified = select_preferred_registry(true, true, false, true);
    assert_eq!(unverified.selected, Some(RegistrySource::Marketplace));
    assert!(unverified.reason.contains("unverified"));

    // Both available, Open VSX verified, default -> Marketplace.
    let default_both = select_preferred_registry(true, true, true, false);
    assert_eq!(default_both.selected, Some(RegistrySource::Marketplace));

    // Both available, Open VSX verified, explicit Open VSX preference -> OpenVsx.
    let verified_ovsx = select_preferred_registry(true, true, true, true);
    assert_eq!(verified_ovsx.selected, Some(RegistrySource::OpenVsx));

    // Only Open VSX -> OpenVsx.
    let only_ovsx = select_preferred_registry(false, true, false, false);
    assert_eq!(only_ovsx.selected, Some(RegistrySource::OpenVsx));

    // Neither -> None.
    let neither = select_preferred_registry(false, false, false, false);
    assert_eq!(neither.selected, None);

    // Ensure `BTreeMap` import stays used for deterministic map construction check.
    let mut map: BTreeMap<&str, RegistrySource> = BTreeMap::new();
    map.insert("a", RegistrySource::Marketplace);
    assert_eq!(map["a"].as_str(), "marketplace");
}
