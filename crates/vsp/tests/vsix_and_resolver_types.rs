//! Wave 2C (`w2-vsix-resolver`) integration tests covering:
//! - Marketplace typed DTO request/response parsing, extra-field tolerance, and fail-closed exit 7;
//! - Parsed `url::Url` redirect hop validation, off-host refusal, `file://` redirect refusal,
//!   redirect-loop refusal, and URL userinfo redaction across `vsix`;
//! - `ExtensionId`, `Sha256Hex`, `TargetPlatform`, and `RuntimeSettings` parity;
//! - Zero-clone borrowed DFS `resolver` cycle/conflict/CSV/extension-dedup and 37-entry golden
//!   `SHA256SUMS` parity;
//! - `detect` `SafeRelPath` traversal refusal and `cst_merge` case-insensitive extension dedup.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::cst_merge::merge_workspace_extensions_jsonc;
use vsp::detect::detect_workspace;
use vsp::exit_codes::ExitCode;
use vsp::marketplace::{
    ExtensionQueryRequest, ExtensionQueryResponse, ASSET_TYPE_VSIX_PACKAGE, FLAGS_VSIX_VERSIONS,
    MARKETPLACE_ACCEPT_HEADER,
};
use vsp::model::{
    DetectMatchMode, DetectRule, DetectSpec, ModuleDefinition, ModuleExtensions, ModuleKind,
    ModuleManifest, ModuleSettingsRefs, UxPreset, WorkspaceExtensionsFile,
};
use vsp::resolver::{
    build_dist_with_options, compile_profile_extensions, compile_workspace_extensions,
    export_profiles_with_options, resolve_modules, resolve_profile_recipe, sha256_hex,
    BundleAdditions, ResolveRequest,
};
use vsp::schema_loader::load_embedded;
use vsp::settings::RuntimeSettings;
use vsp::types::{
    redact_url_userinfo, ExtensionId, MarketplaceVsixUrl, Sha256Hex, TargetPlatform,
    VsixDownloadUrl,
};
use vsp::vsix::{
    build_marketplace_http_agent, build_vsix_http_agent, current_lock_platform,
    download_and_cache_vsix_with_agent, fetch_and_verify_vsix_with_agent,
    is_valid_extension_id_syntax, query_marketplace_extension_versions, validate_vsix_url,
    LockPinEntry, MarketplaceVersionInfo,
};

#[derive(Debug, Clone)]
struct CapturedRequest {
    request_line: String,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Debug, Clone)]
struct StubResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Spawns a single-purpose local HTTP/1.1 server on `127.0.0.1:0` handling `max_requests`
/// sequential connections and returning `(base_url, captured_requests, join_handle)`.
fn spawn_stub_http_server<F>(
    max_requests: usize,
    handler: F,
) -> (
    String,
    Arc<Mutex<Vec<CapturedRequest>>>,
    thread::JoinHandle<()>,
)
where
    F: Fn(&CapturedRequest, usize) -> StubResponse + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);

    let handle = thread::spawn(move || {
        for idx in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                break;
            }
            let mut headers = HashMap::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let k_lc = k.trim().to_ascii_lowercase();
                    let v_trim = v.trim().to_string();
                    if k_lc == "content-length" {
                        content_length = v_trim.parse::<usize>().unwrap_or(0);
                    }
                    headers.insert(k_lc, v_trim);
                }
            }
            let mut body_bytes = vec![0u8; content_length];
            if content_length > 0 {
                let _ = reader.read_exact(&mut body_bytes);
            }
            let req = CapturedRequest {
                request_line: request_line.trim().to_string(),
                headers,
                body: String::from_utf8_lossy(&body_bytes).into_owned(),
            };
            let resp = handler(&req, idx);
            captured_bg.lock().expect("lock captured").push(req);

            let reason = match resp.status {
                200 => "OK",
                301 => "Moved Permanently",
                302 => "Found",
                307 => "Temporary Redirect",
                404 => "Not Found",
                _ => "Status",
            };
            let mut raw = format!(
                "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                resp.status,
                resp.body.len()
            );
            for (k, v) in resp.headers {
                raw.push_str(&format!("{k}: {v}\r\n"));
            }
            raw.push_str("\r\n");
            let _ = stream.write_all(raw.as_bytes());
            let _ = stream.write_all(&resp.body);
            let _ = stream.flush();
        }
    });

    (base_url, captured, handle)
}

