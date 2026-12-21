//! VSIX supply-chain lock verifier, bounded 4-worker concurrent downloader with shared
//! connection pooling and per-hop HTTPS + host allowlist redirect validation, XDG VSIX
//! cache verification, and `--repair-pins`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::exit_codes::{VspError, VspResult};
use crate::marketplace::{post_extension_query, ExtensionQueryRequest};
use crate::model::{ExtensionPin, PinVsixUrl, PinsLoadState, WorkspaceCatalog};
use crate::schema_loader::{
    embedded_snapshot_files, parse_lockfile_manifest_bytes, parse_raw_lockfile_bytes, LockEntry,
    LockEntryStatus, LockfileManifest, RawLockEntryDto, Tier1Lock, Tier2Lock, EMBEDDED_ROOT_LABEL,
};
use crate::settings::RuntimeSettings;
use crate::types::{
    redact_url_userinfo, ExtensionId, MarketplaceVsixUrl, SemverVersion, Sha256Hex, TargetPlatform,
    VsixDownloadUrl,
};
use crate::vscode::InstalledExtension;

/// Maximum number of concurrent VSIX download/verification worker threads.
pub const MAX_VSIX_WORKERS: usize = 4;

/// Result of one VSIX job: the install argument, or `(message, is_safety_refusal, kind)`.
type WorkerOutcome = Result<String, (String, bool, VsixFailureKind)>;

/// Maximum number of HTTP redirects followed while validating every hop.
const MAX_REDIRECT_HOPS: usize = 10;

/// Maximum VSIX archive download size (`1 GiB`) to accommodate large native AI extensions
/// (for example `openai.chatgpt` > 340 MiB) while still bounding disk usage during `64 KiB`
/// streaming verification.
const MAX_VSIX_BYTES: u64 = 1024 * 1024 * 1024;

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolved VSIX lock entry sourced from `vsp.lock.json` or `catalog/extension-pins.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockPinEntry {
    /// Lowercase extension identifier (`publisher.name`).
    pub id: String,
    /// Pinned semver version string.
    pub version: String,
    /// Expected lowercase 64-hex SHA-256 digest.
    pub sha256: String,
    /// Official Marketplace HTTPS VSIX download URL.
    pub vsix_url: String,
    /// Whether this entry is strictly required (Tier 1 / `pinRequired`).
    pub required: bool,
    /// Lock tier from `vsp.lock.json` (`1` = hash-locked, `2` = version-locked). `None` for
    /// entries from a flat pin manifest.
    pub tier: Option<u8>,
    /// `true` when the lockfile entry is marked `status: "pending_refresh"`.
    pub status_pending: bool,
}

impl LockPinEntry {
    /// Returns `true` when the entry has both a SHA-256 digest and a download URL, so the
    /// VSIX can be fetched and verified. A `pending_refresh` entry never has them.
    #[must_use]
    pub fn has_verified_artifact(&self) -> bool {
        !self.sha256.is_empty() && !self.vsix_url.is_empty()
    }
}

/// Returns `true` when `catalog` was loaded from the compile-time embedded snapshot rather
/// than an explicit external `--catalog <DIR>`.
#[must_use]
pub fn catalog_is_embedded(catalog: &WorkspaceCatalog) -> bool {
    catalog.root == Path::new(EMBEDDED_ROOT_LABEL)
}

/// Returns the trimmed path from `ARTAGON_VSCODE_PINS_FILE` when set and non-empty.
#[must_use]
pub fn pins_file_override_path() -> Option<PathBuf> {
    RuntimeSettings::from_env().pins_file_override
}

/// Returns the Marketplace/lockfile target platform key for the running host.
#[must_use]
pub fn current_lock_platform() -> &'static str {
    TargetPlatform::current().as_str()
}

/// Builds a shared `ureq::Agent` configured for VSIX artifact downloads with manual
/// redirect handling (`max_redirects(0)`) so every hop is validated against the strict
/// Marketplace host allowlist.
#[must_use]
pub fn build_vsix_http_agent(allow_test_urls: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .https_only(!allow_test_urls)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Builds a shared `ureq::Agent` for Visual Studio Marketplace JSON API queries.
#[must_use]
pub fn build_marketplace_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// Options controlling VSIX pin resolution and download verification.
#[derive(Debug, Clone, Default)]
pub struct VsixVerifyOptions {
    /// Explicit `--allow-unlocked` bypass (selectively relaxes `pending_refresh` / missing
    /// target entries while still verifying pinned SHA-256 digests).
    pub allow_unlocked: bool,
    /// Override VSIX cache directory (defaults to `VSCODE_VSIX_CACHE_DIR` or `${XDG_CACHE_HOME:-~/.cache}/vsp/vsix`).
    pub cache_dir: Option<PathBuf>,
}

/// Machine-readable cause category for a [`VsixFailure`], enabling grouped refusal diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VsixFailureKind {
    /// Tier 1 lock entry is marked `pending_refresh` (not yet refreshed with a verified digest).
    Tier1PendingRefresh,
    /// Tier 1 lock entry has no verified VSIX digest for the running host platform.
    Tier1MissingHostTarget,
    /// `pinRequired=true` lock policy has no pin entry for the extension.
    PinRequiredMissing,
    /// Version lock string is not valid semver.
    InvalidVersion,
    /// Cryptographic or URL policy refusal (SHA-256 mismatch, off-host URL/redirect, bad ID).
    VerificationRefusal,
    /// Non-safety operational download or I/O failure.
    Operational,
}

/// Failure detail for a single VSIX resolution/verification entry.
#[derive(Debug, Clone)]
pub struct VsixFailure {
    /// Extension identifier (`publisher.name`).
    pub id: String,
    /// Human-readable error message.
    pub message: String,
    /// `true` when the failure is a fail-closed security/policy refusal (exit `5`).
    pub is_safety_refusal: bool,
    /// Structured cause category for grouped diagnostics.
    pub kind: VsixFailureKind,
}

/// Result of resolving install targets for a list of extension IDs.
#[derive(Debug, Clone)]
pub struct ResolvedInstallTargets {
    /// Ordered `(extension_id, install_arg)` pairs where `install_arg` is either a verified
    /// local `.vsix` path or an extension ID (or `id@version` for Tier 2).
    pub targets: Vec<(String, String)>,
    /// Extensions that failed pin lookup or VSIX verification.
    pub failures: Vec<VsixFailure>,
    /// `true` if `--allow-unlocked` / `ARTAGON_VSCODE_ALLOW_UNLOCKED=1` actually relaxed at
    /// least one pending/missing lock entry or a missing/invalid pin manifest.
    pub unlocked_bypass: bool,
    /// `true` when `ARTAGON_VSCODE_PINS_FILE` overrode `vsp.lock.json` for this resolution.
    pub pins_file_override: bool,
    /// Sorted unique Tier 2 extension IDs that lacked a verified version pin (`pending_refresh`
    /// or `version == None`) and therefore resolved unpinned.
    pub tier2_unpinned: Vec<String>,
}

/// Planned pin-repair operation for `--repair-pins`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinRepairItem {
    /// Lowercase extension identifier.
    pub id: String,
    /// Currently installed version string.
    pub installed_version: String,
    /// Pinned target version string.
    pub pinned_version: String,
    /// `true` when `pinned_version < installed_version` by semver comparison.
    pub is_downgrade: bool,
    /// Lock entry backing the repair.
    pub pin: LockPinEntry,
}

/// Single version record returned by a Marketplace `extensionquery` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceVersionInfo {
    /// Extension version string.
    pub version: String,
    /// Target platform (`None` or `Some("universal")` for universal VSIXs, or e.g. `darwin-arm64`).
    pub target_platform: Option<String>,
    /// Marketplace `VSIXPackage` download URL, if present.
    pub vsix_url: Option<String>,
    /// `true` when `Microsoft.VisualStudio.Code.PreRelease == "true"`.
    pub is_prerelease: bool,
}

/// Resolves the XDG VSIX cache directory (`VSCODE_VSIX_CACHE_DIR` or `${XDG_CACHE_HOME:-~/.cache}/vsp/vsix`).
#[must_use]
pub fn resolve_vsix_cache_dir(override_dir: Option<&Path>) -> PathBuf {
    RuntimeSettings::from_env().effective_vsix_cache_dir(override_dir)
}

/// Returns `true` when `ARTAGON_VSCODE_ALLOW_TEST_PIN_URL=1` enables local test URLs.
#[must_use]
pub fn allow_test_pin_urls() -> bool {
    RuntimeSettings::from_env().allow_test_pin_urls
}

/// Returns `true` when explicit unlocked bypass is active via CLI flag or env hook.
#[must_use]
pub fn unlocked_bypass_active(cli_allow_unlocked: bool) -> bool {
    RuntimeSettings::from_env().unlocked_bypass_active(cli_allow_unlocked)
}

fn parse_download_url(url: &str, allow_test_urls: bool) -> VspResult<VsixDownloadUrl> {
    let parsed = if allow_test_urls {
        VsixDownloadUrl::parse(url, true)
    } else {
        MarketplaceVsixUrl::parse(url).map(VsixDownloadUrl::from)
    };
    parsed.map_err(|err| VspError::SafetyRefusal(format!("vsix: {err}")))
}

/// Validates a VSIX download URL against the strict Marketplace HTTPS allowlist:
/// - `https://marketplace.visualstudio.com/...`
/// - `https://*.gallerycdn.vsassets.io/...`
/// - `https://*.gallery.vsassets.io/...`
///
/// Uses [`MarketplaceVsixUrl`] (strict mode) and [`VsixDownloadUrl`] (test mode), matching
/// [`crate::policy::check_vsix_url`] while redacting any authority userinfo before formatting
/// diagnostics. Rejects HTTP downgrades, userinfo (`@`), and off-host URLs with
/// [`VspError::SafetyRefusal`] (exit `5`). When `allow_test_urls` is `true`, it also permits
/// `http://` with a host that is exactly `localhost`, `127.0.0.1`, or `[::1]`, and hostless
/// `file://`, for offline fixtures.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if the URL fails scheme or host validation.
pub fn validate_vsix_url(url: &str, allow_test_urls: bool) -> VspResult<()> {
    parse_download_url(url, allow_test_urls).map(|_| ())
}

/// Unified fail-closed loader for the 4-tier `vsp.lock.json` lockfile shared by `vsix.rs`,
/// `doctor.rs`, and `dev_ops.rs`.
///
/// - For embedded catalogs, returns the already-parsed [`WorkspaceCatalog::lockfile`] directly
///   without re-parsing JSON.
/// - For external catalog directories, reads and strictly parses `<root>/vsp.lock.json` when
///   present on disk (failing closed with [`VspError::SafetyRefusal`] on unreadable or malformed
///   JSON, never silently returning empty), falling back to `catalog.lockfile` if no file exists
///   at `<root>/vsp.lock.json`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if `vsp.lock.json` exists but is unreadable
/// or malformed.
pub fn load_lockfile_strict(catalog: &WorkspaceCatalog) -> VspResult<Option<LockfileManifest>> {
    if catalog_is_embedded(catalog) {
        if let Some(lockfile) = &catalog.lockfile {
            return Ok(Some(lockfile.clone()));
        }
        if let Some((_, bytes)) = embedded_snapshot_files()
            .iter()
            .find(|(p, _)| *p == "vsp.lock.json")
        {
            let doc = parse_lockfile_bytes(bytes, "<embedded>/vsp.lock.json")?;
            return Ok(Some(doc));
        }
        return Ok(None);
    }

    let lock_path = catalog.root.join("vsp.lock.json");
    if lock_path.is_file() {
        let bytes = fs::read(&lock_path).map_err(|err| {
            VspError::SafetyRefusal(format!(
                "vsix: unreadable vsp.lock.json {}: {err}",
                lock_path.display()
            ))
        })?;
        let doc = parse_lockfile_bytes(&bytes, &lock_path.display().to_string())?;
        return Ok(Some(doc));
    }

    Ok(catalog.lockfile.clone())
}

fn parse_lockfile_bytes(raw_bytes: &[u8], label: &str) -> VspResult<LockfileManifest> {
    parse_lockfile_manifest_bytes(raw_bytes, label).map_err(|err| {
        VspError::SafetyRefusal(format!("vsix: malformed vsp.lock.json {label}: {err}"))
    })
}

fn push_domain_lock_entry(
    entries: &mut BTreeMap<String, LockPinEntry>,
    ext_id: &str,
    rec: &LockEntry,
    host_target: TargetPlatform,
    pin_required: bool,
) {
    let lc = ext_id.to_ascii_lowercase();
    match rec {
        LockEntry::Tier1(t1) => {
            let (version, sha, url, pending) = match t1 {
                Tier1Lock::VerifiedUniversal {
                    version, digest, ..
                } => (
                    version.as_str().to_string(),
                    digest.sha256.as_str().to_string(),
                    digest.vsix_url.as_str().to_string(),
                    false,
                ),
                Tier1Lock::VerifiedPlatform { version, .. } => {
                    let digest = rec.host_digest(host_target);
                    (
                        version.as_str().to_string(),
                        digest.map_or_else(String::new, |d| d.sha256.as_str().to_string()),
                        digest.map_or_else(String::new, |d| d.vsix_url.as_str().to_string()),
                        false,
                    )
                }
                Tier1Lock::PendingRefresh { .. } => {
                    (String::new(), String::new(), String::new(), true)
                }
            };
            entries.insert(
                lc.clone(),
                LockPinEntry {
                    id: lc,
                    version,
                    sha256: sha,
                    vsix_url: url,
                    required: true,
                    tier: Some(1),
                    status_pending: pending,
                },
            );
        }
        LockEntry::Tier2(t2) => {
            let (version, pending) = match t2 {
                Tier2Lock::Verified { version, .. } => (version.as_str().to_string(), false),
                Tier2Lock::PendingRefresh { .. } => (String::new(), true),
            };
            entries.insert(
                lc.clone(),
                LockPinEntry {
                    id: lc,
                    version,
                    sha256: String::new(),
                    vsix_url: String::new(),
                    required: pin_required,
                    tier: Some(2),
                    status_pending: pending,
                },
            );
        }
        LockEntry::Tier3 => {}
    }
}