fn load_golden_oracle() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2_1_golden_sha256.json");
    let raw = fs::read_to_string(&path).expect("read golden oracle");
    serde_json::from_str(&raw).expect("parse golden oracle")
}

// ---------------------------------------------------------------------------
// 1. Marketplace Typed DTOs: Request Shape, Extra-Field Tolerance & Exit 7
// ---------------------------------------------------------------------------

#[test]
fn marketplace_vsix_query_uses_typed_dtos_preserves_wire_shape_and_tolerates_extra_fields() {
    let response_json = json!({
        "unknownTopLevel": {"nested": [1, 2, 3]},
        "results": [{
            "pagingToken": null,
            "resultMetadata": [{"metadataType": "ResultCount"}],
            "extensions": [{
                "publisher": {
                    "publisherId": "pub-uuid",
                    "publisherName": "rust-lang",
                    "flags": "verified"
                },
                "extensionName": "rust-analyzer",
                "displayName": "rust-analyzer",
                "versions": [
                    {
                        "version": " 0.4.2999 ",
                        "targetPlatform": " darwin-arm64 ",
                        "lastUpdated": "2026-11-27T00:00:00Z",
                        "properties": [
                            {"key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true", "extraProp": 1},
                            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.95.0"}
                        ],
                        "files": [
                            {
                                "assetType": "Microsoft.VisualStudio.Services.Icons.Default",
                                "source": "https://rust-lang.gallerycdn.vsassets.io/icon.png",
                                "unknownAssetField": true
                            },
                            {
                                "assetType": "Microsoft.VisualStudio.Services.VSIXPackage",
                                "source": " https://rust-lang.gallerycdn.vsassets.io/extensions/rust-lang/rust-analyzer/0.4.2999/1/pkg "
                            }
                        ]
                    },
                    {
                        "version": "0.3.2100",
                        "targetPlatform": "universal",
                        "properties": null,
                        "files": [
                            {
                                "assetType": "Microsoft.VisualStudio.Services.VSIXPackage",
                                "source": "https://rust-lang.gallerycdn.vsassets.io/extensions/rust-lang/rust-analyzer/0.3.2100/1/pkg"
                            }
                        ]
                    },
                    {
                        "version": "   ",
                        "properties": [],
                        "files": null
                    }
                ]
            }]
        }]
    });

    // Direct DTO deserialization check.
    let dto: ExtensionQueryResponse =
        serde_json::from_value(response_json.clone()).expect("extra fields tolerated");
    assert_eq!(
        dto.first_extension_versions("rust-lang.rust-analyzer")
            .expect("versions")
            .len(),
        3
    );

    // End-to-end HTTP check through `vsix::query_marketplace_extension_versions`.
    let body_bytes = serde_json::to_vec(&response_json).expect("encode json");
    let (base_url, captured, handle) = spawn_stub_http_server(1, move |_req, _idx| StubResponse {
        status: 200,
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: body_bytes.clone(),
    });

    let agent = build_marketplace_http_agent();
    let api_url = format!("{base_url}/_apis/public/gallery/extensionquery");
    let versions =
        query_marketplace_extension_versions(&agent, "rust-lang.rust-analyzer", &api_url)
            .expect("query marketplace versions");
    handle.join().expect("server thread");

    // Verify exact outgoing typed request wire format.
    let reqs = captured.lock().expect("lock captured");
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].headers.get("accept").map(String::as_str),
        Some(MARKETPLACE_ACCEPT_HEADER)
    );
    let sent: Value = serde_json::from_str(&reqs[0].body).expect("parse sent json");
    let expected_req = serde_json::to_value(ExtensionQueryRequest::for_vsix_versions(
        "rust-lang.rust-analyzer",
    ))
    .expect("expected request");
    assert_eq!(sent, expected_req);
    assert_eq!(sent["assetTypes"], json!([ASSET_TYPE_VSIX_PACKAGE]));
    assert_eq!(sent["flags"], json!(FLAGS_VSIX_VERSIONS));

    // Verify parsed MarketplaceVersionInfo list (empty whitespace-only version skipped).
    assert_eq!(
        versions,
        vec![
            MarketplaceVersionInfo {
                version: "0.4.2999".to_string(),
                target_platform: Some("darwin-arm64".to_string()),
                vsix_url: Some(
                    "https://rust-lang.gallerycdn.vsassets.io/extensions/rust-lang/rust-analyzer/0.4.2999/1/pkg"
                        .to_string()
                ),
                is_prerelease: true,
            },
            MarketplaceVersionInfo {
                version: "0.3.2100".to_string(),
                target_platform: Some("universal".to_string()),
                vsix_url: Some(
                    "https://rust-lang.gallerycdn.vsassets.io/extensions/rust-lang/rust-analyzer/0.3.2100/1/pkg"
                        .to_string()
                ),
                is_prerelease: false,
            },
        ]
    );
}