fn push_raw_lock_entry(
    entries: &mut BTreeMap<String, LockPinEntry>,
    ext_id: &str,
    rec: &RawLockEntryDto,
    host_platform: &str,
    pin_required: bool,
) {
    if !matches!(rec.tier, 1 | 2) {
        return;
    }
    let pending = rec.status == Some(LockEntryStatus::PendingRefresh);
    let native_only = rec.universal == Some(false);
    let targets = rec.targets.as_ref();
    let (sha, url) = if pending {
        ("", "")
    } else if native_only {
        // Platform-specific record (`universal: false`): require a matching host-platform
        // target; never fall back to `"universal"` or flat top-level `sha256`/`vsixUrl`.
        let target = (host_platform != "universal")
            .then(|| targets.and_then(|t| t.get(host_platform)))
            .flatten();
        (
            target.map_or("", |t| t.sha256.as_str()),
            target.map_or("", |t| t.vsix_url.as_str()),
        )
    } else {
        let platform_target = targets
            .and_then(|t| t.get(host_platform))
            .or_else(|| targets.and_then(|t| t.get("universal")));
        (
            platform_target
                .map(|t| t.sha256.as_str())
                .or(rec.sha256.as_deref())
                .unwrap_or(""),
            platform_target
                .map(|t| t.vsix_url.as_str())
                .or(rec.vsix_url.as_deref())
                .unwrap_or(""),
        )
    };
    let lc = ext_id.to_ascii_lowercase();
    entries.insert(
        lc.clone(),
        LockPinEntry {
            id: lc,
            version: rec.version.clone().unwrap_or_default(),
            sha256: sha.to_ascii_lowercase(),
            vsix_url: url.to_string(),
            required: rec.tier == 1 || pin_required,
            tier: Some(rec.tier),
            status_pending: pending,
        },
    );
}

/// Resolves a VSIX lock index combining `vsp.lock.json` and `catalog/extension-pins.json`
/// (or an explicit `ARTAGON_VSCODE_PINS_FILE` override).
///
/// Fails closed with [`VspError::SafetyRefusal`] (exit `5`) when the pins manifest or lockfile
/// is missing or invalid and `allow_unlocked` is `false`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) when lock metadata is missing/malformed and
/// unlocked bypass is not enabled.
pub fn load_combined_pin_index(
    catalog: &WorkspaceCatalog,
    allow_unlocked: bool,
) -> VspResult<(BTreeMap<String, LockPinEntry>, bool, bool)> {
    let settings = RuntimeSettings::from_env();
    load_combined_pin_index_with_settings(catalog, allow_unlocked, true, &settings)
}

fn load_combined_pin_index_with_settings(
    catalog: &WorkspaceCatalog,
    allow_unlocked: bool,
    emit_override_warning: bool,
    settings: &RuntimeSettings,
) -> VspResult<(BTreeMap<String, LockPinEntry>, bool, bool)> {
    let bypass = settings.unlocked_bypass_active(allow_unlocked);
    let mut entries: BTreeMap<String, LockPinEntry> = BTreeMap::new();
    let mut pin_required = false;
    let override_path = settings.pins_file_override.as_deref();

    // 1. Authoritative 4-tier `vsp.lock.json` entries (unless explicitly overridden by ARTAGON_VSCODE_PINS_FILE).
    if let Some(path) = override_path {
        if emit_override_warning {
            eprintln!(
                "vsix: WARNING: ARTAGON_VSCODE_PINS_FILE={} overrides catalog vsp.lock.json; supply-chain lock verification is overridden",
                path.display()
            );
        }
    } else if !catalog_is_embedded(catalog) && catalog.root.join("vsp.lock.json").is_file() {
        let lock_path = catalog.root.join("vsp.lock.json");
        let bytes = fs::read(&lock_path).map_err(|err| {
            VspError::SafetyRefusal(format!(
                "vsix: unreadable vsp.lock.json {}: {err}",
                lock_path.display()
            ))
        })?;
        let raw_doc =
            parse_raw_lockfile_bytes(&bytes, &lock_path.display().to_string()).map_err(|err| {
                VspError::SafetyRefusal(format!(
                    "vsix: malformed vsp.lock.json {}: {err}",
                    lock_path.display()
                ))
            })?;
        if raw_doc.pin_required {
            pin_required = true;
        }
        let host_platform = current_lock_platform();
        for (k, raw_rec) in &raw_doc.extensions {
            push_raw_lock_entry(&mut entries, k, raw_rec, host_platform, pin_required);
        }
    } else if let Some(lock_doc) = load_lockfile_strict(catalog)? {
        if lock_doc.pin_required {
            pin_required = true;
        }
        let host_target = TargetPlatform::current();
        for (k, rec) in &lock_doc.extensions {
            push_domain_lock_entry(&mut entries, k, rec, host_target, pin_required);
        }
    }

    // 2. Mapped pins (`catalog/extension-pins.json` / `ARTAGON_VSCODE_PINS_FILE`).
    match &catalog.pins {
        PinsLoadState::Loaded(manifest) => {
            if manifest.pin_required {
                pin_required = true;
            }
            for (k, pin) in &manifest.pins {
                let lc = k.to_ascii_lowercase();
                entries.entry(lc.clone()).or_insert_with(|| LockPinEntry {
                    id: lc,
                    version: pin.version.as_str().to_string(),
                    sha256: pin.sha256_str().to_string(),
                    vsix_url: pin.vsix_url_str().to_string(),
                    required: manifest.pin_required,
                    tier: None,
                    status_pending: false,
                });
            }
            Ok((entries, pin_required, false))
        }
        PinsLoadState::Missing(path) => {
            if !entries.is_empty() {
                return Ok((entries, pin_required, false));
            }
            if bypass {
                eprintln!(
                    "vsix: WARNING: pins manifest missing ({}); proceeding unlocked (--allow-unlocked)",
                    path.display()
                );
                Ok((entries, false, true))
            } else {
                Err(VspError::SafetyRefusal(format!(
                    "vsix: pins manifest missing or unreadable: {} (pass --allow-unlocked to bypass)",
                    path.display()
                )))
            }
        }
        PinsLoadState::Invalid { path, error } => {
            if bypass {
                eprintln!(
                    "vsix: WARNING: pins manifest invalid ({}: {error}); proceeding unlocked (--allow-unlocked)",
                    path.display()
                );
                Ok((entries, false, true))
            } else {
                Err(VspError::SafetyRefusal(format!(
                    "vsix: invalid pins manifest {}: {error}",
                    path.display()
                )))
            }
        }
    }
}

/// Formats a grouped, multi-line, audience-aware VSIX refusal diagnostic.
///
/// Groups failures by cause (one extension ID per line) and appends a single actionable
/// remedy tailored to whether the user is running the embedded release catalog or an
/// external `--catalog <DIR>`.
#[must_use]
pub fn format_vsix_refusal_summary(
    catalog: &WorkspaceCatalog,
    target_label: &str,
    failures: &[VsixFailure],
) -> String {
    let host_platform = current_lock_platform();
    let mut pending_t1: Vec<&str> = Vec::new();
    let mut missing_target_t1: Vec<&str> = Vec::new();
    let mut missing_required: Vec<&str> = Vec::new();
    let mut other_safety: Vec<(&str, &str)> = Vec::new();
    let mut operational: Vec<(&str, &str)> = Vec::new();

    for f in failures {
        match f.kind {
            VsixFailureKind::Tier1PendingRefresh => pending_t1.push(f.id.as_str()),
            VsixFailureKind::Tier1MissingHostTarget => missing_target_t1.push(f.id.as_str()),
            VsixFailureKind::PinRequiredMissing => missing_required.push(f.id.as_str()),
            VsixFailureKind::InvalidVersion | VsixFailureKind::VerificationRefusal => {
                other_safety.push((f.id.as_str(), f.message.as_str()));
            }
            VsixFailureKind::Operational => {
                operational.push((f.id.as_str(), f.message.as_str()));
            }
        }
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "profile '{target_label}': VSIX verification refused {} extension(s) before any write:",
        failures.len()
    );

    if !pending_t1.is_empty() {
        let _ = writeln!(
            out,
            "  Tier 1 hash lock pending_refresh ({}):",
            pending_t1.len()
        );
        for id in &pending_t1 {
            let _ = writeln!(out, "    - {id}");
        }
    }
    if !missing_target_t1.is_empty() {
        let _ = writeln!(
            out,
            "  Tier 1 hash lock missing target for '{host_platform}' ({}):",
            missing_target_t1.len()
        );
        for id in &missing_target_t1 {
            let _ = writeln!(out, "    - {id}");
        }
    }
    if !missing_required.is_empty() {
        let _ = writeln!(
            out,
            "  pinRequired=true missing lock entry ({}):",
            missing_required.len()
        );
        for id in &missing_required {
            let _ = writeln!(out, "    - {id}");
        }
    }
    if !other_safety.is_empty() {
        let _ = writeln!(
            out,
            "  VSIX integrity / policy refusal ({}):",
            other_safety.len()
        );
        for (id, msg) in &other_safety {
            let _ = writeln!(out, "    - {id}: {msg}");
        }
    }
    if !operational.is_empty() {
        let _ = writeln!(out, "  VSIX download error ({}):", operational.len());
        for (id, msg) in &operational {
            let _ = writeln!(out, "    - {id}: {msg}");
        }
    }

    let has_pending_or_missing =
        !pending_t1.is_empty() || !missing_target_t1.is_empty() || !missing_required.is_empty();
    let remedy = if has_pending_or_missing {
        if catalog_is_embedded(catalog) {
            "This release ships unverified Tier 1 lock entries; pass `--allow-unlocked` to allow pending entries while still verifying pinned SHA-256 digests, or upgrade `vsp`.".to_string()
        } else {
            let dir = catalog.root.display();
            format!(
                "Run `vsp --catalog {dir} dev pins --refresh` and retry with `--catalog {dir}`."
            )
        }
    } else if !other_safety.is_empty() {
        "Verify catalog lockfile digests and Marketplace URLs before retrying; `--allow-unlocked` does not bypass verified SHA-256 or URL checks.".to_string()
    } else {
        "Check network connectivity and retry `vsp sync`.".to_string()
    };

    let _ = write!(out, "  Remedy: {remedy}");
    out
}

/// Downloads (or reuses from XDG cache) and SHA-256 verifies a single VSIX package,
/// returning the verified path inside `cache_dir`.
///
/// Performs:
/// 1. Strict extension ID & SHA-256 format validation.
/// 2. Direct streaming cache-hit verification: verifies SHA-256 directly from the open
///    read-only `File` handle inside the private `0700` XDG cache directory (avoiding
///    256 MiB staging copies on cache hits) and automatically evicts corrupt entries.
///    (Note: cache integrity assumes the same-UID XDG cache directory is trusted; a process
///    running as the same user already controls `$XDG_CACHE_HOME`.)
/// 3. Per-hop HTTPS + Marketplace host allowlist validation across every 3xx redirect
///    (manual redirect loop with `ureq` `max_redirects(0)`).
/// 4. Streaming download to a private `0600` staging file while hashing with `Sha256`.
/// 5. Atomic rename into `cache_dir/<id_lc>-<sha256>.vsix` after SHA-256 matches, with
///    unconditional staging file cleanup on any failure.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) on invalid URL, off-host redirect, or
/// SHA-256 digest mismatch, or [`VspError::Operational`] on network/IO failure.
pub fn fetch_and_verify_vsix(
    pin: &LockPinEntry,
    cache_dir: &Path,
    allow_test_urls: bool,
) -> VspResult<PathBuf> {
    let agent = build_vsix_http_agent(allow_test_urls);
    fetch_and_verify_vsix_with_agent(pin, cache_dir, allow_test_urls, &agent)
}

/// Same as [`fetch_and_verify_vsix`], reusing a caller-supplied [`ureq::Agent`] to share
/// TCP/TLS connections across a batch of downloads.
///
/// # Errors
///
/// Same as [`fetch_and_verify_vsix`].
pub fn fetch_and_verify_vsix_with_agent(
    pin: &LockPinEntry,
    cache_dir: &Path,
    allow_test_urls: bool,
    agent: &ureq::Agent,
) -> VspResult<PathBuf> {
    let ext_id = ExtensionId::try_new(&pin.id)
        .map_err(|_| VspError::SafetyRefusal(format!("vsix: invalid extension id '{}'", pin.id)))?;
    let expected = Sha256Hex::parse_normalized(&pin.sha256).map_err(|_| {
        VspError::SafetyRefusal(format!(
            "vsix: invalid expected sha256 for '{}': '{}'",
            pin.id, pin.sha256
        ))
    })?;
    let download_url = parse_download_url(&pin.vsix_url, allow_test_urls)?;

    ensure_private_cache_dir(cache_dir)?;

    let final_cache_path = cache_dir.join(format!("{ext_id}-{expected}.vsix"));

    // Direct streaming cache-hit SHA-256 verification on the open read-only file handle
    // (avoids staging copy + fsync + rename back over itself on cache hits).
    if let Ok(sym_meta) = fs::symlink_metadata(&final_cache_path) {
        if sym_meta.file_type().is_file() {
            let verify_res = File::open(&final_cache_path).and_then(|mut src| {
                if !src.metadata()?.is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cache entry is not a regular file",
                    ));
                }
                hash_reader_sha256(&mut src, MAX_VSIX_BYTES)
            });
            match verify_res {
                Ok(actual) if actual == expected => {
                    return Ok(final_cache_path);
                }
                _ => {
                    let _ = fs::remove_file(&final_cache_path);
                }
            }
        }
    }

    // Stream download into a private 0600 staging file while validating every redirect hop.
    let stage = make_staging_path(cache_dir, "dl");
    let download_result = stream_verified_download(
        agent,
        download_url,
        &expected,
        &stage,
        allow_test_urls,
        &pin.id,
    );
    if let Err(err) = download_result {
        let _ = fs::remove_file(&stage);
        return Err(err);
    }

    if final_cache_path.is_symlink() || final_cache_path.is_dir() {
        let _ = fs::remove_file(&stage);
        return Err(VspError::SafetyRefusal(format!(
            "vsix: refusing to overwrite non-regular cache target: {}",
            final_cache_path.display()
        )));
    }

    if let Err(err) = fs::rename(&stage, &final_cache_path) {
        let _ = fs::remove_file(&stage);
        return Err(VspError::Operational(format!(
            "vsix: failed to publish verified VSIX for '{}' into {}: {err}",
            pin.id,
            final_cache_path.display()
        )));
    }

    Ok(final_cache_path)
}

fn ensure_private_cache_dir(cache_dir: &Path) -> VspResult<()> {
    if cache_dir.is_symlink() {
        return Err(VspError::SafetyRefusal(format!(
            "vsix: refusing to use symlink cache directory: {}",
            cache_dir.display()
        )));
    }
    fs::create_dir_all(cache_dir).map_err(|err| {
        VspError::Operational(format!(
            "vsix: failed to create cache dir {}: {err}",
            cache_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(cache_dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn stream_verified_download(
    agent: &ureq::Agent,
    initial_url: VsixDownloadUrl,
    expected_sha256: &Sha256Hex,
    stage_path: &Path,
    allow_test_urls: bool,
    ext_id: &str,
) -> VspResult<()> {
    let (actual, final_url) =
        download_to_stage_file(agent, initial_url, stage_path, allow_test_urls, ext_id)?;
    if actual != *expected_sha256 {
        let safe_url = redact_url_userinfo(final_url.as_str());
        return Err(VspError::SafetyRefusal(format!(
            "vsix: sha256 mismatch for '{ext_id}' (expected {expected_sha256}, got {actual}, url {safe_url})"
        )));
    }
    Ok(())
}

/// Downloads `initial_url` (validating every redirect hop) into `stage_path` (mode `0600`)
/// and returns `(sha256_hex, final_url)`.
fn download_to_stage_file(
    agent: &ureq::Agent,
    initial_url: VsixDownloadUrl,
    stage_path: &Path,
    allow_test_urls: bool,
    ext_id: &str,
) -> VspResult<(Sha256Hex, VsixDownloadUrl)> {
    if allow_test_urls {
        if let Some(file_path) = initial_url.file_path_str() {
            let mut src = File::open(file_path).map_err(|err| {
                VspError::Operational(format!(
                    "vsix: failed to open file:// fixture '{file_path}' for '{ext_id}': {err}"
                ))
            })?;
            let mut dst = create_private_file(stage_path).map_err(|err| {
                VspError::Operational(format!(
                    "vsix: failed to create staging file {}: {err}",
                    stage_path.display()
                ))
            })?;
            let actual = copy_and_sha256(&mut src, &mut dst, MAX_VSIX_BYTES).map_err(|err| {
                VspError::Operational(format!("vsix: stream error for '{ext_id}': {err}"))
            })?;
            dst.sync_all().map_err(|err| {
                VspError::Operational(format!("vsix: sync error for '{ext_id}': {err}"))
            })?;
            return Ok((actual, initial_url));
        }
    }

    fetch_vsix_following_validated_redirects(
        agent,
        initial_url,
        allow_test_urls,
        ext_id,
        |reader| {
            let mut dst = create_private_file(stage_path).map_err(|err| {
                VspError::Operational(format!(
                    "vsix: failed to create staging file {}: {err}",
                    stage_path.display()
                ))
            })?;
            let actual = copy_and_sha256(reader, &mut dst, MAX_VSIX_BYTES).map_err(|err| {
                VspError::Operational(format!("vsix: stream read failed for '{ext_id}': {err}"))
            })?;
            dst.sync_all().map_err(|err| {
                VspError::Operational(format!("vsix: failed syncing staging file: {err}"))
            })?;
            Ok(actual)
        },
    )
}

/// Fetches a validated [`VsixDownloadUrl`], following up to [`MAX_REDIRECT_HOPS`] 3xx redirects
/// while keeping each hop on a parsed [`url::Url`] and re-validating every hop against the
/// strict Marketplace allowlist (never permitting redirects to `file://`).
fn fetch_vsix_following_validated_redirects<T, F>(
    agent: &ureq::Agent,
    initial_url: VsixDownloadUrl,
    allow_test_urls: bool,
    ext_id: &str,
    mut handle_body: F,
) -> VspResult<(T, VsixDownloadUrl)>
where
    F: FnMut(&mut dyn Read) -> VspResult<T>,
{
    let mut current_url = initial_url;
    for hop in 0..=MAX_REDIRECT_HOPS {
        let resp = agent
            .get(current_url.as_url().as_str())
            .call()
            .map_err(|err| {
                let safe_url = redact_url_userinfo(current_url.as_str());
                VspError::Operational(format!(
                    "vsix: HTTP fetch failed for '{ext_id}' ({safe_url}): {err}"
                ))
            })?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECT_HOPS {
                return Err(VspError::SafetyRefusal(format!(
                    "vsix: exceeded {MAX_REDIRECT_HOPS} redirect hops for '{ext_id}'"
                )));
            }
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    VspError::SafetyRefusal(format!(
                        "vsix: redirect {status} missing Location header for '{ext_id}'"
                    ))
                })?;
            current_url =
                resolve_and_validate_redirect_hop(&current_url, loc, allow_test_urls, ext_id)?;
            continue;
        }
        if status != 200 {
            let safe_url = redact_url_userinfo(current_url.as_str());
            return Err(VspError::Operational(format!(
                "vsix: HTTP {status} downloading '{ext_id}' from {safe_url}"
            )));
        }

        let mut reader = resp.into_body().into_reader();
        let output = handle_body(&mut reader)?;
        return Ok((output, current_url));
    }

    Err(VspError::SafetyRefusal(format!(
        "vsix: redirect loop while downloading '{ext_id}'"
    )))
}

/// Resolves an HTTP `Location` header against the current parsed [`url::Url`] with
/// [`url::Url::join`] (RFC 3986 reference resolution), rejecting raw control characters,
/// whitespace, or backslashes before WHATWG normalization can alter them.
fn resolve_redirect_url(base: &url::Url, location: &str) -> VspResult<url::Url> {
    let reject = |detail: String| {
        let safe_loc = redact_url_userinfo(location);
        let safe_base = redact_url_userinfo(base.as_str());
        VspError::SafetyRefusal(format!(
            "vsix: cannot resolve redirect '{safe_loc}' against '{safe_base}': {detail}"
        ))
    };
    if location
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(reject(
            "rejected redirect location with whitespace, control character, or backslash"
                .to_string(),
        ));
    }
    base.join(location).map_err(|err| reject(err.to_string()))
}

/// Resolves a redirect hop on a parsed [`url::Url`] and re-validates it against the strict
/// Marketplace allowlist (refusing `file://` targets even when test URLs are enabled).
fn resolve_and_validate_redirect_hop(
    current: &VsixDownloadUrl,
    location: &str,
    allow_test_urls: bool,
    ext_id: &str,
) -> VspResult<VsixDownloadUrl> {
    let next_url = resolve_redirect_url(current.as_url(), location)?;
    let validated = parse_download_url(next_url.as_str(), allow_test_urls).map_err(|err| {
        let safe_next = redact_url_userinfo(next_url.as_str());
        VspError::SafetyRefusal(format!(
            "vsix: rejected redirect hop for '{ext_id}' -> {safe_next}: {err}"
        ))
    })?;
    if validated.is_file_scheme() {
        let safe_next = redact_url_userinfo(validated.as_str());
        return Err(VspError::SafetyRefusal(format!(
            "vsix: rejected redirect hop to file:// for '{ext_id}' -> {safe_next}"
        )));
    }
    Ok(validated)
}

/// Resolves and verifies a batch of extension IDs concurrently across at most
/// [`MAX_VSIX_WORKERS`] (`4`) bounded worker threads using a single shared [`ureq::Agent`].
///
/// - **Selective `--allow-unlocked`:** When `opts.allow_unlocked` (or env bypass) is `true`,
///   every Tier 1 pin that HAS a verified digest/URL for the host platform is STILL downloaded
///   and SHA-256 verified. Only `pending_refresh` / missing host-target / missing `pinRequired`
///   entries are relaxed (with a stderr warning and `unlocked_bypass = true`).
/// - **Tier 2 auditability:** Tier 2 entries without a verified version (`pending_refresh` or
///   `version == None`) emit a stderr `WARN` and are recorded in
///   [`ResolvedInstallTargets::tier2_unpinned`].
///
/// Preserves the exact input ordering of `ext_ids` in the returned [`ResolvedInstallTargets`].
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if the lockfile or pins manifest itself is
/// missing or invalid and `--allow-unlocked` is not enabled.
pub fn resolve_and_verify_batch(
    catalog: &WorkspaceCatalog,
    ext_ids: &[String],
    opts: &VsixVerifyOptions,
) -> VspResult<ResolvedInstallTargets> {
    let settings = RuntimeSettings::from_env();
    let bypass = settings.unlocked_bypass_active(opts.allow_unlocked);
    let pins_file_override = settings.pins_file_override.is_some();
    let (pin_index, pin_required, manifest_bypassed) =
        load_combined_pin_index_with_settings(catalog, opts.allow_unlocked, true, &settings)?;
    let mut unlocked_bypass = manifest_bypassed;

    let cache_dir = settings.effective_vsix_cache_dir(opts.cache_dir.as_deref());
    let allow_test = settings.allow_test_pin_urls;

    // Partition into jobs (verified hash-locked downloads), Tier 2 version pins, relaxed entries,
    // or fail-closed refusal slots.
    let mut slots: Vec<Option<WorkerOutcome>> = vec![None; ext_ids.len()];
    let mut jobs: VecDeque<(usize, LockPinEntry)> = VecDeque::new();
    let mut relaxed_ids: Vec<String> = Vec::new();
    let mut tier2_unpinned: Vec<String> = Vec::new();

    let host_platform = current_lock_platform();
    for (idx, id) in ext_ids.iter().enumerate() {
        let lc = ExtensionId::try_new(id)
            .map_or_else(|_| id.to_ascii_lowercase(), ExtensionId::into_inner);
        match pin_index.get(&lc) {
            // Hash-locked with a verified artifact: ALWAYS download & verify SHA-256,
            // even when `--allow-unlocked` is active!
            Some(pin) if pin.has_verified_artifact() => jobs.push_back((idx, pin.clone())),
            // Tier 1 without a verified digest (`pending_refresh`, or no target for this
            // platform and no universal target): fail closed unless `--allow-unlocked`
            // selectively relaxes this pending/missing-target entry.
            Some(pin) if pin.tier == Some(1) => {
                if bypass {
                    unlocked_bypass = true;
                    relaxed_ids.push(id.clone());
                    slots[idx] = Some(Ok(id.clone()));
                } else {
                    let kind = if pin.status_pending {
                        VsixFailureKind::Tier1PendingRefresh
                    } else {
                        VsixFailureKind::Tier1MissingHostTarget
                    };
                    let detail = if pin.status_pending {
                        format!(
                            "Tier 1 hash lock for '{id}' is pending_refresh (no verified VSIX digest yet)"
                        )
                    } else {
                        format!(
                            "Tier 1 hash lock for '{id}' has no verified VSIX digest for platform '{host_platform}'"
                        )
                    };
                    slots[idx] = Some(Err((detail, true, kind)));
                }
            }
            // Tier 2 with a recorded version: install exactly that version.
            Some(pin) if !pin.version.is_empty() => {
                slots[idx] = Some(if SemverVersion::parse(&pin.version).is_ok() {
                    Ok(format!("{id}@{}", pin.version))
                } else {
                    Err((
                        format!(
                            "version lock for '{id}' is not a valid semver version: '{}'",
                            pin.version
                        ),
                        true,
                        VsixFailureKind::InvalidVersion,
                    ))
                });
            }
            // Tier 2 without a verified version (`pending_refresh` / `version == None`):
            // warn loudly and record in `tier2_unpinned` for provenance & `vsp doctor`.
            Some(pin) if pin.tier == Some(2) => {
                tier2_unpinned.push(lc);
                slots[idx] = Some(Ok(id.clone()));
            }
            _ if pin_required => {
                if bypass {
                    unlocked_bypass = true;
                    relaxed_ids.push(id.clone());
                    slots[idx] = Some(Ok(id.clone()));
                } else {
                    slots[idx] = Some(Err((
                        format!("pinRequired=true but no VSIX pin exists for '{id}'"),
                        true,
                        VsixFailureKind::PinRequiredMissing,
                    )));
                }
            }
            _ => slots[idx] = Some(Ok(id.clone())),
        }
    }

    if !relaxed_ids.is_empty() {
        eprintln!(
            "vsix: WARNING: --allow-unlocked relaxed {} unverified/missing lock entry(ies) (pinned SHA-256 digests are still enforced): {}",
            relaxed_ids.len(),
            relaxed_ids.join(", ")
        );
    }

    tier2_unpinned.sort();
    tier2_unpinned.dedup();
    if !tier2_unpinned.is_empty() {
        eprintln!(
            "vsix: WARN: {} Tier 2 extension(s) have no verified version pin (pending_refresh) and will install unpinned: {}",
            tier2_unpinned.len(),
            tier2_unpinned.join(", ")
        );
    }

    // Fail-fast before spawning network downloads: if any pre-download lock check already
    // failed closed with a safety refusal (e.g., pending_refresh Tier 1 pin, missing host
    // platform target, or invalid semver), do not download other VSIXs over the network only
    // to discard them on exit 5.
    let has_pre_download_safety_refusal = slots
        .iter()
        .any(|slot| matches!(slot, Some(Err((_, true, _)))));

    if !jobs.is_empty() && !has_pre_download_safety_refusal {
        let worker_count = jobs.len().min(MAX_VSIX_WORKERS);
        let queue = Mutex::new(jobs);
        let results: Mutex<Vec<(usize, WorkerOutcome)>> = Mutex::new(Vec::new());
        // Build ONE shared HTTP agent so all worker threads reuse TCP/TLS sessions.
        let agent = build_vsix_http_agent(allow_test);

        // A poisoned lock means that another worker panicked. The queue and the result list
        // are still valid, so the other workers continue. A job without a result is
        // reported as a failure below: a worker panic never installs an extension.
        thread::scope(|scope| {
            let workers: Vec<_> = (0..worker_count)
                .map(|_| {
                    let agent_ref = &agent;
                    let cache_ref = &cache_dir;
                    let queue_ref = &queue;
                    let results_ref = &results;
                    scope.spawn(move || loop {
                        let next = queue_ref
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .pop_front();
                        let Some((idx, pin)) = next else {
                            break;
                        };
                        let outcome = fetch_and_verify_vsix_with_agent(
                            &pin, cache_ref, allow_test, agent_ref,
                        )
                        .map(|path| path.display().to_string())
                        .map_err(|err| {
                            let is_safety = matches!(err, VspError::SafetyRefusal(_));
                            let kind = if is_safety {
                                VsixFailureKind::VerificationRefusal
                            } else {
                                VsixFailureKind::Operational
                            };
                            (err.to_string(), is_safety, kind)
                        });
                        results_ref
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((idx, outcome));
                    })
                })
                .collect();
            // An explicit join keeps a worker panic out of this thread.
            for worker in workers {
                let _ = worker.join();
            }
        });

        for (idx, outcome) in results.into_inner().unwrap_or_else(PoisonError::into_inner) {
            if let Some(slot) = slots.get_mut(idx) {
                *slot = Some(outcome);
            }
        }
    }

    let mut targets = Vec::new();
    let mut failures = Vec::new();
    for (idx, id) in ext_ids.iter().enumerate() {
        match slots[idx].take() {
            Some(Ok(arg)) => targets.push((id.clone(), arg)),
            Some(Err((msg, is_safety, kind))) => failures.push(VsixFailure {
                id: id.clone(),
                message: msg,
                is_safety_refusal: is_safety,
                kind,
            }),
            None if has_pre_download_safety_refusal => {
                // Intentionally skipped downloading because batch already failed closed.
            }
            None => failures.push(VsixFailure {
                id: id.clone(),
                message: "internal VSIX worker missing result".to_string(),
                is_safety_refusal: false,
                kind: VsixFailureKind::Operational,
            }),
        }
    }

    Ok(ResolvedInstallTargets {
        targets,
        failures,
        unlocked_bypass,
        pins_file_override,
        tier2_unpinned,
    })
}

/// Computes planned `--repair-pins` items by comparing currently installed extension versions
/// against pinned versions in the lock index.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] if pins metadata is missing/invalid and unlocked bypass
/// is not enabled.
pub fn compute_pin_repairs(
    catalog: &WorkspaceCatalog,
    installed: &[InstalledExtension],
    allow_unlocked: bool,
) -> VspResult<Vec<PinRepairItem>> {
    let settings = RuntimeSettings::from_env();
    let (pin_index, _, _) =
        load_combined_pin_index_with_settings(catalog, allow_unlocked, false, &settings)?;
    let mut repairs = Vec::new();

    for ext in installed {
        let Some(inst_ver) = &ext.version else {
            continue;
        };
        let lc = ExtensionId::try_new(&ext.id)
            .map_or_else(|_| ext.id.to_ascii_lowercase(), ExtensionId::into_inner);
        let Some(pin) = pin_index.get(&lc) else {
            continue;
        };
        // A repair needs a verified artifact. Pending and version-only entries have none.
        if !pin.has_verified_artifact() || pin.version.is_empty() || pin.version == *inst_ver {
            continue;
        }
        let is_downgrade = is_semver_downgrade(inst_ver, &pin.version);
        repairs.push(PinRepairItem {
            id: lc,
            installed_version: inst_ver.clone(),
            pinned_version: pin.version.clone(),
            is_downgrade,
            pin: pin.clone(),
        });
    }
    repairs.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(repairs)
}

/// Enforces confirmation before executing `--repair-pins` downgrades.
///
/// Previews every downgrade on stderr. When `assume_yes` is `false`:
/// - In a non-TTY stdin, fails closed with [`VspError::SafetyRefusal`] (exit `5`).
/// - In an interactive TTY, prompts `[y/N]` and refuses with exit `5` unless answered `y`/`yes`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) when downgrades are not confirmed.
pub fn confirm_pin_downgrades(repairs: &[PinRepairItem], assume_yes: bool) -> VspResult<()> {
    let stdin = io::stdin();
    let stdin_is_tty = stdin.is_terminal();
    confirm_pin_downgrades_with_io(
        repairs,
        assume_yes,
        stdin_is_tty,
        &mut stdin.lock(),
        &mut io::stderr(),
    )
}

/// [`confirm_pin_downgrades`] with explicit input and output streams.
///
/// The caller states whether standard input is a terminal (`stdin_is_tty`) and supplies the
/// answer `reader` and the message writer `err_writer`. The function never touches the
/// process standard streams, so a unit test cannot block on an interactive terminal: with
/// `stdin_is_tty = false` the `reader` is never read.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) when a downgrade is not confirmed: no
/// `assume_yes` and no terminal, an answer other than `y`/`yes`, or an unreadable answer.
pub fn confirm_pin_downgrades_with_io(
    repairs: &[PinRepairItem],
    assume_yes: bool,
    stdin_is_tty: bool,
    reader: &mut dyn io::BufRead,
    err_writer: &mut dyn Write,
) -> VspResult<()> {
    let downgrades: Vec<&PinRepairItem> = repairs.iter().filter(|r| r.is_downgrade).collect();
    if downgrades.is_empty() {
        return Ok(());
    }

    // Messages are best-effort: a closed stderr must not change the decision.
    let _ = writeln!(err_writer, "--repair-pins downgrade preview:");
    for item in &downgrades {
        let _ = writeln!(
            err_writer,
            "  downgrade {}: {} -> {}",
            item.id, item.installed_version, item.pinned_version
        );
    }

    if assume_yes {
        return Ok(());
    }

    if !stdin_is_tty {
        return Err(VspError::SafetyRefusal(
            "--repair-pins would downgrade pinned extension(s) in non-interactive mode; re-run with --yes to confirm".to_string(),
        ));
    }

    let _ = write!(err_writer, "Proceed with pin downgrade(s)? [y/N]: ");
    let _ = err_writer.flush();
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|err| {
        VspError::SafetyRefusal(format!("failed reading downgrade confirmation: {err}"))
    })?;
    let ans = line.trim().to_ascii_lowercase();
    if ans == "y" || ans == "yes" {
        Ok(())
    } else {
        Err(VspError::SafetyRefusal(
            "aborted --repair-pins downgrade by user".to_string(),
        ))
    }
}

/// Stages and SHA-256 verifies all VSIX packages required for `repairs` BEFORE any replacement
/// call to `code`, reusing one shared [`ureq::Agent`].
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] or [`VspError::Operational`] if any staged VSIX fails
/// download or SHA-256 verification.
pub fn stage_pin_repairs(
    repairs: &[PinRepairItem],
    cache_dir: &Path,
) -> VspResult<Vec<(PinRepairItem, PathBuf)>> {
    let allow_test = RuntimeSettings::from_env().allow_test_pin_urls;
    let agent = build_vsix_http_agent(allow_test);
    let mut staged = Vec::with_capacity(repairs.len());
    for item in repairs {
        let path = fetch_and_verify_vsix_with_agent(&item.pin, cache_dir, allow_test, &agent)?;
        staged.push((item.clone(), path));
    }
    Ok(staged)
}