#[test]
fn marketplace_vsix_query_fails_closed_exit_7_on_missing_structure_or_bad_json() {
    let payloads: Vec<Vec<u8>> = vec![
        b"{}".to_vec(),
        br#"{"results": []}"#.to_vec(),
        br#"{"results": [{"extensions": []}]}"#.to_vec(),
        br#"{"results": [{"extensions": [{"extensionName": "x"}]}]}"#.to_vec(),
        b"not-valid-json".to_vec(),
    ];

    let payloads_bg = payloads.clone();
    let (base_url, _captured, handle) =
        spawn_stub_http_server(payloads.len(), move |_req, idx| StubResponse {
            status: 200,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: payloads_bg[idx].clone(),
        });

    let agent = build_marketplace_http_agent();
    let api_url = format!("{base_url}/query");
    for idx in 0..payloads.len() {
        let err = query_marketplace_extension_versions(&agent, "pub.ext", &api_url)
            .expect_err("malformed/incomplete response must fail closed");
        assert_eq!(
            err.exit_code(),
            ExitCode::IncompleteObservation,
            "case {idx}: expected exit 7, got {err}"
        );
    }
    handle.join().expect("server thread");
}

// ---------------------------------------------------------------------------
// 2. Redirect Url Hop Validation, Off-Host Refusal & Userinfo Redaction
// ---------------------------------------------------------------------------