/// Returns `true` if `target_ver` is strictly older than `installed_ver` by semver comparison.
///
/// When either version is not valid semver, the order is unknown. The function then returns
/// `true`, so [`confirm_pin_downgrades`] asks for confirmation instead of skipping it.
#[must_use]
pub fn is_semver_downgrade(installed_ver: &str, target_ver: &str) -> bool {
    match (
        SemverVersion::parse(installed_ver.trim_start_matches('v')),
        SemverVersion::parse(target_ver.trim_start_matches('v')),
    ) {
        (Ok(inst), Ok(target)) => target < inst,
        _ => true,
    }
}

/// Returns `true` when each ID in `managed_ids` has a hash-locked entry with a verified
/// artifact and its installed version equals the locked version.
///
/// `vsp sync --repair-pins` uses this to decide whether a recorded unlocked bypass (or
/// `ARTAGON_VSCODE_PINS_FILE` override) is cleared: only a full re-verification of the managed
/// set clears it.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] if the lock metadata is missing or invalid.
pub fn managed_extensions_fully_pinned(
    catalog: &WorkspaceCatalog,
    installed: &[InstalledExtension],
    managed_ids: &[String],
) -> VspResult<bool> {
    let settings = RuntimeSettings::from_env();
    let (pin_index, _, bypassed) =
        load_combined_pin_index_with_settings(catalog, false, false, &settings)?;
    if bypassed {
        return Ok(false);
    }
    for id in managed_ids {
        let lc = ExtensionId::try_new(id)
            .map_or_else(|_| id.to_ascii_lowercase(), ExtensionId::into_inner);
        let Some(pin) = pin_index.get(&lc) else {
            return Ok(false);
        };
        if !pin.has_verified_artifact() || pin.version.is_empty() {
            return Ok(false);
        }
        let matches_lock = installed.iter().any(|ext| {
            ext.id.eq_ignore_ascii_case(&lc) && ext.version.as_deref() == Some(&pin.version)
        });
        if !matches_lock {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Validates basic Marketplace extension ID syntax (`^[a-z0-9][a-z0-9._-]*\.[a-z0-9][a-z0-9._-]*$`
/// with no `..`).
#[must_use]
pub fn is_valid_extension_id_syntax(id: &str) -> bool {
    ExtensionId::try_new(id).is_ok()
}

/// Queries the Marketplace API for all returned version entries (universal and per-platform)
/// of `ext_id`, reusing a caller-supplied [`ureq::Agent`].
///
/// # Errors
///
/// Returns [`VspError::IncompleteObservation`] (exit `7`) if the Marketplace API cannot be
/// reached or returns a malformed response.
pub fn query_marketplace_extension_versions(
    agent: &ureq::Agent,
    ext_id: &str,
    api_url: &str,
) -> VspResult<Vec<MarketplaceVersionInfo>> {
    let request = ExtensionQueryRequest::for_vsix_versions(ext_id);
    let context = format!("'{ext_id}'");
    let response = post_extension_query(agent, api_url, &request, &context)?;
    let versions = response.first_extension_versions(ext_id)?;

    let mut out = Vec::with_capacity(versions.len());
    for ver in versions {
        let Some(version) = ver.trimmed_version() else {
            continue;
        };
        out.push(MarketplaceVersionInfo {
            version: version.to_string(),
            target_platform: ver.trimmed_target_platform().map(ToString::to_string),
            vsix_url: ver.vsix_package_url().map(ToString::to_string),
            is_prerelease: ver.is_prerelease(),
        });
    }
    Ok(out)
}

/// Version metadata together with optional VSIX package and signature archive URLs returned by
/// [`query_marketplace_extension_version_assets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceVersionAssets {
    /// Extension version string.
    pub version: String,
    /// Optional Marketplace target platform (`darwin-arm64`, `universal`, etc.).
    pub target_platform: Option<String>,
    /// Optional `VSIXPackage` download URL.
    pub vsix_url: Option<String>,
    /// Optional `VsixSignature` (`.sigzip`) download URL for `vsce-sign` verification.
    pub signature_url: Option<String>,
    /// Whether Marketplace marked this version as pre-release.
    pub is_prerelease: bool,
}

/// Queries the Marketplace API for version entries including both `VSIXPackage` and
/// `VsixSignature` asset URLs, reusing a caller-supplied [`ureq::Agent`].
///
/// # Errors
///
/// Returns [`VspError::IncompleteObservation`] (exit `7`) if the Marketplace API cannot be
/// reached or returns a malformed response.
pub fn query_marketplace_extension_version_assets(
    agent: &ureq::Agent,
    ext_id: &str,
    api_url: &str,
) -> VspResult<Vec<MarketplaceVersionAssets>> {
    let mut request = ExtensionQueryRequest::for_vsix_versions(ext_id);
    request
        .asset_types
        .push(crate::marketplace::ASSET_TYPE_VSIX_SIGNATURE.to_string());
    let context = format!("'{ext_id}'");
    let response = post_extension_query(agent, api_url, &request, &context)?;
    let versions = response.first_extension_versions(ext_id)?;

    let mut out = Vec::with_capacity(versions.len());
    for ver in versions {
        let Some(version) = ver.trimmed_version() else {
            continue;
        };
        out.push(MarketplaceVersionAssets {
            version: version.to_string(),
            target_platform: ver.trimmed_target_platform().map(ToString::to_string),
            vsix_url: ver.vsix_package_url().map(ToString::to_string),
            signature_url: ver.vsix_signature_url().map(ToString::to_string),
            is_prerelease: ver.is_prerelease(),
        });
    }
    Ok(out)
}

/// Fetches a single extension's latest stable universal VSIX metadata from the Marketplace API.
///
/// # Errors
///
/// Returns [`VspError::IncompleteObservation`] (exit `7`) if the Marketplace API cannot be
/// reached or returns a malformed response.
pub fn query_marketplace_universal_pin(ext_id: &str, api_url: &str) -> VspResult<ExtensionPin> {
    let agent = build_marketplace_http_agent();
    query_marketplace_universal_pin_with_agent(&agent, ext_id, api_url)
}

/// Same as [`query_marketplace_universal_pin`], reusing a shared [`ureq::Agent`].
///
/// # Errors
///
/// Same as [`query_marketplace_universal_pin`].
pub fn query_marketplace_universal_pin_with_agent(
    agent: &ureq::Agent,
    ext_id: &str,
    api_url: &str,
) -> VspResult<ExtensionPin> {
    let versions = query_marketplace_extension_versions(agent, ext_id, api_url)?;
    let allow_test = RuntimeSettings::from_env().allow_test_pin_urls;

    for ver in versions {
        let is_universal = ver
            .target_platform
            .as_deref()
            .is_none_or(|tp| tp.eq_ignore_ascii_case("universal"));
        if ver.is_prerelease || !is_universal {
            continue;
        }
        if let Some(vsix_url) = ver.vsix_url {
            let pin_url = PinVsixUrl::parse(&vsix_url, allow_test)
                .map_err(|err| VspError::SafetyRefusal(format!("vsix: {err}")))?;
            let version = SemverVersion::parse(&ver.version).map_err(|err| {
                VspError::IncompleteObservation(format!(
                    "Marketplace returned invalid semver for '{ext_id}': {err}"
                ))
            })?;
            return Ok(ExtensionPin {
                sha256: None,
                version,
                vsix_url: Some(pin_url),
                verified_at: None,
            });
        }
    }

    Err(VspError::IncompleteObservation(format!(
        "no stable universal VSIX version found on Marketplace for '{ext_id}'"
    )))
}

/// Streams a VSIX URL, validates every redirect hop, computes its SHA-256 hex digest, and
/// optionally warms the XDG VSIX cache when `cache_dir` is `Some`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] on URL/redirect policy rejection or [`VspError::Operational`]
/// on download/cache error.
pub fn download_and_cache_vsix_with_agent(
    agent: &ureq::Agent,
    url: &str,
    ext_id: &str,
    cache_dir: Option<&Path>,
    allow_test: bool,
) -> VspResult<String> {
    let initial_url = parse_download_url(url, allow_test)?;

    if let Some(dir) = cache_dir {
        let ext_id_norm = ExtensionId::try_new(ext_id).map_err(|_| {
            VspError::SafetyRefusal(format!("vsix: invalid extension id '{ext_id}'"))
        })?;
        ensure_private_cache_dir(dir)?;
        let stage = make_staging_path(dir, "refresh");
        let res = download_to_stage_file(agent, initial_url, &stage, allow_test, ext_id);
        let (digest, _) = match res {
            Ok(pair) => pair,
            Err(err) => {
                let _ = fs::remove_file(&stage);
                return Err(err);
            }
        };
        let final_cache_path = dir.join(format!("{ext_id_norm}-{digest}.vsix"));
        if final_cache_path.is_symlink() || final_cache_path.is_dir() {
            let _ = fs::remove_file(&stage);
            return Err(VspError::SafetyRefusal(format!(
                "vsix: refusing to overwrite non-regular cache target: {}",
                final_cache_path.display()
            )));
        }
        if let Err(err) = fs::rename(&stage, &final_cache_path) {
            let _ = fs::remove_file(&stage);
            return Err(VspError::Operational(format!(
                "vsix: failed to warm cache for '{ext_id}' at {}: {err}",
                final_cache_path.display()
            )));
        }
        return Ok(digest.into_inner());
    }

    // Dry-run / hash-only path: zero filesystem writes.
    if allow_test {
        if let Some(file_path) = initial_url.file_path_str() {
            let mut src = File::open(file_path).map_err(|err| {
                VspError::Operational(format!(
                    "vsix: failed to open file:// fixture '{file_path}' for '{ext_id}': {err}"
                ))
            })?;
            return hash_reader_sha256(&mut src, MAX_VSIX_BYTES)
                .map(Sha256Hex::into_inner)
                .map_err(|err| {
                    VspError::Operational(format!("vsix: failed hashing '{ext_id}': {err}"))
                });
        }
    }

    let (digest, _) = fetch_vsix_following_validated_redirects(
        agent,
        initial_url,
        allow_test,
        ext_id,
        |reader| {
            hash_reader_sha256(reader, MAX_VSIX_BYTES).map_err(|err| {
                VspError::Operational(format!("vsix: failed hashing '{ext_id}': {err}"))
            })
        },
    )?;
    Ok(digest.into_inner())
}

/// Streams a VSIX URL, validates redirects, and returns its SHA-256 hex digest.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] on URL/redirect policy rejection or [`VspError::Operational`]
/// on download error.
pub fn download_and_hash_vsix_url(url: &str, ext_id: &str) -> VspResult<String> {
    let allow_test = RuntimeSettings::from_env().allow_test_pin_urls;
    let agent = build_vsix_http_agent(allow_test);
    download_and_cache_vsix_with_agent(&agent, url, ext_id, None, allow_test)
}

fn make_staging_path(cache_dir: &Path, tag: &str) -> PathBuf {
    let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    cache_dir.join(format!(".vsix-{tag}.{pid}.{seq}.tmp"))
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn hash_reader_sha256<R: Read + ?Sized>(reader: &mut R, max_bytes: u64) -> io::Result<Sha256Hex> {
    let mut hasher = Sha256::new();
    // Heap buffer: several worker threads run this function concurrently.
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("VSIX exceeded maximum size limit ({max_bytes} bytes)"),
            ));
        }
        hasher.update(&buf[..n]);
    }

    Sha256Hex::try_new(format_sha256_hex(hasher.finalize()))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn copy_and_sha256<R: Read + ?Sized, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_bytes: u64,
) -> io::Result<Sha256Hex> {
    let mut hasher = Sha256::new();
    // A heap buffer: several worker threads run this function, each on its own stack.
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("VSIX exceeded maximum size limit ({max_bytes} bytes)"),
            ));
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }

    Sha256Hex::try_new(format_sha256_hex(hasher.finalize()))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn format_sha256_hex(digest: impl AsRef<[u8]>) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Maximum size (`16 MiB`) permitted when extracting `extension/package.json` or a `.sigzip`
/// signature archive during VSIX admission checks.
pub const MAX_VSIX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum ZIP entry count permitted inside a single VSIX archive during bounded manifest
/// inspection (guards against zip-bomb entry floods).
pub const MAX_VSIX_ZIP_ENTRIES: usize = 16_384;

/// Minimum recommended `extensions.autoUpdateDelay` cooldown in hours (VS Code `1.151` policy).
pub const MIN_AUTO_UPDATE_DELAY_HOURS: u64 = 24;

/// Publishers exempted by VS Code from `extensions.autoUpdateDelay` cooldown enforcement.
pub const EXEMPT_AUTO_UPDATE_PUBLISHERS: &[&str] = &[
    "github",
    "microsoft",
    "ms-azuretools",
    "ms-dotnettools",
    "ms-python",
    "ms-toolsai",
    "ms-vscode",
    "vscode",
];

/// Security-relevant manifest facts extracted from a pinned extension VSIX (`extension/package.json`
/// plus ZIP entry scan for bundled native binaries).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ManifestFacts {
    /// Sorted deduplicated `activationEvents` entries from `package.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activation_events: Vec<String>,
    /// Optional `browser` entry point declared in `package.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// Sorted lowercase `extensionDependencies` declared in `package.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extension_dependencies: Vec<String>,
    /// Sorted lowercase `extensionPack` members declared in `package.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extension_pack: Vec<String>,
    /// Optional SPDX/upstream `license` field from `package.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Optional `main` entry point declared in `package.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    /// Sorted archive paths of bundled native binaries (`.node`, `.so`, `.dylib`, `.dll`, `.exe`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_binaries: Vec<String>,
}

impl ManifestFacts {
    /// Returns `true` when the extension declares the eager `*` startup activation event.
    #[must_use]
    pub fn has_startup_activation(&self) -> bool {
        self.activation_events.iter().any(|ev| ev.trim() == "*")
    }
}

/// Structured diff between two [`ManifestFacts`] snapshots during a pin bump review.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManifestDiff {
    /// Newly added `activationEvents` entries.
    pub added_activation_events: Vec<String>,
    /// Newly added `extensionDependencies` entries (refused unless explicitly accepted).
    pub added_dependencies: Vec<String>,
    /// Newly added bundled native binary paths.
    pub added_native_binaries: Vec<String>,
    /// Newly added `extensionPack` members (refused unless explicitly accepted).
    pub added_pack_members: Vec<String>,
    /// Whether the `browser` entry point changed.
    pub browser_changed: bool,
    /// Whether the `main` entry point changed.
    pub main_changed: bool,
    /// Removed `activationEvents` entries.
    pub removed_activation_events: Vec<String>,
    /// Removed `extensionDependencies` entries.
    pub removed_dependencies: Vec<String>,
    /// Removed bundled native binary paths.
    pub removed_native_binaries: Vec<String>,
    /// Removed `extensionPack` members.
    pub removed_pack_members: Vec<String>,
}

impl ManifestDiff {
    /// Returns `true` when the new VSIX adds one or more `extensionDependencies` or
    /// `extensionPack` members requiring explicit maintainer acceptance.
    #[must_use]
    pub fn has_unaccepted_additions(&self) -> bool {
        !self.added_dependencies.is_empty() || !self.added_pack_members.is_empty()
    }

    /// Returns `true` when no tracked manifest field changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added_activation_events.is_empty()
            && self.added_dependencies.is_empty()
            && self.added_native_binaries.is_empty()
            && self.added_pack_members.is_empty()
            && !self.browser_changed
            && !self.main_changed
            && self.removed_activation_events.is_empty()
            && self.removed_dependencies.is_empty()
            && self.removed_native_binaries.is_empty()
            && self.removed_pack_members.is_empty()
    }
}

fn run_bounded_unzip_stdout(
    args: &[&std::ffi::OsStr],
    max_bytes: u64,
    context: &str,
) -> VspResult<Vec<u8>> {
    let mut child = Command::new("unzip")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            VspError::Operational(format!("vsix: failed to invoke unzip ({context}): {err}"))
        })?;

    let mut stdout_reader = child.stdout.take().ok_or_else(|| {
        VspError::Operational(format!("vsix: failed to capture unzip stdout ({context})"))
    })?;
    let mut stderr_reader = child.stderr.take();

    let mut buf = Vec::new();
    stdout_reader
        .by_ref()
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|err| {
            let _ = child.kill();
            let _ = child.wait();
            VspError::Operational(format!(
                "vsix: failed to read unzip output ({context}): {err}"
            ))
        })?;
    if buf.len() as u64 > max_bytes {
        let _ = child.kill();
        let _ = child.wait();
        return Err(VspError::SafetyRefusal(format!(
            "vsix: unzip output ({context}) exceeds maximum permitted size ({max_bytes} bytes)"
        )));
    }
    drop(stdout_reader);

    let mut err_buf = Vec::new();
    if let Some(sr) = stderr_reader.take() {
        let _ = sr.take(64 * 1024).read_to_end(&mut err_buf);
    }
    let status = child.wait().map_err(|err| {
        VspError::Operational(format!("vsix: failed waiting on unzip ({context}): {err}"))
    })?;
    if !status.success() {
        return Err(VspError::Operational(format!(
            "vsix: unzip failed ({context}): {}",
            String::from_utf8_lossy(&err_buf).trim()
        )));
    }
    Ok(buf)
}

/// Extracts bounded [`ManifestFacts`] from an on-disk VSIX archive using `unzip`.
///
/// Streams `unzip` stdout through a hard [`MAX_VSIX_MANIFEST_BYTES`] cap (terminating `unzip`
/// immediately if exceeded), enforces archive entry bounds ([`MAX_VSIX_ZIP_ENTRIES`]), and
/// rejects path-traversal (`..`) or absolute archive paths with [`VspError::SafetyRefusal`]
/// (exit `5`).
///
/// # Errors
///
/// - [`VspError::SafetyRefusal`] (exit `5`): archive contains traversal/absolute entry paths,
///   exceeds entry count limits, or `extension/package.json` exceeds [`MAX_VSIX_MANIFEST_BYTES`].
/// - [`VspError::Operational`] (exit `1`): `unzip` fails or `extension/package.json` is missing
///   or malformed JSON.
pub fn extract_vsix_manifest_facts(vsix_path: &Path) -> VspResult<ManifestFacts> {
    let list_bytes = run_bounded_unzip_stdout(
        &[std::ffi::OsStr::new("-Z1"), vsix_path.as_os_str()],
        MAX_VSIX_MANIFEST_BYTES,
        &format!("list {}", vsix_path.display()),
    )?;
    let listing = String::from_utf8_lossy(&list_bytes);
    let zip_entries: Vec<String> = listing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();

    // Enforce entry-count and path-traversal guards BEFORE extracting any file from the archive.
    if zip_entries.len() > MAX_VSIX_ZIP_ENTRIES {
        return Err(VspError::SafetyRefusal(format!(
            "vsix: archive exceeds maximum permitted entry count ({} > {MAX_VSIX_ZIP_ENTRIES})",
            zip_entries.len()
        )));
    }
    for entry in &zip_entries {
        validate_safe_vsix_entry_path(entry)?;
    }

    let pkg_bytes = run_bounded_unzip_stdout(
        &[
            std::ffi::OsStr::new("-p"),
            vsix_path.as_os_str(),
            std::ffi::OsStr::new("extension/package.json"),
        ],
        MAX_VSIX_MANIFEST_BYTES,
        &format!(
            "extract extension/package.json from {}",
            vsix_path.display()
        ),
    )?;
    extract_vsix_manifest_facts_from_bytes(&pkg_bytes, &zip_entries)
}