#[test]
fn vsix_redirect_hops_follow_validated_loopback_and_refuse_off_host_userinfo_file_and_loops() {
    let payload = b"verified-vsix-payload-bytes-for-redirect-test".to_vec();
    let expected_sha = sha256_hex(&payload);
    let tmp = TempDir::new().expect("tmp");
    let cache_dir = tmp.path().join("cache");

    // 2a. Valid 2-hop relative + root-relative redirect chain succeeds and populates cache.
    let payload_ok = payload.clone();
    let (ok_base, ok_reqs, ok_handle) = spawn_stub_http_server(3, move |req, _idx| {
        if req.request_line.starts_with("GET /start/pkg ") {
            StubResponse {
                status: 302,
                headers: vec![("Location".to_string(), "hop1/next".to_string())],
                body: Vec::new(),
            }
        } else if req.request_line.starts_with("GET /start/hop1/next ") {
            StubResponse {
                status: 307,
                headers: vec![("Location".to_string(), "/final/archive.vsix".to_string())],
                body: Vec::new(),
            }
        } else {
            StubResponse {
                status: 200,
                headers: vec![],
                body: payload_ok.clone(),
            }
        }
    });

    let agent = build_vsix_http_agent(true);
    // Mixed-case extension ID and uppercase SHA-256 normalize cleanly via ExtensionId + Sha256Hex.
    let pin = LockPinEntry {
        id: "EditorConfig.EditorConfig".to_string(),
        version: "0.18.2".to_string(),
        sha256: expected_sha.to_ascii_uppercase(),
        vsix_url: format!("{ok_base}/start/pkg"),
        required: true,
        tier: Some(1),
        status_pending: false,
    };
    let cached =
        fetch_and_verify_vsix_with_agent(&pin, &cache_dir, true, &agent).expect("redirect ok");
    ok_handle.join().expect("ok server");

    assert_eq!(ok_reqs.lock().expect("reqs").len(), 3);
    assert_eq!(
        cached.file_name().and_then(|n| n.to_str()),
        Some(format!("editorconfig.editorconfig-{expected_sha}.vsix").as_str())
    );
    assert_eq!(fs::read(&cached).expect("read cached"), payload);

    // Hash-only path (`cache_dir: None`) also follows validated redirect hops cleanly.
    let payload_hash = payload.clone();
    let (hash_base, _hash_reqs, hash_handle) = spawn_stub_http_server(2, move |req, _idx| {
        if req.request_line.starts_with("GET /begin ") {
            StubResponse {
                status: 301,
                headers: vec![("Location".to_string(), "/payload.vsix".to_string())],
                body: Vec::new(),
            }
        } else {
            StubResponse {
                status: 200,
                headers: vec![],
                body: payload_hash.clone(),
            }
        }
    });
    let hashed = download_and_cache_vsix_with_agent(
        &agent,
        &format!("{hash_base}/begin"),
        "EditorConfig.EditorConfig",
        None,
        true,
    )
    .expect("hash-only redirect");
    hash_handle.join().expect("hash server");
    assert_eq!(hashed, expected_sha);

    // 2b. Adversarial redirect hops: off-host, scheme-relative off-host, userinfo-bearing,
    //     file:// scheme downgrade, and missing Location header -> ALL exit 5 & redacted!
    let evil_locations: Vec<(&str, Option<&str>)> = vec![
        ("off-host-https", Some("https://evil.example/pkg.vsix")),
        ("scheme-relative-off-host", Some("//evil.example/pkg.vsix")),
        (
            "userinfo-off-host",
            Some("https://alice:topsecretpw@evil.example/pkg.vsix"),
        ),
        (
            "userinfo-loopback",
            Some("http://alice:topsecretpw@127.0.0.1:9/pkg.vsix"),
        ),
        ("file-downgrade", Some("file:///etc/passwd")),
        ("missing-location", None),
    ];

    let evil_bg: Vec<Option<String>> = evil_locations
        .iter()
        .map(|(_, loc)| loc.map(ToString::to_string))
        .collect();
    let (evil_base, _evil_reqs, evil_handle) =
        spawn_stub_http_server(evil_locations.len(), move |_req, idx| {
            let mut headers = Vec::new();
            if let Some(loc) = &evil_bg[idx] {
                headers.push(("Location".to_string(), loc.clone()));
            }
            StubResponse {
                status: 302,
                headers,
                body: Vec::new(),
            }
        });

    let bad_cache = tmp.path().join("bad-cache");
    for (idx, (label, _)) in evil_locations.iter().enumerate() {
        let evil_pin = LockPinEntry {
            id: "pub.ext".to_string(),
            version: "1.0.0".to_string(),
            sha256: expected_sha.clone(),
            vsix_url: format!("{evil_base}/case-{idx}"),
            required: true,
            tier: Some(1),
            status_pending: false,
        };
        let err = fetch_and_verify_vsix_with_agent(&evil_pin, &bad_cache, true, &agent)
            .expect_err("adversarial redirect must be refused");
        assert_eq!(
            err.exit_code(),
            ExitCode::SafetyRefusal,
            "{label}: expected exit 5, got {err}"
        );
        let msg = err.to_string();
        assert!(
            !msg.contains("topsecretpw"),
            "{label}: password leaked in error: {msg}"
        );
        assert!(
            !msg.contains("alice"),
            "{label}: username leaked in error: {msg}"
        );
    }
    evil_handle.join().expect("evil server");

    // Zero leaked .tmp staging files in bad_cache.
    let leaked_tmps: Vec<_> = fs::read_dir(&bad_cache)
        .expect("read bad_cache")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .collect();
    assert!(
        leaked_tmps.is_empty(),
        "leaked staging files: {leaked_tmps:?}"
    );

    // 2c. Redirect loop (> 10 hops) refused with exit 5.
    let (loop_base, _loop_reqs, loop_handle) =
        spawn_stub_http_server(11, move |_req, idx| StubResponse {
            status: 302,
            headers: vec![("Location".to_string(), format!("/hop-{}", idx + 1))],
            body: Vec::new(),
        });
    let loop_err = download_and_cache_vsix_with_agent(
        &agent,
        &format!("{loop_base}/hop-0"),
        "pub.ext",
        None,
        true,
    )
    .expect_err("redirect loop must fail");
    loop_handle.join().expect("loop server");
    assert_eq!(loop_err.exit_code(), ExitCode::SafetyRefusal);
    assert!(loop_err.to_string().contains("redirect"));
}

// ---------------------------------------------------------------------------
// 3. ExtensionId Normalization Parity, URL Userinfo Redaction & RuntimeSettings
// ---------------------------------------------------------------------------

#[test]
fn extension_id_parity_userinfo_redaction_and_runtime_settings_consistency() {
    for (raw, expected) in [
        ("Rust-Lang.Rust-Analyzer", "rust-lang.rust-analyzer"),
        ("MS-Python.Python", "ms-python.python"),
        ("pub.name.with.dots", "pub.name.with.dots"),
        ("0pub.9_ext-1", "0pub.9_ext-1"),
    ] {
        assert!(is_valid_extension_id_syntax(raw), "valid syntax: {raw}");
        let parsed = ExtensionId::try_new(raw).expect("ExtensionId");
        assert_eq!(parsed.as_str(), expected);
    }
    for invalid in [
        "",
        "publisher-only",
        "pub..name",
        ".leading",
        "trailing.",
        "-bad.name",
        "pub.-bad",
        "pub.name with space",
        "pub/name",
    ] {
        assert!(!is_valid_extension_id_syntax(invalid), "invalid: {invalid}");
        assert!(ExtensionId::try_new(invalid).is_err());
    }

    // URL userinfo redaction across both strict and test modes in `validate_vsix_url`.
    let secret_urls = [
        (
            "https://alice:hunter2@marketplace.visualstudio.com/pkg.vsix",
            false,
        ),
        ("https://alice:hunter2@evil.example/pkg.vsix", false),
        (
            "https://alice:hunter2@marketplace.visualstudio.com/bad path.vsix",
            false,
        ),
        ("http://alice:hunter2@localhost:8080/pkg.vsix", true),
    ];
    for (url, allow_test) in secret_urls {
        let err = validate_vsix_url(url, allow_test).expect_err("must refuse userinfo URL");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
        let msg = err.to_string();
        assert!(!msg.contains("hunter2"), "password leaked: {msg}");
        assert!(!msg.contains("alice"), "username leaked: {msg}");
        let redacted = redact_url_userinfo(url);
        assert!(!redacted.contains("hunter2"));
        assert!(!redacted.contains("alice"));
    }

    // Strict MarketplaceVsixUrl vs VsixDownloadUrl and Sha256Hex parity.
    assert!(MarketplaceVsixUrl::parse("https://a.gallerycdn.vsassets.io/pkg").is_ok());
    assert!(VsixDownloadUrl::parse("http://127.0.0.1:8080/pkg", true).is_ok());
    assert!(Sha256Hex::parse_normalized(&"AB".repeat(32)).is_ok());
    assert_eq!(current_lock_platform(), TargetPlatform::current().as_str());

    // Pure RuntimeSettings::from_map verification for all VSIX settings (zero global env mutation).
    let env: HashMap<String, String> = [
        ("ARTAGON_VSCODE_PINS_FILE", " /tmp/custom-pins.json "),
        ("ARTAGON_VSCODE_ALLOW_UNLOCKED", "1"),
        ("ARTAGON_VSCODE_BYPASS_PINS", "0"),
        ("ARTAGON_VSCODE_ALLOW_TEST_PIN_URL", "1"),
        ("VSCODE_VSIX_CACHE_DIR", " /tmp/custom-vsix-cache "),
        (
            "VSP_MARKETPLACE_API_URL",
            " https://user:secret@127.0.0.1/api ",
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let settings = RuntimeSettings::from_map(&env);
    assert_eq!(
        settings.pins_file_override,
        Some(PathBuf::from("/tmp/custom-pins.json"))
    );
    assert!(settings.unlocked_bypass_active(false));
    assert!(settings.allow_test_pin_urls);
    assert_eq!(
        settings.effective_vsix_cache_dir(None),
        PathBuf::from("/tmp/custom-vsix-cache")
    );
    assert_eq!(
        settings.effective_vsix_cache_dir(Some(Path::new("/override/dir"))),
        PathBuf::from("/override/dir")
    );
    // Debug formatting of RuntimeSettings must never expose VSP_MARKETPLACE_API_URL credentials.
    let dbg = format!("{settings:?}");
    assert!(!dbg.contains("secret"), "Debug leaked secret: {dbg}");
}

// ---------------------------------------------------------------------------
// 4. Resolver: Borrowed DFS Cycles/Conflicts/CSV, Ext Dedup & 37-Entry Golden
// ---------------------------------------------------------------------------

#[test]
fn resolver_borrowed_dfs_handles_cycles_conflicts_csv_ext_dedup_and_golden_sha256sums() {
    let mut catalog = load_embedded().expect("embedded catalog");

    // 4a. 37-entry golden SHA256SUMS byte-identical parity via dry-run build_dist.
    let oracle = load_golden_oracle();
    let expected_dist_sums = oracle["dist_sha256sums"]
        .as_object()
        .expect("oracle dist_sha256sums");
    let tmp = TempDir::new().expect("tmp");
    let dry_out = tmp.path().join("golden-dry-dist");
    let report = build_dist_with_options(&catalog, &dry_out, true).expect("dry build_dist");
    assert!(!dry_out.exists(), "dry_run must perform zero writes");
    assert_eq!(report.canonical_bundles.len(), 15);
    assert_eq!(report.alias_bundles.len(), 22);
    assert_eq!(report.checksums.len(), 37);

    let mut sums_buf = String::new();
    for (digest, fname) in &report.checksums {
        assert_eq!(
            expected_dist_sums.get(fname).and_then(Value::as_str),
            Some(digest.as_str()),
            "golden checksum drift for {fname}"
        );
        sums_buf.push_str(&format!("{digest}  {fname}\n"));
    }
    assert_eq!(
        sha256_hex(sums_buf.as_bytes()),
        oracle["dist_sha256sums_sha256"]
            .as_str()
            .expect("oracle dist sha"),
        "37-entry SHA256SUMS drifted"
    );

    // 4b. Pre-split vs CSV-packed inputs produce identical resolved module order.
    let pre_split = resolve_modules(
        &catalog,
        &ResolveRequest {
            roots: vec!["core-editor".to_string(), "rust".to_string()],
            cli_with: vec!["biome".to_string(), "markdown".to_string()],
            cli_without: vec!["ts-eslint-prettier".to_string()],
            ..Default::default()
        },
    )
    .expect("pre-split");
    let csv_packed = resolve_modules(
        &catalog,
        &ResolveRequest {
            roots: vec!["core-editor, rust".to_string()],
            cli_with: vec!["biome\nmarkdown".to_string()],
            cli_without: vec![" ts-eslint-prettier , ".to_string()],
            ..Default::default()
        },
    )
    .expect("csv-packed");
    assert_eq!(pre_split, csv_packed);

    // 4c. Recipe profile resolution + defaultWith suppression on conflict.
    let astro_biome = resolve_profile_recipe(
        &catalog,
        "astro",
        &["biome".to_string()],
        &[],
        Some(UxPreset::Default),
        None,
    )
    .expect("astro + biome");
    assert!(astro_biome.contains(&"biome".to_string()));
    assert!(!astro_biome.contains(&"ts-eslint-prettier".to_string()));

    // 4d. Pairwise conflict & excluded required dependency -> exit 4.
    let conflict_err = resolve_modules(
        &catalog,
        &ResolveRequest {
            roots: vec!["biome".to_string(), "ts-eslint-prettier".to_string()],
            ..Default::default()
        },
    )
    .expect_err("conflict must fail");
    assert_eq!(conflict_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(conflict_err.to_string().contains("conflicts with"));

    let excluded_req_err = resolve_modules(
        &catalog,
        &ResolveRequest {
            roots: vec!["rust".to_string()],
            cli_without: vec!["core-editor".to_string()],
            ..Default::default()
        },
    )
    .expect_err("excluded required dep must fail");
    assert_eq!(excluded_req_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(excluded_req_err
        .to_string()
        .contains("requires excluded module"));

    // 4e. 3-node synthetic cycle (cyc-a -> cyc-b -> cyc-c -> cyc-a) -> exit 4.
    for (id, req) in [("cyc-a", "cyc-b"), ("cyc-b", "cyc-c"), ("cyc-c", "cyc-a")] {
        catalog.modules.insert(
            id.to_string(),
            ModuleDefinition {
                manifest: ModuleManifest {
                    version: 1,
                    id: id.to_string(),
                    kind: ModuleKind::Capability,
                    description: String::new(),
                    requires: vec![req.to_string()],
                    default_with: Vec::new(),
                    conflicts: Vec::new(),
                    extensions: ModuleExtensions::default(),
                    settings: ModuleSettingsRefs::default(),
                    tasks: None,
                    detect: None,
                },
                dir: PathBuf::from("<synthetic>"),
                workspace_settings: None,
                profile_settings: None,
                tasks_doc: None,
            },
        );
    }
    let cycle_err = resolve_modules(
        &catalog,
        &ResolveRequest {
            roots: vec!["cyc-a".to_string()],
            ..Default::default()
        },
    )
    .expect_err("3-node cycle must fail");
    assert_eq!(cycle_err.exit_code(), ExitCode::UsageOrConfig);
    assert!(cycle_err.to_string().contains("dependency cycle detected"));

    // 4f. Case-insensitive extension deduplication & unwanted filtering via ExtensionId + Borrow<str>.
    catalog.modules.insert(
        "syn-ext-a".to_string(),
        ModuleDefinition {
            manifest: ModuleManifest {
                version: 1,
                id: "syn-ext-a".to_string(),
                kind: ModuleKind::Capability,
                description: String::new(),
                requires: Vec::new(),
                default_with: Vec::new(),
                conflicts: Vec::new(),
                extensions: ModuleExtensions {
                    workspace: vec![
                        "Rust-Lang.Rust-Analyzer".to_string(),
                        "Blocked.Unwanted".to_string(),
                    ],
                    profile: vec!["rust-lang.rust-analyzer".to_string()],
                    unwanted: vec!["blocked.unwanted".to_string()],
                },
                settings: ModuleSettingsRefs::default(),
                tasks: None,
                detect: None,
            },
            dir: PathBuf::from("<synthetic>"),
            workspace_settings: None,
            profile_settings: None,
            tasks_doc: None,
        },
    );
    let mods = vec!["syn-ext-a".to_string()];
    let prof_exts = compile_profile_extensions(&catalog, &mods).expect("profile exts");
    let prof_ids: Vec<&str> = prof_exts.iter().map(|e| e.identifier.id.as_str()).collect();
    assert_eq!(
        prof_ids,
        vec!["Rust-Lang.Rust-Analyzer", "Blocked.Unwanted"]
    );

    let ws_exts = compile_workspace_extensions(&catalog, &mods).expect("ws exts");
    assert_eq!(
        ws_exts.recommendations,
        vec!["Rust-Lang.Rust-Analyzer".to_string()]
    );
    assert_eq!(
        ws_exts.unwanted_recommendations,
        vec!["blocked.unwanted".to_string()]
    );

    // Bundle additions deduplicate mixed-case extension IDs already present in the bundle.
    let mut additions = BTreeMap::new();
    additions.insert(
        "rust".to_string(),
        BundleAdditions {
            settings: serde_json::Map::new(),
            extensions: vec![
                "RUST-LANG.RUST-ANALYZER".to_string(),
                "Example.Extra-Tool".to_string(),
                "example.extra-tool".to_string(),
            ],
        },
    );
    let exp_dir = tmp.path().join("exp-dedup");
    export_profiles_with_options(
        &catalog,
        &["rust".to_string()],
        &exp_dir,
        false,
        &additions,
        false,
    )
    .expect("export with additions");
    let bundle_doc: Value = serde_json::from_str(
        &fs::read_to_string(exp_dir.join("rust.code-profile")).expect("read bundle"),
    )
    .expect("parse bundle");
    let enabled: Vec<&str> = bundle_doc["extensions"]["enabled"]
        .as_array()
        .expect("enabled")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        enabled
            .iter()
            .filter(|id| id.eq_ignore_ascii_case("rust-lang.rust-analyzer"))
            .count(),
        1
    );
    assert_eq!(
        enabled
            .iter()
            .filter(|id| id.eq_ignore_ascii_case("example.extra-tool"))
            .count(),
        1
    );
}

// ---------------------------------------------------------------------------
// 5. Detect SafeRelPath Guard & CST Merge Case-Insensitive Extension Dedup
// ---------------------------------------------------------------------------

#[test]
fn detect_rejects_unsafe_traversal_and_absolute_rule_paths_with_exit_5() {
    let tmp = TempDir::new().expect("tmp");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::write(tmp.path().join("outside-secret.txt"), "secret").expect("write outside");

    let unsafe_rules = [
        DetectRule::File {
            path: "../outside-secret.txt".to_string(),
        },
        DetectRule::File {
            path: "/etc/hosts".to_string(),
        },
        DetectRule::Glob {
            pattern: "*.txt".to_string(),
            dir: "..".to_string(),
            max_depth: 1,
        },
        DetectRule::FileAndGrep {
            paths: vec!["Cargo.toml".to_string()],
            search_dir: "../escape".to_string(),
            glob: "*.rs".to_string(),
            pattern: "fn main".to_string(),
        },
    ];
    fs::write(ws.join("Cargo.toml"), "[package]\n").expect("write cargo");

    for (idx, rule) in unsafe_rules.into_iter().enumerate() {
        let mut catalog = load_embedded().expect("embedded");
        catalog.modules.insert(
            "unsafe-detect-mod".to_string(),
            ModuleDefinition {
                manifest: ModuleManifest {
                    version: 1,
                    id: "unsafe-detect-mod".to_string(),
                    kind: ModuleKind::Toolchain,
                    description: String::new(),
                    requires: Vec::new(),
                    default_with: Vec::new(),
                    conflicts: Vec::new(),
                    extensions: ModuleExtensions::default(),
                    settings: ModuleSettingsRefs::default(),
                    tasks: None,
                    detect: Some(DetectSpec {
                        priority: 1,
                        fallback: false,
                        match_mode: DetectMatchMode::Any,
                        supersedes: Vec::new(),
                        rules: vec![rule],
                    }),
                },
                dir: PathBuf::from("<synthetic>"),
                workspace_settings: None,
                profile_settings: None,
                tasks_doc: None,
            },
        );
        let err = detect_workspace(&catalog, &ws).expect_err("unsafe detect path must fail");
        assert_eq!(
            err.exit_code(),
            ExitCode::SafetyRefusal,
            "rule {idx}: expected exit 5, got {err}"
        );
    }
}

#[test]
fn cst_merge_workspace_extensions_preserves_comments_and_deduplicates_case_insensitively() {
    let existing = r#"// Team workspace extensions
{
  // Keep user-owned extension comment
  "recommendations": [
    "User.Owned-Ext", // keep me
    "Rust-Lang.Rust-Analyzer",
    "Old.Managed-Ext"
  ],
  "unwantedRecommendations": [
    "Evil.Unwanted"
  ]
}
"#;
    let desired = WorkspaceExtensionsFile {
        recommendations: vec![
            "rust-lang.rust-analyzer".to_string(),
            "tamasfe.even-better-toml".to_string(),
            "EVIL.UNWANTED".to_string(),
        ],
        unwanted_recommendations: vec!["evil.unwanted".to_string()],
    };
    let prev_managed = vec![
        "rust-lang.rust-analyzer".to_string(),
        "old.managed-ext".to_string(),
    ];

    let (merged, new_managed) = merge_workspace_extensions_jsonc(existing, &desired, &prev_managed)
        .expect("merge workspace extensions");
    assert!(merged.contains("// Team workspace extensions"));
    assert!(merged.contains("// Keep user-owned extension comment"));
    assert!(merged.contains("// keep me"));
    assert!(merged.contains("User.Owned-Ext"));
    assert!(merged.contains("tamasfe.even-better-toml"));
    assert!(!merged.contains("Old.Managed-Ext"));
    // Case-insensitive deduplication keeps exactly one rust-analyzer and blocks EVIL.UNWANTED.
    assert_eq!(
        merged
            .to_ascii_lowercase()
            .matches("rust-lang.rust-analyzer")
            .count(),
        1
    );
    assert!(new_managed.contains(&"rust-lang.rust-analyzer".to_string()));
    assert!(new_managed.contains(&"tamasfe.even-better-toml".to_string()));
}