/// Validates ZIP entry paths and parses `extension/package.json` bytes into [`ManifestFacts`].
///
/// # Errors
///
/// - [`VspError::SafetyRefusal`] (exit `5`): entry count exceeds [`MAX_VSIX_ZIP_ENTRIES`], any
///   entry uses `..` traversal, leading `/` or `\`, or NUL bytes, or `package_json_bytes` exceeds
///   [`MAX_VSIX_MANIFEST_BYTES`].
/// - [`VspError::Operational`] (exit `1`): `package_json_bytes` is not valid JSON object syntax.
pub fn extract_vsix_manifest_facts_from_bytes(
    package_json_bytes: &[u8],
    zip_entries: &[String],
) -> VspResult<ManifestFacts> {
    if zip_entries.len() > MAX_VSIX_ZIP_ENTRIES {
        return Err(VspError::SafetyRefusal(format!(
            "vsix: archive exceeds maximum permitted entry count ({} > {MAX_VSIX_ZIP_ENTRIES})",
            zip_entries.len()
        )));
    }
    if package_json_bytes.len() as u64 > MAX_VSIX_MANIFEST_BYTES {
        return Err(VspError::SafetyRefusal(format!(
            "vsix: extension/package.json exceeds maximum permitted size ({} > {MAX_VSIX_MANIFEST_BYTES} bytes)",
            package_json_bytes.len()
        )));
    }

    let mut native_binaries = BTreeSet::new();
    for entry in zip_entries {
        validate_safe_vsix_entry_path(entry)?;
        if is_native_binary_entry(entry) {
            native_binaries.insert(entry.clone());
        }
    }

    let doc: Value = serde_json::from_slice(package_json_bytes).map_err(|err| {
        VspError::Operational(format!("vsix: invalid extension/package.json JSON: {err}"))
    })?;
    let Some(obj) = doc.as_object() else {
        return Err(VspError::Operational(
            "vsix: extension/package.json root must be a JSON object".to_string(),
        ));
    };

    let collect_strings = |key: &str, lowercase: bool| -> Vec<String> {
        obj.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        if lowercase {
                            s.to_ascii_lowercase()
                        } else {
                            s.to_string()
                        }
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default()
    };

    let opt_str = |key: &str| -> Option<String> {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    Ok(ManifestFacts {
        activation_events: collect_strings("activationEvents", false),
        browser: opt_str("browser"),
        extension_dependencies: collect_strings("extensionDependencies", true),
        extension_pack: collect_strings("extensionPack", true),
        license: opt_str("license"),
        main: opt_str("main"),
        native_binaries: native_binaries.into_iter().collect(),
    })
}

fn validate_safe_vsix_entry_path(entry: &str) -> VspResult<()> {
    if entry.contains('\0')
        || entry.starts_with('/')
        || entry.starts_with('\\')
        || entry.contains('\\')
    {
        return Err(VspError::SafetyRefusal(format!(
            "vsix: unsafe archive entry path rejected: '{entry}'"
        )));
    }
    if entry.split('/').any(|seg| seg == "..") {
        return Err(VspError::SafetyRefusal(format!(
            "vsix: path traversal archive entry rejected: '{entry}'"
        )));
    }
    Ok(())
}

fn is_native_binary_entry(entry: &str) -> bool {
    if entry.ends_with('/') {
        return false;
    }
    let lower = entry.to_ascii_lowercase();
    lower.ends_with(".node")
        || lower.ends_with(".so")
        || lower.ends_with(".dylib")
        || lower.ends_with(".dll")
        || lower.ends_with(".exe")
        || lower.contains(".so.")
}

/// Computes the structured [`ManifestDiff`] between `previous` and `next` [`ManifestFacts`].
#[must_use]
pub fn compare_manifest_facts(previous: &ManifestFacts, next: &ManifestFacts) -> ManifestDiff {
    let diff_sets = |old: &[String], new: &[String]| -> (Vec<String>, Vec<String>) {
        let old_set: BTreeSet<&str> = old.iter().map(String::as_str).collect();
        let new_set: BTreeSet<&str> = new.iter().map(String::as_str).collect();
        let added = new_set
            .difference(&old_set)
            .map(|s| (*s).to_string())
            .collect();
        let removed = old_set
            .difference(&new_set)
            .map(|s| (*s).to_string())
            .collect();
        (added, removed)
    };

    let (added_dependencies, removed_dependencies) = diff_sets(
        &previous.extension_dependencies,
        &next.extension_dependencies,
    );
    let (added_pack_members, removed_pack_members) =
        diff_sets(&previous.extension_pack, &next.extension_pack);
    let (added_activation_events, removed_activation_events) =
        diff_sets(&previous.activation_events, &next.activation_events);
    let (added_native_binaries, removed_native_binaries) =
        diff_sets(&previous.native_binaries, &next.native_binaries);

    ManifestDiff {
        added_activation_events,
        added_dependencies,
        added_native_binaries,
        added_pack_members,
        browser_changed: previous.browser != next.browser,
        main_changed: previous.main != next.main,
        removed_activation_events,
        removed_dependencies,
        removed_native_binaries,
        removed_pack_members,
    }
}

/// Enforces manifest admission rules on a pin bump: refuses newly added `extensionDependencies`
/// or `extensionPack` members with [`VspError::SafetyRefusal`] (exit `5`) unless
/// `accept_changes` is `true`.
///
/// Returns `Ok(true)` when additions were present and explicitly accepted, or `Ok(false)` when
/// no new dependencies or pack members were added.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) naming every added dependency and pack member
/// when `accept_changes` is `false`.
pub fn enforce_manifest_admission(
    ext_id: &str,
    diff: &ManifestDiff,
    accept_changes: bool,
) -> VspResult<bool> {
    if !diff.has_unaccepted_additions() {
        return Ok(false);
    }
    if accept_changes {
        return Ok(true);
    }
    let mut parts = Vec::new();
    if !diff.added_dependencies.is_empty() {
        parts.push(format!(
            "added extensionDependencies=[{}]",
            diff.added_dependencies.join(", ")
        ));
    }
    if !diff.added_pack_members.is_empty() {
        parts.push(format!(
            "added extensionPack=[{}]",
            diff.added_pack_members.join(", ")
        ));
    }
    Err(VspError::SafetyRefusal(format!(
        "vsix: refusing pin bump for '{ext_id}' due to unaccepted manifest additions ({}); review the manifest diff and re-run with --accept-manifest-changes to accept",
        parts.join("; ")
    )))
}

/// Recorded cryptographic signature verification status for a pinned VSIX package.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SignatureStatus {
    /// Registry signature archive was cryptographically verified by `vsce-sign`.
    Verified,
    /// Signature verification failed (tampered package, invalid/revoked cert, or corrupt zip).
    Failed,
    /// Signature could not be verified (no verifier binary on host or no signature published).
    Unverified,
}

impl SignatureStatus {
    /// Returns the canonical kebab-case string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Unverified => "unverified",
        }
    }
}

/// Structured result of probing or running `vsce-sign` VSIX signature verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SignatureVerificationReport {
    /// Human-readable verification summary or unverified disclosure reason.
    pub detail: String,
    /// Raw exit code returned by `vsce-sign`, when executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_code: Option<i32>,
    /// Symbolic `Microsoft.VisualStudio.Extensions.Signing.ReturnCode` name, when executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_code_name: Option<String>,
    /// Final signature status (`verified`, `failed`, or `unverified`).
    pub status: SignatureStatus,
    /// Resolved filesystem path of the `vsce-sign` executable, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_path: Option<String>,
}

/// Maps Microsoft's `vsce-sign` numeric return codes to their canonical symbolic names.
#[must_use]
pub const fn vsce_sign_return_code_name(code: i32) -> &'static str {
    match code {
        0 => "Success",
        3 => "RequiredArgumentMissing",
        4 => "InvalidArgument",
        5 => "PackageIsUnreadable",
        6 => "UnhandledException",
        7 => "SignatureManifestIsMissing",
        8 => "SignatureManifestIsUnreadable",
        9 => "SignatureIsMissing",
        10 => "SignatureIsUnreadable",
        11 => "CertificateIsUnreadable",
        12 => "SignatureArchiveIsUnreadable",
        13 => "FileAlreadyExists",
        14 => "SignatureArchiveIsInvalidZip",
        15 => "SignatureArchiveHasSameSignatureFile",
        30 => "PackageIntegrityCheckFailed",
        31 => "SignatureIsInvalid",
        32 => "SignatureManifestIsInvalid",
        33 => "SignatureIntegrityCheckFailed",
        34 => "EntryIsMissing",
        35 => "EntryIsTampered",
        36 => "Untrusted",
        37 => "CertificateRevoked",
        38 => "SignatureIsNotValid",
        39 => "UnknownError",
        40 => "PackageIsInvalidZip",
        41 => "SignatureArchiveHasTooManyEntries",
        _ => "UnknownReturnCode",
    }
}

/// Probes for an executable `vsce-sign` verifier binary on this host.
///
/// Resolution order:
/// 1. Explicit `override_bin` path (when `Some`).
/// 2. `VSP_VSCE_SIGN_BIN` environment variable (setting `"none"` or `""` explicitly disables
///    discovery for deterministic offline/no-verifier tests).
/// 3. `vsce-sign` on `PATH`.
/// 4. Bundled `@vscode/vsce-sign/bin/vsce-sign` inside standard VS Code desktop installations.
#[must_use]
pub fn probe_vsix_signature_verifier(override_bin: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_bin {
        return path.is_file().then(|| path.to_path_buf());
    }
    if let Ok(raw_env) = std::env::var("VSP_VSCE_SIGN_BIN") {
        let trimmed = raw_env.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return None;
        }
        let path = PathBuf::from(trimmed);
        return path.is_file().then_some(path);
    }
    if let Ok(found) = which::which("vsce-sign") {
        return Some(found);
    }
    const BUNDLED_CANDIDATES: &[&str] = &[
        "/Applications/Visual Studio Code.app/Contents/Resources/app/node_modules.asar.unpacked/@vscode/vsce-sign/bin/vsce-sign",
        "/Applications/Visual Studio Code - Insiders.app/Contents/Resources/app/node_modules.asar.unpacked/@vscode/vsce-sign/bin/vsce-sign",
        "/usr/share/code/resources/app/node_modules.asar.unpacked/@vscode/vsce-sign/bin/vsce-sign",
        "/opt/visual-studio-code/resources/app/node_modules.asar.unpacked/@vscode/vsce-sign/bin/vsce-sign",
    ];
    for candidate in BUNDLED_CANDIDATES {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Verifies a VSIX package against its Marketplace signature archive using `vsce-sign`, clearly
/// distinguishing cryptographic verification failure (exit `5`) from missing verifier/signature
/// disclosure (`Ok(Unverified)`) and verifier spawn errors (exit `7`).
///
/// # Errors
///
/// - [`VspError::SafetyRefusal`] (exit `5`): `vsce-sign` executed and rejected the VSIX signature
///   or integrity (non-zero return code).
/// - [`VspError::IncompleteObservation`] (exit `7`): `vsce-sign` failed to execute or exited
///   via signal without a status code.
pub fn verify_vsix_signature(
    ext_id: &str,
    vsix_path: &Path,
    sigzip_path: Option<&Path>,
    verifier_bin: Option<&Path>,
) -> VspResult<SignatureVerificationReport> {
    let verifier_str = verifier_bin.map(|p| p.display().to_string());
    let Some(sig_path) = sigzip_path else {
        return Ok(SignatureVerificationReport {
            detail: format!(
                "signature-unverified for '{ext_id}': registry did not provide a VSIX signature archive"
            ),
            return_code: None,
            return_code_name: None,
            status: SignatureStatus::Unverified,
            verifier_path: verifier_str,
        });
    };
    let Some(bin) = verifier_bin else {
        return Ok(SignatureVerificationReport {
            detail: format!(
                "signature-unverified for '{ext_id}': no vsce-sign verifier binary available on host"
            ),
            return_code: None,
            return_code_name: None,
            status: SignatureStatus::Unverified,
            verifier_path: None,
        });
    };

    let output = Command::new(bin)
        .args(["verify", "--package"])
        .arg(vsix_path)
        .arg("--signaturearchive")
        .arg(sig_path)
        .output()
        .map_err(|err| {
            VspError::IncompleteObservation(format!(
                "vsix: failed to execute vsce-sign verifier {} for '{ext_id}': {err}",
                bin.display()
            ))
        })?;

    let Some(code) = output.status.code() else {
        return Err(VspError::IncompleteObservation(format!(
            "vsix: vsce-sign verifier terminated by signal while checking '{ext_id}'"
        )));
    };
    let code_name = vsce_sign_return_code_name(code);
    if code == 0 {
        return Ok(SignatureVerificationReport {
            detail: format!(
                "VSIX signature verified for '{ext_id}' via {}",
                bin.display()
            ),
            return_code: Some(0),
            return_code_name: Some(code_name.to_string()),
            status: SignatureStatus::Verified,
            verifier_path: verifier_str,
        });
    }

    let stderr_snippet = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let extra = if stderr_snippet.is_empty() {
        String::new()
    } else {
        format!(" ({stderr_snippet})")
    };
    Err(VspError::SafetyRefusal(format!(
        "vsix: signature verification failed for '{ext_id}': vsce-sign returned {code} ({code_name}){extra}"
    )))
}

/// Downloads a VSIX signature archive (`.sigzip`) from a validated Marketplace HTTPS URL,
/// enforcing [`MAX_VSIX_MANIFEST_BYTES`] and per-hop host allowlist validation.
///
/// # Errors
///
/// - [`VspError::SafetyRefusal`] (exit `5`): URL or redirect violates the strict HTTPS allowlist
///   or archive exceeds [`MAX_VSIX_MANIFEST_BYTES`].
/// - [`VspError::IncompleteObservation`] (exit `7`): HTTP transport or non-200 failure.
pub fn download_vsix_signature_archive(
    agent: &ureq::Agent,
    raw_url: &str,
    dest_path: &Path,
    allow_test_urls: bool,
    ext_id: &str,
) -> VspResult<()> {
    let validated = parse_download_url(raw_url, allow_test_urls)?;
    let _ = fetch_vsix_following_validated_redirects(
        agent,
        validated,
        allow_test_urls,
        ext_id,
        |reader| {
            let mut dst = create_private_file(dest_path).map_err(|err| {
                VspError::Operational(format!(
                    "vsix: failed to create signature archive {}: {err}",
                    dest_path.display()
                ))
            })?;
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = reader.read(&mut buf).map_err(|err| {
                    VspError::IncompleteObservation(format!(
                        "vsix: failed to read signature archive for '{ext_id}': {err}"
                    ))
                })?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > MAX_VSIX_MANIFEST_BYTES {
                    return Err(VspError::SafetyRefusal(format!(
                        "vsix: signature archive for '{ext_id}' exceeds {MAX_VSIX_MANIFEST_BYTES} bytes"
                    )));
                }
                dst.write_all(&buf[..n]).map_err(|err| {
                    VspError::Operational(format!(
                        "vsix: failed to write signature archive for '{ext_id}': {err}"
                    ))
                })?;
            }
            dst.sync_all().map_err(|err| {
                VspError::Operational(format!(
                    "vsix: failed to sync signature archive for '{ext_id}': {err}"
                ))
            })?;
            Ok(())
        },
    )
    .map_err(|err| match err {
        VspError::SafetyRefusal(msg) => VspError::SafetyRefusal(msg),
        other => VspError::IncompleteObservation(other.to_string()),
    })?;
    Ok(())
}

/// Structured evaluation result for the Default-profile `extensions.autoUpdateDelay >= 24` check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutoUpdateDelayAssessment {
    /// Whether the configured value satisfies the `>= 24` hour minimum cooldown.
    pub compliant: bool,
    /// Minimum required cooldown hours ([`MIN_AUTO_UPDATE_DELAY_HOURS`] = `24`).
    pub minimum_hours: u64,
    /// Observed numeric delay in hours, when present and valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_hours: Option<u64>,
    /// Human-readable compliance explanation.
    pub message: String,
}

/// Evaluates whether `extensions.autoUpdateDelay` meets the minimum [`MIN_AUTO_UPDATE_DELAY_HOURS`]
/// (`24` hours) update cooldown expectation.
#[must_use]
pub fn evaluate_auto_update_delay(value: Option<&Value>) -> AutoUpdateDelayAssessment {
    let min = MIN_AUTO_UPDATE_DELAY_HOURS;
    match value {
        Some(Value::Number(n)) => {
            if let Some(hours) = n.as_u64() {
                if hours >= min {
                    AutoUpdateDelayAssessment {
                        compliant: true,
                        minimum_hours: min,
                        observed_hours: Some(hours),
                        message: format!(
                            "extensions.autoUpdateDelay={hours} meets minimum cooldown ({min} hours)"
                        ),
                    }
                } else {
                    AutoUpdateDelayAssessment {
                        compliant: false,
                        minimum_hours: min,
                        observed_hours: Some(hours),
                        message: format!(
                            "extensions.autoUpdateDelay={hours} is below the expected minimum of {min} hours"
                        ),
                    }
                }
            } else {
                AutoUpdateDelayAssessment {
                    compliant: false,
                    minimum_hours: min,
                    observed_hours: None,
                    message: format!(
                        "extensions.autoUpdateDelay={n} is invalid; expected integer >= {min} hours"
                    ),
                }
            }
        }
        Some(other) => AutoUpdateDelayAssessment {
            compliant: false,
            minimum_hours: min,
            observed_hours: None,
            message: format!(
                "extensions.autoUpdateDelay has unexpected value {other}; expected integer >= {min} hours"
            ),
        },
        None => AutoUpdateDelayAssessment {
            compliant: false,
            minimum_hours: min,
            observed_hours: None,
            message: format!(
                "extensions.autoUpdateDelay is unset (VS Code default is 12 hours); set >= {min} hours"
            ),
        },
    }
}

/// Drift finding for an installed extension published by a publisher exempted from
/// `extensions.autoUpdateDelay` whose installed version differs from `vsp.lock.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExemptPublisherDrift {
    /// Lowercase extension identifier (`publisher.name`).
    pub extension_id: String,
    /// Exempt publisher prefix (`microsoft`, `ms-python`, `github`, etc.).
    pub publisher: String,
    /// Currently installed version reported by VS Code.
    pub installed_version: String,
    /// Version pinned in `vsp.lock.json`.
    pub locked_version: String,
    /// Human-readable drift explanation naming extension, both versions, and exemption.
    pub message: String,
}

/// Returns `true` if `publisher` is exempted by VS Code from `extensions.autoUpdateDelay`.
#[must_use]
pub fn is_auto_update_delay_exempt_publisher(publisher: &str) -> bool {
    EXEMPT_AUTO_UPDATE_PUBLISHERS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(publisher))
}

/// Inspects `installed` extensions against `lockfile` and returns a drift finding for every
/// installed extension from an [`EXEMPT_AUTO_UPDATE_PUBLISHERS`] publisher whose installed version
/// differs from the locked version.
#[must_use]
pub fn find_exempt_publisher_drifts(
    installed: &[InstalledExtension],
    lockfile: &LockfileManifest,
) -> Vec<ExemptPublisherDrift> {
    let mut drifts = Vec::new();
    for ext in installed {
        let Some(installed_ver) = ext
            .version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let id_lc = ext.id.to_ascii_lowercase();
        let Some((publisher, _)) = id_lc.split_once('.') else {
            continue;
        };
        if !is_auto_update_delay_exempt_publisher(publisher) {
            continue;
        }
        let Some(lock_entry) = lockfile.extensions.get(&id_lc) else {
            continue;
        };
        let Some(locked_ver) = lock_entry.version() else {
            continue;
        };
        if installed_ver != locked_ver.as_str() {
            drifts.push(ExemptPublisherDrift {
                extension_id: id_lc.clone(),
                publisher: publisher.to_string(),
                installed_version: installed_ver.to_string(),
                locked_version: locked_ver.as_str().to_string(),
                message: format!(
                    "exempt publisher extension '{id_lc}' (publisher '{publisher}' is exempt from extensions.autoUpdateDelay) drifted: installed {installed_ver}, lock pins {locked_ver}"
                ),
            });
        }
    }
    drifts.sort_by(|a, b| a.extension_id.cmp(&b.extension_id));
    drifts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::sha256_hex;
    use tempfile::TempDir;

    #[test]
    fn url_validation_accepts_marketplace_hosts_and_rejects_off_host() {
        assert!(validate_vsix_url(
            "https://marketplace.visualstudio.com/_apis/public/gallery/publishers/a/vsextensions/b/1.0.0/vspackage",
            false
        )
        .is_ok());
        assert!(validate_vsix_url(
            "https://Catppuccin.gallerycdn.vsassets.io/extensions/catppuccin/catppuccin-vsc/3.19.0/1/pkg",
            false
        )
        .is_ok());
        // One shared validator: the runtime accepts the same hosts as catalog validation.
        assert!(validate_vsix_url("https://cdn.vsassets.io/pkg", false).is_err());
        assert!(validate_vsix_url("https://x.gallery.vsassets.io/pkg", false).is_ok());

        assert_eq!(
            validate_vsix_url("http://marketplace.visualstudio.com/pkg", false)
                .unwrap_err()
                .exit_code()
                .as_i32(),
            5
        );
        assert_eq!(
            validate_vsix_url("https://evil.example/pkg", false)
                .unwrap_err()
                .exit_code()
                .as_i32(),
            5
        );
        assert_eq!(
            validate_vsix_url(
                "https://marketplace.visualstudio.com@evil.example/pkg",
                false
            )
            .unwrap_err()
            .exit_code()
            .as_i32(),
            5
        );
    }

    #[test]
    fn file_fixture_verifies_sha256_populates_cache_and_cleans_temp_on_mismatch() {
        let tmp = TempDir::new().expect("tmp");
        let fixture = tmp.path().join("sample.vsix");
        let payload = b"fake-vsix-archive-bytes-v1";
        fs::write(&fixture, payload).expect("write fixture");
        let good_sha = sha256_hex(payload);

        let cache_dir = tmp.path().join("cache");
        let pin = LockPinEntry {
            id: "editorconfig.editorconfig".to_string(),
            version: "0.18.2".to_string(),
            sha256: good_sha.clone(),
            vsix_url: format!("file://{}", fixture.display()),
            required: true,
            tier: None,
            status_pending: false,
        };

        let cached = fetch_and_verify_vsix(&pin, &cache_dir, true).expect("verify ok");
        assert!(cached.is_file());
        assert_eq!(fs::read(&cached).expect("read cached"), payload);

        // Cache hit streams directly without creating staging temp files or rewriting the inode.
        #[cfg(unix)]
        let inode_before = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&cached).expect("meta").ino()
        };
        let cached_again = fetch_and_verify_vsix(&pin, &cache_dir, true).expect("cache hit");
        assert_eq!(cached_again, cached);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&cached_again).expect("meta").ino(),
                inode_before,
                "cache hit must verify in-place without rewriting the cached file"
            );
        }

        // Corrupt cache entry must be evicted and re-fetched cleanly.
        fs::write(&cached, b"corrupted").expect("corrupt cache");
        let healed = fetch_and_verify_vsix(&pin, &cache_dir, true).expect("heal cache");
        assert_eq!(fs::read(&healed).expect("read healed"), payload);

        // Mismatch must fail with exit 5 and leave zero staging temp files behind.
        let bad_pin = LockPinEntry {
            sha256: "0".repeat(64),
            ..pin
        };
        let err = fetch_and_verify_vsix(&bad_pin, &cache_dir, true).expect_err("must fail");
        assert_eq!(err.exit_code().as_i32(), 5);
        let leftover: Vec<_> = fs::read_dir(&cache_dir)
            .expect("ls cache")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(
            leftover.is_empty(),
            "temp staging files leaked: {leftover:?}"
        );
    }

    #[test]
    fn downgrade_detection_works() {
        assert!(is_semver_downgrade("2.0.0", "1.9.0"));
        assert!(!is_semver_downgrade("1.9.0", "2.0.0"));
        assert!(!is_semver_downgrade("1.9.0", "1.9.0"));
    }

    /// Opus L2: an unparsable version has an unknown order, so it needs confirmation.
    #[test]
    fn unparsable_versions_count_as_downgrade_and_require_confirmation() {
        assert!(is_semver_downgrade("2024.11", "1.9.0"));
        assert!(is_semver_downgrade("1.9.0", "nightly"));
        let item = PinRepairItem {
            id: "a.b".to_string(),
            installed_version: "2024.11".to_string(),
            pinned_version: "1.0.0".to_string(),
            is_downgrade: is_semver_downgrade("2024.11", "1.0.0"),
            pin: LockPinEntry {
                id: "a.b".to_string(),
                version: "1.0.0".to_string(),
                sha256: "0".repeat(64),
                vsix_url: "https://marketplace.visualstudio.com/x".to_string(),
                required: true,
                tier: Some(1),
                status_pending: false,
            },
        };
        let repairs = std::slice::from_ref(&item);
        let run = |assume_yes: bool, is_tty: bool, answer: &str| {
            let mut reader = io::Cursor::new(answer.as_bytes().to_vec());
            let mut messages: Vec<u8> = Vec::new();
            let result = confirm_pin_downgrades_with_io(
                repairs,
                assume_yes,
                is_tty,
                &mut reader,
                &mut messages,
            );
            (result, String::from_utf8_lossy(&messages).into_owned())
        };

        let (refused, messages) = run(false, false, "y\n");
        assert_eq!(
            refused.expect_err("non-interactive").exit_code().as_i32(),
            5
        );
        assert!(
            messages.contains("downgrade a.b: 2024.11 -> 1.0.0"),
            "{messages}"
        );
        assert!(
            !messages.contains("Proceed"),
            "no prompt without a terminal"
        );

        assert!(run(true, false, "").0.is_ok());

        let (confirmed, prompt) = run(false, true, "YES\n");
        assert!(confirmed.is_ok());
        assert!(prompt.contains("Proceed with pin downgrade(s)? [y/N]: "));
        assert!(run(false, true, "y\n").0.is_ok());
        for answer in ["n\n", "\n", "", "maybe\n"] {
            let err = run(false, true, answer).0.expect_err(answer);
            assert_eq!(err.exit_code().as_i32(), 5, "{answer:?}");
        }

        let mut not_downgrade = item.clone();
        not_downgrade.is_downgrade = false;
        let mut reader = io::Cursor::new(Vec::new());
        let mut messages: Vec<u8> = Vec::new();
        assert!(confirm_pin_downgrades_with_io(
            std::slice::from_ref(&not_downgrade),
            false,
            false,
            &mut reader,
            &mut messages
        )
        .is_ok());
        assert!(messages.is_empty());
    }

    /// Opus L3: test URLs need an exact loopback host. A prefix match is not enough.
    #[test]
    fn test_urls_require_exact_loopback_host() {
        for ok in [
            "http://localhost:8080/pkg",
            "http://127.0.0.1:9/pkg",
            "http://[::1]:9/pkg",
            "file:///tmp/sample.vsix",
        ] {
            assert!(validate_vsix_url(ok, true).is_ok(), "{ok}");
            assert!(
                validate_vsix_url(ok, false).is_err(),
                "{ok} needs the test flag"
            );
        }
        for bad in [
            "http://localhost.evil.com/pkg",
            "http://127.0.0.1.evil.com/pkg",
            "http://localhost@evil.com/pkg",
            "http://evil.com/localhost",
            "http://127.0.0.2/pkg",
            "file://evil.com/tmp/x.vsix",
            "https://marketplace.visualstudio.com\\@evil.com/pkg",
            "https://marketplace.visualstudio.com /pkg",
        ] {
            let err = validate_vsix_url(bad, true).expect_err(bad);
            assert_eq!(err.exit_code().as_i32(), 5, "{bad}");
        }
    }

    /// Opus H1 / Astra A08 / OPUS-01 / OPUS-04: Tier 1 entries without a verified digest fail
    /// closed, Tier 2 pending entries are recorded in `tier2_unpinned`, and `--allow-unlocked`
    /// is selective (relaxing pending/missing entries while still enforcing bad versions and
    /// verified SHA-256 artifacts).
    #[test]
    fn lock_tiers_fail_closed_and_selective_allow_unlocked_enforces_verified_pins() {
        use crate::model::ExtensionPinsManifest;

        let tmp = TempDir::new().expect("tmp");
        fs::write(
            tmp.path().join("vsp.lock.json"),
            r#"{
              "version": 2, "pinRequired": false,
              "extensions": {
                "a.pending": {"tier": 1, "status": "pending_refresh", "targets": {}},
                "a.stale": {"tier": 1, "status": "pending_refresh", "version": "1.0.0",
                  "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                  "vsixUrl": "https://marketplace.visualstudio.com/x"},
                "b.native": {"tier": 1, "status": "verified", "version": "1.0.0", "universal": false,
                  "targets": {"plan9-mips": {
                    "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
                    "vsixUrl": "https://marketplace.visualstudio.com/y"}}},
                "c.versioned": {"tier": 2, "status": "verified", "version": "1.2.3"},
                "c.badversion": {"tier": 2, "version": "1.2.3 --install-extension=x.y"},
                "d.tier2pending": {"tier": 2, "status": "pending_refresh", "version": null},
                "e.tier3": {"tier": 3},
                "h.universal": {"tier": 1, "status": "verified", "version": "3.0.0", "universal": true,
                  "sha256": "2222222222222222222222222222222222222222222222222222222222222222",
                  "vsixUrl": "https://marketplace.visualstudio.com/h"}
              }
            }"#,
        )
        .expect("write lock");

        let host_lock = format!(
            r#"{{"version": 2, "extensions": {{"g.hostnative": {{"tier": 1, "status": "verified",
                "version": "1.0.0", "universal": false, "targets": {{"{}": {{
                "sha256": "3333333333333333333333333333333333333333333333333333333333333333",
                "vsixUrl": "https://marketplace.visualstudio.com/g"}}}}}}}}}}"#,
            current_lock_platform()
        );
        let host_dir = TempDir::new().expect("host tmp");
        fs::write(host_dir.path().join("vsp.lock.json"), host_lock).expect("write host lock");

        let mut catalog = crate::schema_loader::load_embedded().expect("embedded catalog");
        catalog.root = tmp.path().to_path_buf();
        catalog.pins = PinsLoadState::Loaded(ExtensionPinsManifest {
            version: 1,
            note: None,
            pin_required: false,
            pins: BTreeMap::new(),
        });

        let ids: Vec<String> = [
            "a.pending",
            "a.stale",
            "b.native",
            "c.versioned",
            "c.badversion",
            "d.tier2pending",
            "e.tier3",
            "f.unlisted",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();

        let strict = resolve_and_verify_batch(&catalog, &ids, &VsixVerifyOptions::default())
            .expect("resolve");
        assert!(!strict.unlocked_bypass);
        assert_eq!(strict.tier2_unpinned, vec!["d.tier2pending".to_string()]);
        let failed: Vec<&str> = strict.failures.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            failed,
            vec!["a.pending", "a.stale", "b.native", "c.badversion"]
        );
        assert!(strict.failures.iter().all(|f| f.is_safety_refusal));
        assert!(strict.failures[0].message.contains("Tier 1 hash lock"));
        assert_eq!(
            strict.targets,
            vec![
                ("c.versioned".to_string(), "c.versioned@1.2.3".to_string()),
                ("d.tier2pending".to_string(), "d.tier2pending".to_string()),
                ("e.tier3".to_string(), "e.tier3".to_string()),
                ("f.unlisted".to_string(), "f.unlisted".to_string()),
            ]
        );

        // Selective `--allow-unlocked` relaxes pending/missing Tier 1 entries while STILL
        // enforcing Tier 2 version pins (`c.versioned@1.2.3`) and rejecting invalid semver (`c.badversion`).
        let bypass_ids: Vec<String> = [
            "a.pending",
            "a.stale",
            "b.native",
            "c.versioned",
            "d.tier2pending",
            "e.tier3",
            "f.unlisted",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let bypass = resolve_and_verify_batch(
            &catalog,
            &bypass_ids,
            &VsixVerifyOptions {
                allow_unlocked: true,
                cache_dir: None,
            },
        )
        .expect("resolve with bypass");
        assert!(bypass.unlocked_bypass);
        assert!(bypass.failures.is_empty());
        assert_eq!(bypass.targets.len(), bypass_ids.len());
        assert!(bypass
            .targets
            .contains(&("c.versioned".to_string(), "c.versioned@1.2.3".to_string())));
        assert_eq!(bypass.tier2_unpinned, vec!["d.tier2pending".to_string()]);

        // Invalid semver injection is STILL refused under `--allow-unlocked`.
        let bad_ver_bypass = resolve_and_verify_batch(
            &catalog,
            &["c.badversion".to_string()],
            &VsixVerifyOptions {
                allow_unlocked: true,
                cache_dir: None,
            },
        )
        .expect("bad version under allow-unlocked");
        assert_eq!(bad_ver_bypass.failures.len(), 1);
        assert!(bad_ver_bypass.failures[0].is_safety_refusal);

        // A pending entry is never "fully pinned", and it is never a repair candidate.
        let installed = vec![InstalledExtension {
            id: "a.stale".to_string(),
            version: Some("2.0.0".to_string()),
        }];
        assert!(compute_pin_repairs(&catalog, &installed, false)
            .expect("repairs")
            .is_empty());
        assert!(
            !managed_extensions_fully_pinned(&catalog, &installed, &["a.stale".to_string()])
                .expect("fully pinned")
        );

        let managed = vec!["h.universal".to_string()];
        let at_lock = vec![InstalledExtension {
            id: "h.universal".to_string(),
            version: Some("3.0.0".to_string()),
        }];
        let drifted = vec![InstalledExtension {
            id: "h.universal".to_string(),
            version: Some("3.1.0".to_string()),
        }];
        assert!(managed_extensions_fully_pinned(&catalog, &at_lock, &managed).expect("at lock"));
        assert!(!managed_extensions_fully_pinned(&catalog, &drifted, &managed).expect("drifted"));
        assert!(!managed_extensions_fully_pinned(&catalog, &[], &managed).expect("missing"));
        assert!(!managed_extensions_fully_pinned(
            &catalog,
            &at_lock,
            &["h.universal".to_string(), "f.unlisted".to_string()]
        )
        .expect("one unpinned ID"));

        let mut host_catalog = catalog.clone();
        host_catalog.root = host_dir.path().to_path_buf();
        let (host_index, _, _) = load_combined_pin_index(&host_catalog, false).expect("host index");
        let native = &host_index["g.hostnative"];
        assert_eq!(native.tier, Some(1));
        assert!(
            native.has_verified_artifact(),
            "this platform has a verified target"
        );
        let (index, _, _) = load_combined_pin_index(&catalog, false).expect("index");
        assert!(
            !index["b.native"].has_verified_artifact(),
            "another platform only"
        );
        assert!(
            !index["a.stale"].has_verified_artifact(),
            "pending digests are ignored"
        );
        assert!(!index.contains_key("e.tier3"), "Tier 3 is not a lock entry");
    }

    #[test]
    fn redirect_resolution_uses_rfc3986_join() {
        let base =
            url::Url::parse("https://marketplace.visualstudio.com/a/b/pkg?x=1").expect("base url");
        assert_eq!(
            resolve_redirect_url(&base, "https://x.gallerycdn.vsassets.io/p")
                .expect("absolute")
                .as_str(),
            "https://x.gallerycdn.vsassets.io/p"
        );
        assert_eq!(
            resolve_redirect_url(&base, "/root")
                .expect("root-relative")
                .as_str(),
            "https://marketplace.visualstudio.com/root"
        );
        assert_eq!(
            resolve_redirect_url(&base, "next")
                .expect("relative")
                .as_str(),
            "https://marketplace.visualstudio.com/a/b/next"
        );
        let off = resolve_redirect_url(&base, "//evil.example/p").expect("scheme-relative");
        assert!(validate_vsix_url(off.as_str(), false).is_err());

        // Backslash/whitespace smuggling with userinfo is rejected and redacted before Url::join.
        let smuggle_err = resolve_redirect_url(
            &base,
            "https://alice:topsecretpw@marketplace.visualstudio.com\\@evil.example/p",
        )
        .expect_err("backslash redirect must fail");
        assert_eq!(smuggle_err.exit_code().as_i32(), 5);
        assert!(!smuggle_err.to_string().contains("topsecretpw"));
        assert!(!smuggle_err.to_string().contains("alice"));
    }

    /// Astra A16: a lock record with `universal: false` never falls back to a flat
    /// top-level `sha256`/`vsixUrl` or a `"universal"` target; it requires a matching
    /// host-platform target.
    #[test]
    fn non_universal_lock_never_falls_back_to_flat_digest() {
        use crate::model::ExtensionPinsManifest;

        let tmp = TempDir::new().expect("tmp");
        let host = current_lock_platform();
        fs::write(
            tmp.path().join("vsp.lock.json"),
            format!(
                r#"{{
                  "version": 2, "pinRequired": false,
                  "extensions": {{
                    "a.mixed-flat": {{
                      "tier": 1, "universal": false, "status": "verified", "version": "1.0.0",
                      "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                      "vsixUrl": "https://marketplace.visualstudio.com/flat",
                      "targets": {{
                        "universal": {{
                          "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                          "vsixUrl": "https://marketplace.visualstudio.com/univ"
                        }}
                      }}
                    }},
                    "b.host-target": {{
                      "tier": 1, "universal": false, "status": "verified", "version": "1.0.0",
                      "sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                      "vsixUrl": "https://marketplace.visualstudio.com/wrong-flat",
                      "targets": {{
                        "{host}": {{
                          "sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                          "vsixUrl": "https://marketplace.visualstudio.com/host-only"
                        }}
                      }}
                    }}
                  }}
                }}"#
            ),
        )
        .expect("write lock");

        let mut catalog = crate::schema_loader::load_embedded().expect("embedded catalog");
        catalog.root = tmp.path().to_path_buf();
        catalog.pins = PinsLoadState::Loaded(ExtensionPinsManifest {
            version: 1,
            note: None,
            pin_required: false,
            pins: BTreeMap::new(),
        });

        let (index, _, _) = load_combined_pin_index(&catalog, false).expect("pin index");
        assert!(
            !index["a.mixed-flat"].has_verified_artifact(),
            "universal=false must not fall back to top-level digest or universal target"
        );
        let resolved = resolve_and_verify_batch(
            &catalog,
            &["a.mixed-flat".to_string()],
            &VsixVerifyOptions::default(),
        )
        .expect("resolve");
        assert_eq!(resolved.failures.len(), 1);
        assert!(resolved.failures[0].is_safety_refusal);
        assert!(resolved.targets.is_empty());

        if host != "universal" {
            let host_pin = &index["b.host-target"];
            assert!(host_pin.has_verified_artifact());
            assert_eq!(
                host_pin.sha256,
                "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
            );
            assert_eq!(
                host_pin.vsix_url,
                "https://marketplace.visualstudio.com/host-only"
            );
        }
    }

    #[test]
    fn grouped_refusal_summary_is_audience_aware_for_embedded_vs_external() {
        let embedded = crate::schema_loader::load_embedded().expect("embedded");
        let failures = vec![
            VsixFailure {
                id: "anthropic.claude-code".to_string(),
                message: "pending".to_string(),
                is_safety_refusal: true,
                kind: VsixFailureKind::Tier1PendingRefresh,
            },
            VsixFailure {
                id: "github.copilot-chat".to_string(),
                message: "pending".to_string(),
                is_safety_refusal: true,
                kind: VsixFailureKind::Tier1PendingRefresh,
            },
        ];

        let emb_msg = format_vsix_refusal_summary(&embedded, "rust", &failures);
        assert!(emb_msg.contains("Tier 1 hash lock pending_refresh (2):"));
        assert!(emb_msg.contains("    - anthropic.claude-code"));
        assert!(emb_msg.contains("    - github.copilot-chat"));
        assert!(emb_msg.contains("pass `--allow-unlocked`"));
        assert!(emb_msg.contains("upgrade `vsp`"));
        assert!(!emb_msg.contains("dev pins --refresh"));

        let mut external = embedded;
        external.root = PathBuf::from("/opt/my-catalog");
        let ext_msg = format_vsix_refusal_summary(&external, "rust", &failures);
        assert!(ext_msg.contains("vsp --catalog /opt/my-catalog dev pins --refresh"));
        assert!(ext_msg.contains("retry with `--catalog /opt/my-catalog`"));
    }
}
