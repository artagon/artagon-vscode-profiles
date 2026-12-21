//! Maintainer operations backing `vsp dev pins`, `vsp dev compat`, `vsp dev docs`,
//! `vsp dev golden`, `vsp dev inventory`, `vsp dev audit`, and `vsp dev hooks`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::exit_codes::{write_stdout, write_stdout_line, ExitCode, VspError, VspResult};
use crate::marketplace::{
    fetch_open_vsx_extension, post_extension_query, select_preferred_registry,
    ExtensionQueryCriterion, ExtensionQueryFilter, ExtensionQueryRequest, MarketplaceExtension,
    OpenVsxExtensionResponse, DEFAULT_OPEN_VSX_API_URL, FLAGS_COMPAT_ALL_VERSIONS,
    FLAGS_COMPAT_LATEST,
};
use crate::model::{
    ExtensionPinsManifest, ExtensionStatus, PinVsixUrl, PinsLoadState, UxPreset, WorkspaceCatalog,
};
use crate::policy::audit_settings_inventory;
use crate::provenance::write_file_atomic;
use crate::resolver::{
    compare_golden_oracle, compile_golden_snapshot, compile_profile_extensions,
    resolve_profile_recipe, sha256_hex, to_canonical_json_string, GoldenAggregateDiff,
    GoldenBaselineSnapshot, GoldenChangeKind, GoldenDiffReport, GoldenDigestPair,
    GoldenOracleFixture, GoldenPresetDiff, GOLDEN_BASELINE_REL_PATH, GOLDEN_FIXTURE_REL_PATH,
};
use crate::schema_loader::{
    parse_lockfile_manifest_bytes, parse_settings_inventory_bytes, InventoryExtensionRecord,
    InventoryKeybindingEntry, InventorySettingEntry, LockEntry, LockEntryStatus, LockTargetDigest,
    LockfileManifest, RawLockEntryDto, RawLockTargetDigestDto, RawLockfileDto,
    SettingsInventoryManifest, Tier1Lock, Tier2Lock, UncoveredExtensionRecord,
    SETTINGS_INVENTORY_REL_PATH, SETTINGS_INVENTORY_SCHEMA_VERSION,
};
use crate::settings::RuntimeSettings;
use crate::types::{
    redact_url_userinfo, CleanSemver, HostPlatform, MarketplaceVsixUrl, Rfc3339Timestamp,
    SemverVersion, Sha256Hex, VsixDownloadUrl,
};
use crate::vscode::{find_binary, find_code_binary, run_code_command};
use crate::vsix::{
    build_marketplace_http_agent, build_vsix_http_agent, catalog_is_embedded,
    compare_manifest_facts, current_lock_platform, download_and_cache_vsix_with_agent,
    download_vsix_signature_archive, enforce_manifest_admission, extract_vsix_manifest_facts,
    extract_vsix_manifest_facts_from_bytes, load_lockfile_strict, probe_vsix_signature_verifier,
    query_marketplace_extension_version_assets, query_marketplace_extension_versions,
    query_marketplace_universal_pin_with_agent, resolve_vsix_cache_dir, verify_vsix_signature,
    ManifestFacts, SignatureStatus,
};

pub use crate::marketplace::DEFAULT_MARKETPLACE_API_URL;

const RUST_POLICY_BEGIN: &str = "<!-- BEGIN RUST-DOCS-POLICY -->";
const RUST_POLICY_END: &str = "<!-- END RUST-DOCS-POLICY -->";
const README_MATRIX_BEGIN: &str = "<!-- BEGIN GENERATED-MATRIX -->";
const README_MATRIX_END: &str = "<!-- END GENERATED-MATRIX -->";

const AGENT_DOC_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md", "CODEX.md", "GEMINI.md"];

const DEFAULT_PIN_IDS: &[&str] = &[
    "catppuccin.catppuccin-vsc",
    "catppuccin.catppuccin-vsc-icons",
    "editorconfig.editorconfig",
    "enkia.tokyo-night",
    "miguelsolorio.fluent-icons",
    "pkief.material-icon-theme",
    "pkief.material-product-icons",
    "tamasfe.even-better-toml",
];

/// Options controlling [`run_dev_pins_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DevPinsOptions {
    /// Validate lockfile / pins manifest (`--check`).
    pub check: bool,
    /// Refresh lockfile / pins manifest from Marketplace (`--refresh`).
    pub refresh: bool,
    /// Reject any `pending_refresh` (or Tier 2 missing version) entry during `--check`.
    pub strict_release_gate: bool,
    /// Preview planned changes with zero file or cache writes (`--dry-run`).
    pub dry_run: bool,
    /// Emit machine-readable JSON output.
    pub json: bool,
    /// Suppress informational stdout output.
    pub quiet: bool,
}

impl DevPinsOptions {
    /// Validates raw CLI/library flags into a mutually exclusive [`PinsAction`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError::UsageOrConfig`] (exit `4`) if both `check` and `refresh` are `true`.
    pub fn action(&self) -> VspResult<PinsAction> {
        PinsAction::try_from(*self)
    }
}

/// Validated mutually exclusive action for `vsp dev pins`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinsAction {
    /// Validate `vsp.lock.json` or legacy `catalog/extension-pins.json` (`--check`, default).
    Check {
        /// Reject any `pending_refresh` Tier 1 or Tier 2 entry (`--strict` / `--release-gate`).
        strict_release_gate: bool,
    },
    /// Refresh lockfile or legacy pins manifest from Visual Studio Marketplace (`--refresh`).
    Refresh {
        /// Preview planned changes with zero file or VSIX cache writes (`--dry-run`).
        dry_run: bool,
    },
}

impl TryFrom<DevPinsOptions> for PinsAction {
    type Error = VspError;

    fn try_from(opts: DevPinsOptions) -> Result<Self, Self::Error> {
        if opts.check && opts.refresh {
            return Err(VspError::UsageOrConfig(
                "vsp dev pins: cannot combine --check and --refresh".to_string(),
            ));
        }
        if opts.refresh {
            Ok(Self::Refresh {
                dry_run: opts.dry_run,
            })
        } else {
            Ok(Self::Check {
                strict_release_gate: opts.strict_release_gate,
            })
        }
    }
}

impl TryFrom<&DevPinsOptions> for PinsAction {
    type Error = VspError;

    fn try_from(opts: &DevPinsOptions) -> Result<Self, Self::Error> {
        Self::try_from(*opts)
    }
}

/// Options controlling [`run_dev_docs_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DevDocsOptions {
    /// Check documentation blocks for drift (`--check`).
    pub check: bool,
    /// Rewrite out-of-sync documentation blocks (`--write`).
    pub write: bool,
    /// Preview planned documentation updates with zero file writes (`--dry-run`).
    pub dry_run: bool,
    /// Emit machine-readable JSON output.
    pub json: bool,
    /// Suppress informational stdout output.
    pub quiet: bool,
}

impl DevDocsOptions {
    /// Validates raw CLI/library flags into a mutually exclusive [`DocsAction`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError::UsageOrConfig`] (exit `4`) if both `check` and `write` are `true`.
    pub fn action(&self) -> VspResult<DocsAction> {
        DocsAction::try_from(*self)
    }
}

/// Validated mutually exclusive action for `vsp dev docs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocsAction {
    /// Check documentation sentinel blocks for drift without mutating files (`--check`, default).
    Check,
    /// Rewrite out-of-sync documentation sentinel blocks (`--write`).
    Write {
        /// Preview planned updates with zero file writes (`--dry-run`).
        dry_run: bool,
    },
}

impl TryFrom<DevDocsOptions> for DocsAction {
    type Error = VspError;

    fn try_from(opts: DevDocsOptions) -> Result<Self, Self::Error> {
        if opts.check && opts.write {
            return Err(VspError::UsageOrConfig(
                "vsp dev docs: cannot combine --check and --write".to_string(),
            ));
        }
        if opts.write {
            Ok(Self::Write {
                dry_run: opts.dry_run,
            })
        } else {
            Ok(Self::Check)
        }
    }
}

impl TryFrom<&DevDocsOptions> for DocsAction {
    type Error = VspError;

    fn try_from(opts: &DevDocsOptions) -> Result<Self, Self::Error> {
        Self::try_from(*opts)
    }
}

/// Options controlling [`run_dev_golden_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DevGoldenOptions {
    /// Verify golden fixtures against the compiled catalog without modifying files (`--check`).
    pub check: bool,
    /// Atomically regenerate the golden SHA-256 fixture and resolved baseline snapshot (`--write`).
    pub write: bool,
    /// Preview planned golden fixture updates with zero file writes (`--dry-run`).
    pub dry_run: bool,
    /// Emit machine-readable JSON output (`--json`).
    pub json: bool,
    /// Suppress informational output (`--quiet`).
    pub quiet: bool,
}

impl DevGoldenOptions {
    /// Validates raw CLI/library flags into a mutually exclusive [`GoldenAction`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError::UsageOrConfig`] (exit `4`) if both `check` and `write` are `true`.
    pub fn action(&self) -> VspResult<GoldenAction> {
        GoldenAction::try_from(*self)
    }
}

/// Validated mutually exclusive action for `vsp dev golden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoldenAction {
    /// Verify golden SHA-256 fixture and baseline snapshot without mutating files (`--check`, default).
    Check,
    /// Atomically regenerate the golden SHA-256 fixture and resolved baseline snapshot (`--write`).
    Write {
        /// Preview planned updates with zero file writes (`--dry-run`).
        dry_run: bool,
    },
}

impl TryFrom<DevGoldenOptions> for GoldenAction {
    type Error = VspError;

    fn try_from(opts: DevGoldenOptions) -> Result<Self, Self::Error> {
        if opts.check && opts.write {
            return Err(VspError::UsageOrConfig(
                "vsp dev golden: cannot combine --check and --write".to_string(),
            ));
        }
        if opts.write {
            Ok(Self::Write {
                dry_run: opts.dry_run,
            })
        } else {
            Ok(Self::Check)
        }
    }
}

impl TryFrom<&DevGoldenOptions> for GoldenAction {
    type Error = VspError;

    fn try_from(opts: &DevGoldenOptions) -> Result<Self, Self::Error> {
        Self::try_from(*opts)
    }
}

/// Options controlling [`run_dev_hooks_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DevHooksOptions {
    /// Preview hook configuration without executing `git config` (`--dry-run`).
    pub dry_run: bool,
    /// Emit machine-readable JSON output.
    pub json: bool,
    /// Suppress informational stdout output.
    pub quiet: bool,
}

/// Typed `--json` wire report emitted by `vsp dev pins` across `--check` and `--refresh`
/// (both v2.2 `vsp.lock.json` and legacy `catalog/extension-pins.json`).
///
/// Field declaration order is alphabetical by wire key to preserve byte-identical canonical JSON
/// output, and mode-specific optional fields are omitted via [`skip_serializing_none`].
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevPinsReportDto {
    /// Total number of lockfile/pin entries checked or refreshed.
    pub count: usize,
    /// Whether `--dry-run` prevented file and VSIX cache writes (`--refresh` only).
    pub dry_run: Option<bool>,
    /// Validation failure diagnostics (`--check` only).
    pub errors: Option<Vec<String>>,
    /// Filesystem path of the refreshed lockfile or legacy pins manifest (`--refresh` only).
    pub path: Option<String>,
    /// Count of Tier 1 entries still in `pending_refresh` (v2.2 `--check` only).
    pub pending_tier1: Option<usize>,
    /// Count of Tier 2 entries still in `pending_refresh` (v2.2 `--check` only).
    pub pending_tier2: Option<usize>,
    /// Whether `pinRequired` is enabled on the checked manifest (`--check` only).
    pub pin_required: Option<bool>,
    /// All refreshed extension IDs across tiers (v2.2 `--refresh` only).
    pub refreshed: Option<Vec<String>>,
    /// Refreshed Tier 1 platform-specific (`universal: false`) extension IDs (v2.2 `--refresh` only).
    pub refreshed_tier1_platform_specific: Option<Vec<String>>,
    /// Refreshed Tier 1 universal (`universal: true`) extension IDs (v2.2 `--refresh` only).
    pub refreshed_tier1_universal: Option<Vec<String>>,
    /// Refreshed Tier 2 version-locked extension IDs (v2.2 `--refresh` only).
    pub refreshed_tier2: Option<Vec<String>>,
    /// Platform-specific Tier 1 IDs left unchanged because no platform artifact matched (v2.2 `--refresh` only).
    pub skipped_platform_specific: Option<Vec<String>>,
    /// Checked manifest source label (`"vsp.lock.json"` or legacy path; `--check` only).
    pub source: Option<String>,
    /// Outcome status (`"ok"`, `"failed"`, `"refreshed"`, or `"dry_run"`).
    pub status: String,
    /// Whether `--strict` / `--release-gate` was active (v2.2 `--check` only).
    pub strict_release_gate: Option<bool>,
    /// Count of verified lockfile entries across Tiers 1 and 2 (v2.2 `--check` only).
    pub verified: Option<usize>,
}

/// Typed `--json` wire report emitted by `vsp dev docs`.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevDocsReportDto {
    /// Drift diagnostics detected during `--check` (empty when in sync).
    pub drifts: Vec<String>,
    /// Whether `--dry-run` suppressed file writes.
    pub dry_run: bool,
    /// `true` when zero drift diagnostics were detected.
    pub in_sync: bool,
    /// Execution mode label (`"check"`, `"write"`, or `"dry_run"`).
    pub mode: String,
    /// Files rewritten (or planned for rewrite under `--dry-run`) during `--write`.
    pub updated: Vec<String>,
}

/// Typed `--json` wire report emitted by `vsp dev hooks`.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevHooksReportDto {
    /// Present and `true` only when `--dry-run` skipped `git config`.
    pub dry_run: Option<bool>,
    /// Configured `core.hooksPath` value (`"scripts/git-hooks"`).
    pub hooks_path: String,
    /// Outcome status (`"dry_run"`, `"installed"`, or `"already_installed"`).
    pub status: String,
}

/// Typed `--json` wire report emitted by `vsp dev golden`.
///
/// Field declaration order is alphabetical by wire key to preserve byte-identical canonical
/// JSON output across runs.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevGoldenReportDto {
    /// Aggregate `SHA256SUMS` digest drifts (`exports_sha256sums_15_sha256`, `dist_sha256sums_sha256`).
    pub aggregate_diffs: Vec<GoldenAggregateDiff>,
    /// Repository-relative path of the companion resolved baseline snapshot.
    pub baseline_path: String,
    /// Additional structural, count, alias, baseline, or formatting drift diagnostics.
    pub drifts: Vec<String>,
    /// Whether `--dry-run` suppressed file writes.
    pub dry_run: bool,
    /// Repository-relative path of the canonical golden SHA-256 fixture.
    pub fixture_path: String,
    /// `true` when zero golden drifts remain (`true` after a clean `--write`).
    pub in_sync: bool,
    /// Execution mode label (`"check"`, `"write"`, or `"dry_run"`).
    pub mode: String,
    /// Per-preset digest deltas paired with exact key-level setting and extension diffs.
    pub preset_diffs: Vec<GoldenPresetDiff>,
    /// Files rewritten (or planned for rewrite under `--dry-run`) during `--write`.
    pub updated: Vec<String>,
}

/// Options controlling [`run_dev_inventory_with_options`].
#[derive(Debug, Clone, Default)]
pub struct DevInventoryOptions {
    /// Verify `catalog/settings-inventory.json` offline without modifying files (`--check`).
    pub check: bool,
    /// Atomically regenerate `catalog/settings-inventory.json` (`--write`).
    pub write: bool,
    /// Preview planned inventory updates with zero file writes (`--dry-run`).
    pub dry_run: bool,
    /// Emit machine-readable JSON output (`--json`).
    pub json: bool,
    /// Suppress informational output (`--quiet`).
    pub quiet: bool,
    /// Optional override path to the VS Code app resources directory (`--vscode-app`).
    pub vscode_app: Option<PathBuf>,
    /// Optional override path to local VS Code extensions directory (`--extensions-dir`).
    pub extensions_dir: Option<PathBuf>,
    /// Optional override path to local VSIX cache directory (`--vsix-cache`).
    pub vsix_cache: Option<PathBuf>,
    /// Fetch missing locked Tier 1/2 manifests from Marketplace during `--write`.
    pub fetch_manifests: bool,
}

impl DevInventoryOptions {
    /// Validates raw CLI/library flags into a mutually exclusive [`InventoryAction`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError::UsageOrConfig`] (exit `4`) if `check` and `write` are both `true`,
    /// or if `fetch_manifests` is requested without `write`.
    pub fn action(&self) -> VspResult<InventoryAction> {
        InventoryAction::try_from(self)
    }
}

/// Validated mutually exclusive action for `vsp dev inventory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InventoryAction {
    /// Verify `catalog/settings-inventory.json` integrity, baseline, lock versions, and pack keys
    /// strictly offline (`--check`, default).
    Check,
    /// Atomically rebuild `catalog/settings-inventory.json` from the VS Code app bundle and
    /// locked extension manifests (`--write`).
    Write {
        /// Preview planned updates with zero file writes (`--dry-run`).
        dry_run: bool,
        /// Optional override path to the VS Code app resources directory.
        vscode_app: Option<PathBuf>,
        /// Optional override path to local VS Code extensions directory.
        extensions_dir: Option<PathBuf>,
        /// Optional override path to local VSIX cache directory.
        vsix_cache: Option<PathBuf>,
        /// Fetch missing locked Tier 1/2 manifests from Marketplace.
        fetch_manifests: bool,
    },
}

impl TryFrom<DevInventoryOptions> for InventoryAction {
    type Error = VspError;

    fn try_from(opts: DevInventoryOptions) -> Result<Self, Self::Error> {
        Self::try_from(&opts)
    }
}

impl TryFrom<&DevInventoryOptions> for InventoryAction {
    type Error = VspError;

    fn try_from(opts: &DevInventoryOptions) -> Result<Self, Self::Error> {
        if opts.check && opts.write {
            return Err(VspError::UsageOrConfig(
                "vsp dev inventory: cannot combine --check and --write".to_string(),
            ));
        }
        if opts.write {
            Ok(Self::Write {
                dry_run: opts.dry_run,
                vscode_app: opts.vscode_app.clone(),
                extensions_dir: opts.extensions_dir.clone(),
                vsix_cache: opts.vsix_cache.clone(),
                fetch_manifests: opts.fetch_manifests,
            })
        } else {
            if opts.fetch_manifests {
                return Err(VspError::UsageOrConfig(
                    "vsp dev inventory: --fetch-manifests requires --write (--check is strictly offline)"
                        .to_string(),
                ));
            }
            Ok(Self::Check)
        }
    }
}

/// Typed `--json` wire report emitted by `vsp dev inventory`.
///
/// Field declaration order is alphabetical by wire key to guarantee deterministic canonical
/// JSON output across platforms.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevInventoryReportDto {
    /// VS Code baseline version recorded in `catalog/settings-inventory.json`.
    pub baseline_version: String,
    /// Self-verifying SHA-256 content digest of the inventory payload.
    pub content_sha256: String,
    /// Count of baseline VS Code core and built-in extension setting keys.
    pub core_settings_count: usize,
    /// Number of locked extensions with captured manifests in `extensions`.
    pub covered_extensions: usize,
    /// Number of pack-referenced extensions covered by the inventory.
    pub covered_pack_extensions: usize,
    /// Count of baseline default keybindings captured for Group 8 analysis.
    pub default_keybindings_count: usize,
    /// Hard integrity, staleness, or unknown-key (when coverage complete) violations.
    pub drifts: Vec<String>,
    /// Whether `--dry-run` suppressed file writes.
    pub dry_run: bool,
    /// `true` when zero hard violations remain.
    pub in_sync: bool,
    /// Repository-relative path of the settings inventory file.
    pub inventory_path: String,
    /// Execution mode label (`"check"`, `"write"`, or `"dry_run"`).
    pub mode: String,
    /// `true` when every extension referenced by a pack has a covered manifest.
    pub pack_coverage_complete: bool,
    /// Total distinct extensions referenced across all packs.
    pub total_pack_extensions: usize,
    /// Number of locked extensions explicitly listed in `uncoveredExtensions`.
    pub uncovered_extensions: usize,
    /// Files rewritten (or planned for rewrite under `--dry-run`) during `--write`.
    pub updated: Vec<String>,
    /// Advisory unknown-key warnings while pack coverage is incomplete.
    pub warnings: Vec<String>,
}

/// Validated VSIX URL produced during lockfile refresh: strict [`MarketplaceVsixUrl`] in
/// production, or [`VsixDownloadUrl`] when `ARTAGON_VSCODE_ALLOW_TEST_PIN_URL=1` enables
/// loopback/file test fixtures.
enum RefreshVsixUrl {
    Marketplace(MarketplaceVsixUrl),
    TestFixture(VsixDownloadUrl),
}

impl RefreshVsixUrl {
    fn parse(raw: &str, allow_test: bool) -> VspResult<Self> {
        match MarketplaceVsixUrl::parse(raw) {
            Ok(url) => Ok(Self::Marketplace(url)),
            Err(err) => {
                if allow_test {
                    Ok(Self::TestFixture(VsixDownloadUrl::parse(raw, true)?))
                } else {
                    Err(err.into())
                }
            }
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Marketplace(url) => url.as_str(),
            Self::TestFixture(url) => url.as_str(),
        }
    }
}

/// Typed result of refreshing a single lockfile entry: domain [`LockEntry`] for production
/// Marketplace HTTPS URLs, or an Astra-A16-compliant [`RawLockEntryDto`] when test-fixture
/// loopback URLs are explicitly enabled via `ARTAGON_VSCODE_ALLOW_TEST_PIN_URL=1`.
enum RefreshedLockEntry {
    Domain(LockEntry),
    TestFixtureRaw(RawLockEntryDto),
}

/// Shared runtime context for per-entry lockfile refresh helpers.
struct LockfileRefreshContext<'a> {
    mp_agent: &'a ureq::Agent,
    vsix_agent: &'a ureq::Agent,
    api_url: &'a str,
    effective_cache: Option<&'a Path>,
    allow_test: bool,
    accept_manifest_changes: bool,
    verifier_bin: Option<PathBuf>,
    now: Rfc3339Timestamp,
    emit_stdout: bool,
}

/// Parameters for refreshing a v2.2 `vsp.lock.json` against an explicit Marketplace endpoint.
struct RefreshLockfileRequest<'a> {
    catalog_root: &'a Path,
    lock_path: &'a Path,
    dry_run: bool,
    accept_manifest_changes: bool,
    json: bool,
    quiet: bool,
    api_url: &'a str,
    allow_test: bool,
    cache_dir: Option<&'a Path>,
}

/// Refreshes Tier 1 universal, Tier 1 per-platform (`universal: false`), and Tier 2 version
/// lock entries of a v2.2 `vsp.lock.json` in place using shared HTTP agents and warming the
/// XDG VSIX cache (or performing zero writes when `dry_run` is `true`).
fn refresh_lockfile(
    catalog_root: &Path,
    lock_path: &Path,
    dry_run: bool,
    accept_manifest_changes: bool,
    json: bool,
    quiet: bool,
    settings: &RuntimeSettings,
) -> VspResult<ExitCode> {
    let api_url = settings.effective_marketplace_api_url();
    let allow_test = settings.allow_test_pin_urls;
    let cache_dir = (!dry_run).then(|| settings.effective_vsix_cache_dir(None));
    refresh_lockfile_with_request(&RefreshLockfileRequest {
        catalog_root,
        lock_path,
        dry_run,
        accept_manifest_changes,
        json,
        quiet,
        api_url,
        allow_test,
        cache_dir: cache_dir.as_deref(),
    })
}

fn is_zip_archive_file(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && magic == *b"PK\x03\x04"
}

struct VsixAdmissionOutcome {
    manifest_facts: Option<ManifestFacts>,
    signature_status: Option<SignatureStatus>,
}

fn verify_downloaded_vsix_admission(
    ctx: &LockfileRefreshContext<'_>,
    ext_id: &str,
    new_sha: &str,
    prev_sha: Option<&str>,
    prev_recorded_facts: Option<&ManifestFacts>,
    signature_url: Option<&str>,
) -> VspResult<VsixAdmissionOutcome> {
    let Some(cache_dir) = ctx.effective_cache else {
        return Ok(VsixAdmissionOutcome {
            manifest_facts: None,
            signature_status: None,
        });
    };
    let new_vsix = cache_dir.join(format!("{ext_id}-{new_sha}.vsix"));
    if !new_vsix.is_file() {
        return Ok(VsixAdmissionOutcome {
            manifest_facts: None,
            signature_status: None,
        });
    }

    let is_zip = is_zip_archive_file(&new_vsix);

    // 1. Optional VSIX signature verification when Marketplace publishes a `.sigzip` archive
    //    and a `vsce-sign` binary is available on this host.
    let signature_status =
        if let (Some(sig_url), Some(bin)) = (signature_url, ctx.verifier_bin.as_deref()) {
            static SIGZIP_STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = SIGZIP_STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let sig_tmp = cache_dir.join(format!("{ext_id}-{new_sha}.{pid}.{seq}.sigzip.tmp"));
            let download_res = download_vsix_signature_archive(
                ctx.vsix_agent,
                sig_url,
                &sig_tmp,
                ctx.allow_test,
                ext_id,
            );
            let verify_res = match download_res {
                Ok(()) => verify_vsix_signature(ext_id, &new_vsix, Some(&sig_tmp), Some(bin)),
                Err(err) => Err(err),
            };
            let _ = fs::remove_file(&sig_tmp);
            let report = verify_res?;
            Some(report.status)
        } else if is_zip || signature_url.is_some() {
            Some(SignatureStatus::Unverified)
        } else {
            None
        };

    // 2. Bounded manifest inspection & admission comparison against previously recorded lockfile
    //    facts (works even on cold VSIX caches) or cached previous VSIX fallback.
    let manifest_facts = if is_zip {
        let next_facts = extract_vsix_manifest_facts(&new_vsix)?;
        let prev_cached_facts = if prev_recorded_facts.is_some() {
            None
        } else if let Some(old_sha) = prev_sha.filter(|old| *old != new_sha) {
            let old_vsix = cache_dir.join(format!("{ext_id}-{old_sha}.vsix"));
            if old_vsix.is_file() && is_zip_archive_file(&old_vsix) {
                Some(extract_vsix_manifest_facts(&old_vsix)?)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(prev_facts) = prev_recorded_facts.or(prev_cached_facts.as_ref()) {
            let diff = compare_manifest_facts(prev_facts, &next_facts);
            let _accepted = enforce_manifest_admission(ext_id, &diff, ctx.accept_manifest_changes)?;
        }
        Some(next_facts)
    } else {
        None
    };

    Ok(VsixAdmissionOutcome {
        manifest_facts,
        signature_status,
    })
}

fn refresh_tier1_universal(
    ctx: &LockfileRefreshContext<'_>,
    ext_id: &str,
    prev_sha: Option<&str>,
    prev_facts: Option<&ManifestFacts>,
) -> VspResult<RefreshedLockEntry> {
    let versions = query_marketplace_extension_version_assets(ctx.mp_agent, ext_id, ctx.api_url)?;
    let (chosen_ver, vsix_url_raw, sig_url) = versions
        .into_iter()
        .find_map(|v| {
            let is_universal = v
                .target_platform
                .as_deref()
                .is_none_or(|tp| tp.eq_ignore_ascii_case("universal"));
            if !v.is_prerelease && is_universal {
                v.vsix_url.map(|url| (v.version, url, v.signature_url))
            } else {
                None
            }
        })
        .ok_or_else(|| {
            VspError::IncompleteObservation(format!(
                "no stable universal VSIX version found on Marketplace for '{ext_id}'"
            ))
        })?;
    let version = SemverVersion::parse(&chosen_ver).map_err(|err| {
        VspError::IncompleteObservation(format!(
            "Marketplace returned invalid semver for '{ext_id}': {err}"
        ))
    })?;
    let validated_url = RefreshVsixUrl::parse(&vsix_url_raw, ctx.allow_test)?;
    let sha_raw = download_and_cache_vsix_with_agent(
        ctx.vsix_agent,
        validated_url.as_str(),
        ext_id,
        ctx.effective_cache,
        ctx.allow_test,
    )?;
    let sha256 = Sha256Hex::try_new(sha_raw)?;
    let admission = verify_downloaded_vsix_admission(
        ctx,
        ext_id,
        sha256.as_str(),
        prev_sha,
        prev_facts,
        sig_url.as_deref(),
    )?;
    if ctx.emit_stdout {
        write_stdout_line(&format!("pinned {ext_id}@{version} ({sha256})"))?;
    }
    match validated_url {
        RefreshVsixUrl::Marketplace(vsix_url) => Ok(RefreshedLockEntry::Domain(LockEntry::Tier1(
            Tier1Lock::VerifiedUniversal {
                version,
                digest: LockTargetDigest { sha256, vsix_url },
                verified_at: Some(ctx.now),
                include_universal_target: true,
                explicit_universal: true,
                manifest_facts: admission.manifest_facts.map(Box::new),
                signature_status: admission.signature_status,
            },
        ))),
        RefreshVsixUrl::TestFixture(test_url) => {
            let sha_str = sha256.into_inner();
            let url_str = test_url.into_inner();
            let targets = BTreeMap::from([(
                "universal".to_string(),
                RawLockTargetDigestDto {
                    sha256: sha_str.clone(),
                    vsix_url: url_str.clone(),
                },
            )]);
            Ok(RefreshedLockEntry::TestFixtureRaw(RawLockEntryDto {
                manifest_facts: admission.manifest_facts,
                sha256: Some(sha_str),
                signature_status: admission.signature_status,
                status: Some(LockEntryStatus::Verified),
                targets: Some(targets),
                tier: 1,
                universal: Some(true),
                verified_at: Some(ctx.now.to_rfc3339_utc_secs()),
                version: Some(version.into_inner()),
                vsix_url: Some(url_str),
            }))
        }
    }
}

fn refresh_tier1_platform(
    ctx: &LockfileRefreshContext<'_>,
    ext_id: &str,
    lock_platforms: &[HostPlatform],
    prev_targets: Option<&BTreeMap<HostPlatform, LockTargetDigest>>,
    prev_facts: Option<&ManifestFacts>,
) -> VspResult<Option<RefreshedLockEntry>> {
    let versions = query_marketplace_extension_version_assets(ctx.mp_agent, ext_id, ctx.api_url)?;
    let mut matched_targets: Vec<(HostPlatform, Sha256Hex, RefreshVsixUrl)> = Vec::new();
    let mut selected_version: Option<SemverVersion> = None;
    let mut recorded_facts: Option<ManifestFacts> = None;
    let mut recorded_sig: Option<SignatureStatus> = None;

    for &plat in lock_platforms {
        let matched = versions.iter().find_map(|v| {
            let plat_match = v
                .target_platform
                .as_deref()
                .is_some_and(|tp| tp.eq_ignore_ascii_case(plat.as_str()));
            if !v.is_prerelease && plat_match {
                v.vsix_url
                    .as_deref()
                    .map(|url| (&v.version, url, v.signature_url.as_deref()))
            } else {
                None
            }
        });
        if let Some((ver_raw, vsix_url_raw, sig_url)) = matched {
            let validated_url = RefreshVsixUrl::parse(vsix_url_raw, ctx.allow_test)?;
            let sha_raw = download_and_cache_vsix_with_agent(
                ctx.vsix_agent,
                validated_url.as_str(),
                ext_id,
                ctx.effective_cache,
                ctx.allow_test,
            )?;
            let sha256 = Sha256Hex::try_new(sha_raw)?;
            let prev_sha = prev_targets
                .and_then(|t| t.get(&plat))
                .map(|d| d.sha256.as_str());
            let admission = verify_downloaded_vsix_admission(
                ctx,
                ext_id,
                sha256.as_str(),
                prev_sha,
                prev_facts,
                sig_url,
            )?;
            if recorded_facts.is_none() {
                recorded_facts = admission.manifest_facts;
            }
            if let Some(sig) = admission.signature_status {
                recorded_sig = Some(match (recorded_sig, sig) {
                    (Some(SignatureStatus::Unverified), _) | (_, SignatureStatus::Unverified) => {
                        SignatureStatus::Unverified
                    }
                    (_, status) => status,
                });
            }
            if selected_version.is_none() {
                selected_version = Some(SemverVersion::parse(ver_raw).map_err(|err| {
                    VspError::IncompleteObservation(format!(
                        "Marketplace returned invalid semver for '{ext_id}': {err}"
                    ))
                })?);
            }
            matched_targets.push((plat, sha256, validated_url));
        }
    }

    let Some(version) = selected_version else {
        return Ok(None);
    };
    if ctx.emit_stdout {
        write_stdout_line(&format!("pinned native {ext_id}@{version}"))?;
    }

    let all_marketplace = matched_targets
        .iter()
        .all(|(_, _, url)| matches!(url, RefreshVsixUrl::Marketplace(_)));
    if all_marketplace {
        let mut domain_targets = BTreeMap::new();
        for (plat, sha256, url) in matched_targets {
            if let RefreshVsixUrl::Marketplace(vsix_url) = url {
                domain_targets.insert(plat, LockTargetDigest { sha256, vsix_url });
            }
        }
        Ok(Some(RefreshedLockEntry::Domain(LockEntry::Tier1(
            Tier1Lock::VerifiedPlatform {
                version,
                verified_at: Some(ctx.now),
                targets: domain_targets,
                manifest_facts: recorded_facts.map(Box::new),
                signature_status: recorded_sig,
            },
        ))))
    } else {
        // Astra A16 invariant: non-universal entries never declare flat top-level `sha256` or
        // `vsixUrl`, and `targets` keys are strictly concrete `HostPlatform` values.
        let mut raw_targets = BTreeMap::new();
        for (plat, sha256, url) in matched_targets {
            raw_targets.insert(
                plat.as_str().to_string(),
                RawLockTargetDigestDto {
                    sha256: sha256.into_inner(),
                    vsix_url: url.as_str().to_string(),
                },
            );
        }
        Ok(Some(RefreshedLockEntry::TestFixtureRaw(RawLockEntryDto {
            manifest_facts: recorded_facts,
            sha256: None,
            signature_status: recorded_sig,
            status: Some(LockEntryStatus::Verified),
            targets: Some(raw_targets),
            tier: 1,
            universal: Some(false),
            verified_at: Some(ctx.now.to_rfc3339_utc_secs()),
            version: Some(version.into_inner()),
            vsix_url: None,
        })))
    }
}

fn refresh_lockfile_with_request(req: &RefreshLockfileRequest<'_>) -> VspResult<ExitCode> {
    let original = fs::read(req.lock_path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", req.lock_path.display()))
    })?;
    let lock_label = req.lock_path.display().to_string();
    let manifest = parse_lockfile_manifest_bytes(&original, &lock_label)?;

    let lock_platforms: Vec<HostPlatform> = manifest
        .platforms
        .iter()
        .copied()
        .filter_map(|p| HostPlatform::try_from(p).ok())
        .collect();

    let mp_agent = build_marketplace_http_agent();
    let vsix_agent = build_vsix_http_agent(req.allow_test);
    let ctx = LockfileRefreshContext {
        mp_agent: &mp_agent,
        vsix_agent: &vsix_agent,
        api_url: req.api_url,
        effective_cache: if req.dry_run { None } else { req.cache_dir },
        allow_test: req.allow_test,
        accept_manifest_changes: req.accept_manifest_changes,
        verifier_bin: probe_vsix_signature_verifier(None),
        now: Rfc3339Timestamp::now_utc(),
        emit_stdout: !req.quiet && !req.json,
    };

    let mut refreshed_t1_universal: Vec<String> = Vec::new();
    let mut refreshed_t1_native: Vec<String> = Vec::new();
    let mut refreshed_t2: Vec<String> = Vec::new();
    let mut skipped_native: Vec<String> = Vec::new();

    let mut domain_extensions: BTreeMap<String, LockEntry> = BTreeMap::new();
    let mut raw_extensions: BTreeMap<String, RawLockEntryDto> = BTreeMap::new();
    let mut used_test_fixture_url = false;

    for (ext_id, entry) in &manifest.extensions {
        match entry {
            LockEntry::Tier1(
                t1 @ (Tier1Lock::VerifiedUniversal { .. }
                | Tier1Lock::PendingRefresh {
                    universal: Some(true),
                    ..
                }),
            ) => {
                let (prev_sha, prev_facts) = match t1 {
                    Tier1Lock::VerifiedUniversal {
                        digest,
                        manifest_facts,
                        ..
                    } => (Some(digest.sha256.as_str()), manifest_facts.as_deref()),
                    _ => (None, None),
                };
                match refresh_tier1_universal(&ctx, ext_id, prev_sha, prev_facts)? {
                    RefreshedLockEntry::Domain(updated) => {
                        raw_extensions.insert(ext_id.clone(), RawLockEntryDto::from(&updated));
                        domain_extensions.insert(ext_id.clone(), updated);
                    }
                    RefreshedLockEntry::TestFixtureRaw(raw) => {
                        used_test_fixture_url = true;
                        raw_extensions.insert(ext_id.clone(), raw);
                    }
                }
                refreshed_t1_universal.push(ext_id.clone());
            }
            LockEntry::Tier1(
                t1 @ (Tier1Lock::VerifiedPlatform { .. }
                | Tier1Lock::PendingRefresh {
                    universal: Some(false) | None,
                    ..
                }),
            ) => {
                let (prev_targets, prev_facts) = match t1 {
                    Tier1Lock::VerifiedPlatform {
                        targets,
                        manifest_facts,
                        ..
                    } => (Some(targets), manifest_facts.as_deref()),
                    _ => (None, None),
                };
                match refresh_tier1_platform(
                    &ctx,
                    ext_id,
                    &lock_platforms,
                    prev_targets,
                    prev_facts,
                )? {
                    Some(RefreshedLockEntry::Domain(updated)) => {
                        raw_extensions.insert(ext_id.clone(), RawLockEntryDto::from(&updated));
                        domain_extensions.insert(ext_id.clone(), updated);
                        refreshed_t1_native.push(ext_id.clone());
                    }
                    Some(RefreshedLockEntry::TestFixtureRaw(raw)) => {
                        used_test_fixture_url = true;
                        raw_extensions.insert(ext_id.clone(), raw);
                        refreshed_t1_native.push(ext_id.clone());
                    }
                    None => {
                        raw_extensions.insert(ext_id.clone(), RawLockEntryDto::from(entry));
                        domain_extensions.insert(ext_id.clone(), entry.clone());
                        skipped_native.push(ext_id.clone());
                    }
                }
            }
            LockEntry::Tier2(t2) => {
                let universal = match t2 {
                    Tier2Lock::Verified { universal, .. }
                    | Tier2Lock::PendingRefresh { universal } => *universal,
                };
                let versions =
                    query_marketplace_extension_versions(ctx.mp_agent, ext_id, ctx.api_url)?;
                let updated = if let Some(parsed_ver) = versions
                    .iter()
                    .filter(|v| !v.is_prerelease)
                    .find_map(|v| SemverVersion::parse(&v.version).ok())
                {
                    if ctx.emit_stdout {
                        write_stdout_line(&format!("locked Tier 2 {ext_id}@{parsed_ver}"))?;
                    }
                    refreshed_t2.push(ext_id.clone());
                    LockEntry::Tier2(Tier2Lock::Verified {
                        universal,
                        version: parsed_ver,
                        verified_at: Some(ctx.now),
                    })
                } else {
                    entry.clone()
                };
                raw_extensions.insert(ext_id.clone(), RawLockEntryDto::from(&updated));
                domain_extensions.insert(ext_id.clone(), updated);
            }
            LockEntry::Tier3 => {
                raw_extensions.insert(ext_id.clone(), RawLockEntryDto::from(entry));
                domain_extensions.insert(ext_id.clone(), LockEntry::Tier3);
            }
        }
    }

    let mut all_refreshed: Vec<String> = Vec::new();
    all_refreshed.extend(refreshed_t1_universal.iter().cloned());
    all_refreshed.extend(refreshed_t1_native.iter().cloned());
    all_refreshed.extend(refreshed_t2.iter().cloned());

    if !req.dry_run {
        let content = if used_test_fixture_url {
            let raw_out = RawLockfileDto {
                extensions: raw_extensions,
                note: manifest.note.clone(),
                pin_required: manifest.pin_required,
                platforms: manifest
                    .platforms
                    .iter()
                    .map(|p| p.as_str().to_string())
                    .collect(),
                version: manifest.version,
            };
            to_canonical_json_string(&raw_out)?
        } else {
            let updated_manifest = LockfileManifest {
                version: manifest.version,
                note: manifest.note.clone(),
                pin_required: manifest.pin_required,
                platforms: manifest.platforms.clone(),
                extensions: domain_extensions,
            };
            to_canonical_json_string(&updated_manifest)?
        };
        write_file_atomic(req.lock_path, content.as_bytes(), 0o644, true)?;

        // Reload through the real loader. A lock that the loader rejects must not stay on disk.
        if !req.allow_test {
            if let Err(err) = crate::schema_loader::load_schema_from_dir(req.catalog_root) {
                write_file_atomic(req.lock_path, &original, 0o644, true)?;
                return Err(VspError::Operational(format!(
                    "refreshed {} failed verification and was restored: {err}",
                    req.lock_path.display()
                )));
            }
        }
    }

    if req.json {
        let payload = DevPinsReportDto {
            count: all_refreshed.len(),
            dry_run: Some(req.dry_run),
            errors: None,
            path: Some(req.lock_path.display().to_string()),
            pending_tier1: None,
            pending_tier2: None,
            pin_required: None,
            refreshed: Some(all_refreshed),
            refreshed_tier1_platform_specific: Some(refreshed_t1_native),
            refreshed_tier1_universal: Some(refreshed_t1_universal),
            refreshed_tier2: Some(refreshed_t2),
            skipped_platform_specific: Some(skipped_native),
            source: None,
            status: if req.dry_run { "dry_run" } else { "refreshed" }.to_string(),
            strict_release_gate: None,
            verified: None,
        };
        write_stdout(&to_canonical_json_string(&payload)?)?;
    } else if !req.quiet {
        let verb = if req.dry_run { "Would write" } else { "Wrote" };
        write_stdout_line(&format!(
            "{verb} {} ({} Tier 1 universal, {} Tier 1 platform-specific, {} Tier 2 refreshed; {} platform-specific unchanged)",
            req.lock_path.display(),
            refreshed_t1_universal.len(),
            refreshed_t1_native.len(),
            refreshed_t2.len(),
            skipped_native.len()
        ))?;
    }
    Ok(ExitCode::Ok)
}

/// Validates (`--check`) or refreshes (`--refresh`) `vsp.lock.json` (v2.2 layout) or
/// `catalog/extension-pins.json` (legacy layout).
///
/// Forwards to [`run_dev_pins_with_options`] with `dry_run = false` and
/// `strict_release_gate = false`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if both `--check` and `--refresh` are set,
/// [`VspError::Operational`] on pin format violations, or [`VspError::IncompleteObservation`]
/// (exit `7`) if the Marketplace API fails during `--refresh`.
pub fn run_dev_pins(
    catalog: &WorkspaceCatalog,
    check: bool,
    refresh: bool,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    run_dev_pins_with_options(
        catalog,
        DevPinsOptions {
            check,
            refresh,
            strict_release_gate: false,
            dry_run: false,
            json,
            quiet,
        },
    )
}

/// Validates (`--check`) or refreshes (`--refresh`) `vsp.lock.json` or
/// `catalog/extension-pins.json` with explicit [`DevPinsOptions`] (supporting `dry_run` and
/// `strict_release_gate`).
///
/// When `opts.dry_run` is `true`, performs ZERO file writes and ZERO VSIX cache writes.
///
/// # Errors
///
/// Same as [`run_dev_pins`].
pub fn run_dev_pins_with_options(
    catalog: &WorkspaceCatalog,
    opts: DevPinsOptions,
) -> VspResult<ExitCode> {
    let action = opts.action()?;
    run_dev_pins_with_action(catalog, action, opts.json, opts.quiet)
}

/// Executes a pre-validated [`PinsAction`] against `vsp.lock.json` or
/// `catalog/extension-pins.json`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] when refreshing embedded defaults without `--catalog`,
/// [`VspError::Operational`] on manifest format errors, [`VspError::SafetyRefusal`] on unsafe
/// VSIX URLs, or [`VspError::IncompleteObservation`] (exit `7`) if Marketplace fails.
pub fn run_dev_pins_with_action(
    catalog: &WorkspaceCatalog,
    action: PinsAction,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    run_dev_pins_with_action_and_admission(catalog, action, false, json, quiet)
}

/// Executes a pre-validated [`PinsAction`] with explicit manifest-change acceptance control
/// (`--accept-manifest-changes`) during `--refresh`.
///
/// # Errors
///
/// Same as [`run_dev_pins_with_action`], plus [`VspError::SafetyRefusal`] (exit `5`) if a
/// refreshed VSIX adds unaccepted `extensionDependencies`/`extensionPack` members or fails
/// `vsce-sign` signature verification.
pub fn run_dev_pins_with_action_and_admission(
    catalog: &WorkspaceCatalog,
    action: PinsAction,
    accept_manifest_changes: bool,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    let settings = RuntimeSettings::from_env();

    match action {
        PinsAction::Refresh { dry_run } => {
            let pins_path = if let Some(path) = settings.pins_file_override.clone() {
                path
            } else {
                if catalog_is_embedded(catalog) {
                    return Err(VspError::UsageOrConfig(
                        "vsp dev pins --refresh requires --catalog <REPO_DIR> when using embedded defaults"
                            .to_string(),
                    ));
                }
                // A v2.2 catalog is locked by `vsp.lock.json`. Refresh that file: the
                // loader never reads `catalog/extension-pins.json` in this layout.
                let lock_path = catalog.root.join("vsp.lock.json");
                if lock_path.is_file() {
                    return refresh_lockfile(
                        &catalog.root,
                        &lock_path,
                        dry_run,
                        accept_manifest_changes,
                        json,
                        quiet,
                        &settings,
                    );
                }
                catalog.root.join("catalog/extension-pins.json")
            };

            let mut target_ids: BTreeSet<String> =
                DEFAULT_PIN_IDS.iter().map(|id| (*id).to_string()).collect();
            if let PinsLoadState::Loaded(existing) = &catalog.pins {
                for k in existing.pins.keys() {
                    target_ids.insert(k.to_ascii_lowercase());
                }
            }

            let api_url = settings.effective_marketplace_api_url();
            let allow_test = settings.allow_test_pin_urls;
            let mp_agent = build_marketplace_http_agent();
            let vsix_agent = build_vsix_http_agent(allow_test);
            let cache_dir = (!dry_run).then(|| settings.effective_vsix_cache_dir(None));
            let now = Rfc3339Timestamp::now_utc();
            let mut pins = BTreeMap::new();
            for ext_id in &target_ids {
                let mut pin =
                    query_marketplace_universal_pin_with_agent(&mp_agent, ext_id, api_url)?;
                let digest = download_and_cache_vsix_with_agent(
                    &vsix_agent,
                    pin.vsix_url_str(),
                    ext_id,
                    cache_dir.as_deref(),
                    allow_test,
                )?;
                let sha = Sha256Hex::try_new(digest)?;
                pin.sha256 = Some(sha);
                pin.verified_at = Some(now);
                if !quiet && !json {
                    write_stdout_line(&format!(
                        "pinned {}@{} ({})",
                        ext_id,
                        pin.version,
                        pin.sha256_str()
                    ))?;
                }
                pins.insert(ext_id.clone(), pin);
            }

            let loaded_pin_required = match &catalog.pins {
                PinsLoadState::Loaded(existing) => existing.pin_required,
                _ => false,
            };
            let manifest = ExtensionPinsManifest {
                version: 1,
                note: Some(
                    "Install-time verified SHA-256 VSIX pins for universal core/UX extensions. Refresh via vsp dev pins --refresh."
                        .to_string(),
                ),
                pin_required: loaded_pin_required,
                pins,
            };

            if !dry_run {
                let content = to_canonical_json_string(&manifest)?;
                write_file_atomic(&pins_path, content.as_bytes(), 0o644, true)?;
            }

            if json {
                let payload = DevPinsReportDto {
                    count: manifest.pins.len(),
                    dry_run: Some(dry_run),
                    errors: None,
                    path: Some(pins_path.display().to_string()),
                    pending_tier1: None,
                    pending_tier2: None,
                    pin_required: None,
                    refreshed: None,
                    refreshed_tier1_platform_specific: None,
                    refreshed_tier1_universal: None,
                    refreshed_tier2: None,
                    skipped_platform_specific: None,
                    source: None,
                    status: if dry_run { "dry_run" } else { "refreshed" }.to_string(),
                    strict_release_gate: None,
                    verified: None,
                };
                write_stdout(&to_canonical_json_string(&payload)?)?;
            } else if !quiet {
                let verb = if dry_run { "Would write" } else { "Wrote" };
                write_stdout_line(&format!("{verb} {}", pins_path.display()))?;
            }
            Ok(ExitCode::Ok)
        }
        PinsAction::Check {
            strict_release_gate,
        } => {
            // Default or `--check`: validate v2.2 `vsp.lock.json` when using v2.2 layout without an
            // explicit `ARTAGON_VSCODE_PINS_FILE` override; otherwise validate flat pins manifest.
            if catalog.is_v2_layout() && settings.pins_file_override.is_none() {
                return check_v2_lockfile(catalog, strict_release_gate, json, quiet);
            }

            match &catalog.pins {
                PinsLoadState::Loaded(manifest) => {
                    let mut errors = Vec::new();
                    for (k, pin) in &manifest.pins {
                        if k != &k.to_ascii_lowercase() {
                            errors.push(format!("non-lowercase pin key: {k}"));
                        }
                        if pin.sha256.is_none() {
                            errors.push(format!("invalid sha256 for pin {k}"));
                        }
                        if !pin
                            .vsix_url
                            .as_ref()
                            .is_some_and(PinVsixUrl::is_marketplace)
                        {
                            errors.push(format!(
                                "invalid vsix_url for pin {k}: {}",
                                redact_url_userinfo(pin.vsix_url_str())
                            ));
                        }
                    }

                    let source_label = settings.pins_file_override.as_ref().map_or_else(
                        || "catalog/extension-pins.json".to_string(),
                        |p| p.display().to_string(),
                    );
                    let passed = errors.is_empty();

                    if json {
                        let payload = DevPinsReportDto {
                            count: manifest.pins.len(),
                            dry_run: None,
                            errors: Some(errors),
                            path: None,
                            pending_tier1: None,
                            pending_tier2: None,
                            pin_required: Some(manifest.pin_required),
                            refreshed: None,
                            refreshed_tier1_platform_specific: None,
                            refreshed_tier1_universal: None,
                            refreshed_tier2: None,
                            skipped_platform_specific: None,
                            source: Some(source_label),
                            status: if passed { "ok" } else { "failed" }.to_string(),
                            strict_release_gate: None,
                            verified: None,
                        };
                        write_stdout(&to_canonical_json_string(&payload)?)?;
                    } else if passed {
                        if !quiet {
                            write_stdout_line(&format!(
                                "{source_label}: {} valid pinned extension(s)",
                                manifest.pins.len()
                            ))?;
                        }
                    } else {
                        for e in &errors {
                            eprintln!("FAILED: {e}");
                        }
                    }

                    if passed {
                        Ok(ExitCode::Ok)
                    } else {
                        Ok(ExitCode::Operational)
                    }
                }
                PinsLoadState::Missing(path) => Err(VspError::Operational(format!(
                    "missing extension pins manifest: {}",
                    path.display()
                ))),
                PinsLoadState::Invalid { path, error } => Err(VspError::Operational(format!(
                    "invalid extension pins manifest {}: {error}",
                    path.display()
                ))),
            }
        }
    }
}

fn check_v2_lockfile(
    catalog: &WorkspaceCatalog,
    strict_release_gate: bool,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    let lockfile = load_lockfile_strict(catalog)?.ok_or_else(|| {
        VspError::Operational("missing vsp.lock.json in v2.2 catalog".to_string())
    })?;

    let mut errors = Vec::new();
    let mut verified_count = 0usize;
    let mut pending_t1 = 0usize;
    let mut pending_t2 = 0usize;

    for (k, entry) in &lockfile.extensions {
        if k != &k.to_ascii_lowercase() {
            errors.push(format!("vsp.lock.json: non-lowercase key: {k}"));
        }
        match entry {
            LockEntry::Tier1(Tier1Lock::PendingRefresh { .. }) => {
                pending_t1 += 1;
                if strict_release_gate {
                    errors.push(format!(
                        "vsp.lock.json: Tier 1 entry '{k}' is pending_refresh (blocked by release gate)"
                    ));
                }
            }
            LockEntry::Tier1(
                Tier1Lock::VerifiedUniversal { .. } | Tier1Lock::VerifiedPlatform { .. },
            ) => {
                verified_count += 1;
            }
            LockEntry::Tier2(Tier2Lock::PendingRefresh { .. }) => {
                pending_t2 += 1;
                if strict_release_gate {
                    errors.push(format!(
                        "vsp.lock.json: Tier 2 entry '{k}' is pending_refresh / unpinned (blocked by release gate)"
                    ));
                }
            }
            LockEntry::Tier2(Tier2Lock::Verified { .. }) => {
                verified_count += 1;
            }
            LockEntry::Tier3 => {}
        }
    }

    let passed = errors.is_empty();
    if json {
        let payload = DevPinsReportDto {
            count: lockfile.extensions.len(),
            dry_run: None,
            errors: Some(errors),
            path: None,
            pending_tier1: Some(pending_t1),
            pending_tier2: Some(pending_t2),
            pin_required: Some(lockfile.pin_required),
            refreshed: None,
            refreshed_tier1_platform_specific: None,
            refreshed_tier1_universal: None,
            refreshed_tier2: None,
            skipped_platform_specific: None,
            source: Some("vsp.lock.json".to_string()),
            status: if passed { "ok" } else { "failed" }.to_string(),
            strict_release_gate: Some(strict_release_gate),
            verified: Some(verified_count),
        };
        write_stdout(&to_canonical_json_string(&payload)?)?;
    } else if passed {
        if !quiet {
            write_stdout_line(&format!(
                "vsp.lock.json: {} valid lock entry(ies) ({verified_count} verified, {pending_t1} pending Tier 1, {pending_t2} pending Tier 2)",
                lockfile.extensions.len()
            ))?;
        }
    } else {
        for e in &errors {
            eprintln!("FAILED: {e}");
        }
    }

    if passed {
        Ok(ExitCode::Ok)
    } else {
        Ok(ExitCode::Operational)
    }
}

/// Options for `vsp dev compat`.
#[derive(Debug, Clone, Default)]
pub struct CompatOptions {
    /// Audit all canonical profiles in the catalog.
    pub all: bool,
    /// Optional newline-separated or JSON array extensions file.
    pub extensions_file: Option<PathBuf>,
    /// Override detected VS Code semver (e.g. `1.147.0`).
    pub vscode_version: Option<String>,
    /// Specific profile names to audit.
    pub profiles: Vec<String>,
}

/// Alias for [`CompatOptions`] matching [`DevPinsOptions`], [`DevDocsOptions`], and
/// [`DevHooksOptions`].
pub type DevCompatOptions = CompatOptions;

/// Per-extension compatibility verdict emitted by `vsp dev compat --json`.
///
/// Serializes strictly to `"compatible"`, `"incompatible"`, or `"NOT_FOUND"` (matching
/// `compat-check.bats` jq assertions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum CompatStatus {
    /// Extension `engines.vscode` range matches the target VS Code version (`"compatible"`).
    #[serde(rename = "compatible")]
    Compatible,
    /// Extension `engines.vscode` range rejects the target VS Code version (`"incompatible"`).
    #[serde(rename = "incompatible")]
    Incompatible,
    /// Extension was missing from Marketplace or had no published versions (`"NOT_FOUND"`).
    #[serde(rename = "NOT_FOUND")]
    NotFound,
}

impl CompatStatus {
    /// Returns the exact wire string representation (`"compatible"`, `"incompatible"`, or
    /// `"NOT_FOUND"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::Incompatible => "incompatible",
            Self::NotFound => "NOT_FOUND",
        }
    }
}

impl fmt::Display for CompatStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for CompatStatus {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<&str> for CompatStatus {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for CompatStatus {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<CompatStatus> for &str {
    fn eq(&self, other: &CompatStatus) -> bool {
        *self == other.as_str()
    }
}

/// Nested `{ "id": "..." }` identifier sub-object inside VS Code `extensions.json` entries.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ExtensionIdentifierRef {
    /// Extension identifier (`publisher.name`).
    pub id: String,
}

/// Single element inside a JSON-array extensions file accepted by `vsp dev compat --extensions-file`.
///
/// Supports both plain string IDs (`"rust-lang.rust-analyzer"`) and VS Code `extensions.json`
/// objects (`{ "identifier": { "id": "rust-lang.rust-analyzer" } }`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum ExtensionsFileItem {
    /// Plain string extension identifier (`"publisher.name"`).
    Id(String),
    /// VS Code `extensions.json` object carrying `identifier.id`.
    Record {
        /// Identifier sub-object carrying `id`.
        identifier: ExtensionIdentifierRef,
    },
}

impl ExtensionsFileItem {
    /// Returns the extension identifier string carried by this item.
    #[must_use]
    pub fn extension_id(&self) -> &str {
        match self {
            Self::Id(id) => id.as_str(),
            Self::Record { identifier } => identifier.id.as_str(),
        }
    }
}

/// Single audited extension entry emitted by `vsp dev compat --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatEntry {
    /// Extension identifier (`publisher.name`).
    pub id: String,
    /// Audit status (`compatible`, `incompatible`, or `NOT_FOUND`).
    pub status: CompatStatus,
    /// Selected Marketplace version, if found.
    pub version: Option<String>,
    /// Declared `engines.vscode` range, if found.
    pub engine: Option<String>,
    /// Whether the selected version is a pre-release.
    pub prerelease: bool,
}

/// Summary counts for `vsp dev compat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatSummary {
    /// Total unique extension IDs audited.
    pub total: usize,
    /// Number of compatible extensions.
    pub compatible: usize,
    /// Number of incompatible extensions.
    pub incompatible: usize,
    /// Number of extensions missing from Marketplace.
    pub not_found: usize,
}

/// Complete structured report emitted by `vsp dev compat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatReport {
    /// Target VS Code semver evaluated against.
    pub vscode_version: String,
    /// Aggregate summary counts.
    pub summary: CompatSummary,
    /// Per-extension compatibility findings.
    pub extensions: Vec<CompatEntry>,
}

/// Executes `vsp dev compat` against the VS Code Marketplace API.
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`): unknown profile or missing extensions file.
/// - [`VspError::IncompleteObservation`] (exit `7`): unable to determine VS Code version or
///   Marketplace verification unavailable.
pub fn run_dev_compat(
    catalog: &WorkspaceCatalog,
    opts: &CompatOptions,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    let vscode_ver = resolve_target_vscode_version(catalog, opts.vscode_version.as_deref())?;
    let audit_ids = collect_compat_extension_ids(catalog, opts)?;

    let settings = RuntimeSettings::from_env();
    let api_url = settings.effective_marketplace_api_url();
    let agent = build_marketplace_http_agent();

    let mut mp_extensions: Vec<MarketplaceExtension> = Vec::new();
    for chunk in audit_ids.chunks(40) {
        let request = ExtensionQueryRequest::for_compat_batch(chunk, FLAGS_COMPAT_LATEST);
        let resp = post_extension_query(&agent, api_url, &request, "compat batch")?;
        let arr = resp.first_result_extensions()?;
        mp_extensions.extend_from_slice(arr);
    }

    let mut entries = Vec::with_capacity(audit_ids.len());
    let mut compatible = 0usize;
    let mut incompatible = 0usize;
    let mut not_found = 0usize;

    for id in &audit_ids {
        let Some(ext_obj) = mp_extensions.iter().find(|ext| ext.matches_id(id)) else {
            not_found += 1;
            entries.push(CompatEntry {
                id: id.clone(),
                status: CompatStatus::NotFound,
                version: None,
                engine: None,
                prerelease: false,
            });
            continue;
        };

        let Some(mut selected) = ext_obj.pick_compat_version(id)? else {
            not_found += 1;
            entries.push(CompatEntry {
                id: id.clone(),
                status: CompatStatus::NotFound,
                version: None,
                engine: None,
                prerelease: false,
            });
            continue;
        };

        if selected.prerelease {
            let fb_req = ExtensionQueryRequest::for_compat_batch(
                std::slice::from_ref(id),
                FLAGS_COMPAT_ALL_VERSIONS,
            );
            let fb_resp =
                post_extension_query(&agent, api_url, &fb_req, &format!("compat '{id}'"))?;
            let fb_ext = fb_resp.find_extension(id)?.ok_or_else(|| {
                VspError::IncompleteObservation(format!(
                    "compat: verification unavailable for '{id}' (missing stable history)"
                ))
            })?;
            if let Some(fb_selected) = fb_ext.pick_compat_version(id)? {
                if !fb_selected.prerelease {
                    selected = fb_selected;
                }
            }
        }

        let is_compat = semver_satisfies(&vscode_ver, &selected.engine);
        let status = if is_compat {
            compatible += 1;
            CompatStatus::Compatible
        } else {
            incompatible += 1;
            CompatStatus::Incompatible
        };
        entries.push(CompatEntry {
            id: id.clone(),
            status,
            version: Some(selected.version),
            engine: Some(selected.engine),
            prerelease: selected.prerelease,
        });
    }

    let report = CompatReport {
        vscode_version: vscode_ver,
        summary: CompatSummary {
            total: audit_ids.len(),
            compatible,
            incompatible,
            not_found,
        },
        extensions: entries,
    };

    if json {
        write_stdout(&to_canonical_json_string(&report)?)?;
    } else if !quiet {
        write_stdout_line(&format!(
            "VS Code version: {} | total={} compatible={} incompatible={} not_found={}",
            report.vscode_version,
            report.summary.total,
            report.summary.compatible,
            report.summary.incompatible,
            report.summary.not_found
        ))?;
        for item in &report.extensions {
            if item.status != CompatStatus::Compatible {
                eprintln!(
                    "  {}: {} (version={}, engine={})",
                    item.status,
                    item.id,
                    item.version.as_deref().unwrap_or("none"),
                    item.engine.as_deref().unwrap_or("none")
                );
            }
        }
    }

    if report.summary.incompatible > 0 || report.summary.not_found > 0 {
        Ok(ExitCode::Operational)
    } else {
        Ok(ExitCode::Ok)
    }
}

fn resolve_target_vscode_version(
    catalog: &WorkspaceCatalog,
    override_ver: Option<&str>,
) -> VspResult<String> {
    if let Some(raw) = override_ver {
        return parse_clean_semver(raw);
    }
    if let Some(code_bin) = find_code_binary() {
        let mut cmd = Command::new(&code_bin);
        cmd.arg("--version");
        if let Ok(out) = run_code_command(&mut cmd, "code --version") {
            if out.success {
                if let Some(first) = out.stdout.lines().next() {
                    if let Ok(clean) = parse_clean_semver(first.trim()) {
                        return Ok(clean);
                    }
                }
            }
        }
    }
    if let Some(scopes) = &catalog.setting_scopes {
        if let Ok(clean) = parse_clean_semver(scopes.vscode_version.as_str()) {
            return Ok(clean);
        }
    }
    Err(VspError::IncompleteObservation(
        "compat: unable to determine VS Code version (install 'code' or pass --vscode-version)"
            .to_string(),
    ))
}

fn parse_clean_semver(raw: &str) -> VspResult<String> {
    CleanSemver::parse(raw)
        .map(|ver| ver.to_string())
        .map_err(VspError::from)
}

fn collect_compat_extension_ids(
    catalog: &WorkspaceCatalog,
    opts: &CompatOptions,
) -> VspResult<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut ids = Vec::new();
    let mut push_ci = |id: &str| {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            ids.push(trimmed.to_string());
        }
    };

    if let Some(file) = &opts.extensions_file {
        if !file.is_file() {
            return Err(VspError::TargetMissing(format!(
                "extensions file not found: {}",
                file.display()
            )));
        }
        let raw = fs::read_to_string(file).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", file.display()))
        })?;
        if let Ok(items) = serde_json::from_str::<Vec<ExtensionsFileItem>>(&raw) {
            for item in items {
                push_ci(item.extension_id());
            }
        } else {
            for line in raw.lines() {
                let no_comment = line.split('#').next().unwrap_or("").trim();
                push_ci(no_comment);
            }
        }
    }

    let target_profiles: Vec<String> =
        if opts.all || (opts.profiles.is_empty() && opts.extensions_file.is_none()) {
            catalog.profiles.keys().cloned().collect()
        } else {
            opts.profiles.clone()
        };

    for prof in &target_profiles {
        if !catalog.profiles.contains_key(prof) {
            return Err(VspError::TargetMissing(format!("unknown profile '{prof}'")));
        }
        let resolved =
            resolve_profile_recipe(catalog, prof, &[], &[], Some(UxPreset::Default), None)?;
        let exts = compile_profile_extensions(catalog, &resolved)?;
        for entry in exts {
            push_ci(&entry.identifier.id);
        }
    }

    Ok(ids)
}

/// Evaluates whether `vscode_ver` (`major.minor.patch`) satisfies a VS Code `engines.vscode`
/// semver range expression via [`semver::Version`] and [`semver::VersionReq`] (supporting `||`,
/// space-AND clauses, `^`, `~`, `>=`, `<=`, `>`, `<`, `=`, bare exact versions, `*`, and `x`/`X`
/// wildcards).
#[must_use]
pub fn semver_satisfies(vscode_ver: &str, range: &str) -> bool {
    let trimmed = range.trim();
    if trimmed.is_empty() || matches!(trimmed, "*" | "x" | "X") {
        return true;
    }
    let clean_ver = vscode_ver
        .trim()
        .trim_start_matches('v')
        .split('-')
        .next()
        .unwrap_or("");
    let Ok(ver) = semver::Version::parse(clean_ver) else {
        return false;
    };

    // Collapse whitespace immediately following operators (e.g. `>= 1.80.0` -> `>=1.80.0`).
    let mut norm = trimmed.to_string();
    for op in [">=", "<=", ">", "<", "^", "~", "="] {
        let pat = format!("{op} ");
        while norm.contains(&pat) {
            norm = norm.replace(&pat, op);
        }
    }

    norm.split("||").any(|branch| {
        let clauses: Vec<String> = branch
            .split_whitespace()
            .filter_map(normalize_vscode_semver_clause)
            .collect();
        let raw_count = branch.split_whitespace().count();
        if raw_count == 0 || clauses.len() != raw_count {
            return false;
        }
        semver::VersionReq::parse(&clauses.join(", ")).is_ok_and(|req| req.matches(&ver))
    })
}

/// Normalizes a single VS Code / npm comparator token into [`semver::VersionReq`] syntax.
fn normalize_vscode_semver_clause(raw: &str) -> Option<String> {
    let clause = raw.trim();
    if clause.is_empty() {
        return None;
    }
    if matches!(clause, "*" | "x" | "X") {
        return Some("*".to_string());
    }
    let (op, rest) = [">=", "<=", ">", "<", "^", "~", "="]
        .into_iter()
        .find_map(|prefix| clause.strip_prefix(prefix).map(|r| (prefix, r)))
        .unwrap_or(("", clause));

    let body = rest.trim_start_matches('v').split('-').next().unwrap_or("");
    if body.is_empty() {
        return None;
    }
    if matches!(body, "*" | "x" | "X") {
        return Some("*".to_string());
    }

    let has_wild = body.split('.').any(|p| matches!(p, "*" | "x" | "X"));
    if op.is_empty() {
        if has_wild {
            Some(body.to_string())
        } else if body.split('.').count() == 3 {
            // Bare `1.80.0` in VS Code / npm means exact match, whereas Cargo's VersionReq
            // treats bare `1.80.0` as caret `^1.80.0`.
            Some(format!("={body}"))
        } else {
            // Partial bare version (`1` or `1.80`) means wildcard (`1.*` / `1.80.*`).
            Some(format!("{body}.*"))
        }
    } else if op == "=" && has_wild {
        Some(body.to_string())
    } else {
        Some(format!("{op}{body}"))
    }
}

/// Checks (`--check`, default) or updates (`--write`) both:
/// 1. The Rust docs policy sentinel block (`<!-- BEGIN/END RUST-DOCS-POLICY -->`) extracted
///    from §12 of `docs/rust.md` across `AGENTS.md`, `CLAUDE.md`, `CODEX.md`, and `GEMINI.md`.
/// 2. The generated Profile & Pack Matrix sentinel block (`<!-- BEGIN/END GENERATED-MATRIX -->`)
///    in `README.md`.
///
/// Forwards to [`run_dev_docs_with_options`] with `dry_run = false`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if both `--check` and `--write` are specified, or
/// [`VspError::Operational`] on missing source files or malformed marker pairs.
pub fn run_dev_docs(
    catalog: &WorkspaceCatalog,
    check: bool,
    write: bool,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    run_dev_docs_with_options(
        catalog,
        DevDocsOptions {
            check,
            write,
            dry_run: false,
            json,
            quiet,
        },
    )
}

/// Checks or updates repository documentation blocks with explicit [`DevDocsOptions`].
///
/// When `opts.dry_run` is `true`, performs ZERO file writes while reporting every file that
/// would be updated.
///
/// # Errors
///
/// Same as [`run_dev_docs`].
pub fn run_dev_docs_with_options(
    catalog: &WorkspaceCatalog,
    opts: DevDocsOptions,
) -> VspResult<ExitCode> {
    let action = opts.action()?;
    run_dev_docs_with_action(catalog, action, opts.json, opts.quiet)
}

/// Executes a pre-validated [`DocsAction`] against repository documentation sentinel blocks.
///
/// # Errors
///
/// Returns [`VspError::Operational`] on missing source files or malformed marker pairs.
pub fn run_dev_docs_with_action(
    catalog: &WorkspaceCatalog,
    action: DocsAction,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    let (write_mode, dry_run) = match action {
        DocsAction::Check => (false, false),
        DocsAction::Write { dry_run } => (true, dry_run),
    };
    let should_write = write_mode && !dry_run;
    let mut drifts = Vec::new();
    let mut updated = Vec::new();
    let docs_root = if catalog_is_embedded(catalog) {
        crate::schema_loader::resolve_repo_dir(None)?
    } else {
        catalog.root.clone()
    };

    let rust_doc_path = docs_root.join("docs/rust.md");
    let readme_path = docs_root.join("README.md");
    for (label, path) in [
        ("docs/rust.md", &rust_doc_path),
        ("README.md", &readme_path),
    ] {
        if !path.is_file() {
            return Err(VspError::Operational(format!(
                "vsp dev docs: required source {label} is missing in {}",
                docs_root.display()
            )));
        }
    }

    // 1. Rust docs policy sentinel sync/check across agent docs.
    if rust_doc_path.is_file() {
        let policy_body = extract_rust_policy_block(&rust_doc_path)?;
        let expected_block = format!("{RUST_POLICY_BEGIN}\n{policy_body}\n{RUST_POLICY_END}");

        if write_mode {
            for rel in AGENT_DOC_FILES {
                let target = docs_root.join(rel);
                if target.is_file() {
                    let content = fs::read_to_string(&target).map_err(|err| {
                        VspError::Operational(format!("failed to read {}: {err}", target.display()))
                    })?;
                    if let MarkerState::Malformed(reason) =
                        inspect_marker_pair(&content, RUST_POLICY_BEGIN, RUST_POLICY_END)
                    {
                        return Err(VspError::Operational(format!(
                            "{}: {reason}; refusing to rewrite",
                            target.display()
                        )));
                    }
                }
            }
        }

        for rel in AGENT_DOC_FILES {
            let target = docs_root.join(rel);
            if !target.is_file() {
                if write_mode {
                    if should_write {
                        let out = format!("{expected_block}\n");
                        write_file_atomic(&target, out.as_bytes(), 0o644, false)?;
                    }
                    updated.push((*rel).to_string());
                } else {
                    drifts.push(format!("{rel} missing"));
                }
                continue;
            }
            let content = fs::read_to_string(&target).map_err(|err| {
                VspError::Operational(format!("failed to read {}: {err}", target.display()))
            })?;
            match inspect_marker_pair(&content, RUST_POLICY_BEGIN, RUST_POLICY_END) {
                MarkerState::Valid(current_block) => {
                    if current_block != expected_block {
                        if write_mode {
                            if should_write {
                                let new_content = replace_marker_block(
                                    &content,
                                    RUST_POLICY_BEGIN,
                                    RUST_POLICY_END,
                                    &expected_block,
                                );
                                write_file_atomic(&target, new_content.as_bytes(), 0o644, false)?;
                            }
                            updated.push((*rel).to_string());
                        } else {
                            drifts.push(format!(
                                "{rel} RUST-DOCS-POLICY block out of sync with docs/rust.md §12"
                            ));
                        }
                    }
                }
                MarkerState::None => {
                    if write_mode {
                        if should_write {
                            let mut new_content = content;
                            if !new_content.ends_with('\n') {
                                new_content.push('\n');
                            }
                            new_content.push('\n');
                            new_content.push_str(&expected_block);
                            new_content.push('\n');
                            write_file_atomic(&target, new_content.as_bytes(), 0o644, false)?;
                        }
                        updated.push((*rel).to_string());
                    } else {
                        drifts.push(format!("{rel} lacks RUST-DOCS-POLICY sentinels"));
                    }
                }
                MarkerState::Malformed(reason) => {
                    drifts.push(format!("{rel}: {reason}"));
                }
            }
        }
    }

    // 2. README.md generated matrix block sync/check.
    if readme_path.is_file() {
        let expected_matrix = render_readme_matrix_block(catalog)?;
        let readme_content = fs::read_to_string(&readme_path).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", readme_path.display()))
        })?;
        match inspect_marker_pair(&readme_content, README_MATRIX_BEGIN, README_MATRIX_END) {
            MarkerState::Valid(current_block) => {
                if current_block != expected_matrix {
                    if write_mode {
                        if should_write {
                            let new_content = replace_marker_block(
                                &readme_content,
                                README_MATRIX_BEGIN,
                                README_MATRIX_END,
                                &expected_matrix,
                            );
                            write_file_atomic(&readme_path, new_content.as_bytes(), 0o644, false)?;
                        }
                        updated.push("README.md".to_string());
                    } else {
                        drifts.push("README.md GENERATED-MATRIX block is out of sync".to_string());
                    }
                }
            }
            MarkerState::None => {
                drifts.push("README.md lacks BEGIN/END GENERATED-MATRIX sentinels".to_string());
            }
            MarkerState::Malformed(reason) => {
                drifts.push(format!("README.md: {reason}"));
            }
        }
    }

    let mode_label = match action {
        DocsAction::Check => "check",
        DocsAction::Write { dry_run: false } => "write",
        DocsAction::Write { dry_run: true } => "dry_run",
    };
    let in_sync = drifts.is_empty();

    if json {
        let payload = DevDocsReportDto {
            drifts,
            dry_run,
            in_sync,
            mode: mode_label.to_string(),
            updated,
        };
        write_stdout(&to_canonical_json_string(&payload)?)?;
    } else if !quiet {
        if write_mode {
            if updated.is_empty() {
                write_stdout_line("ok: all docs already in sync")?;
            } else if dry_run {
                write_stdout_line(&format!("would update: {}", updated.join(", ")))?;
            } else {
                write_stdout_line(&format!("updated: {}", updated.join(", ")))?;
            }
        } else if in_sync {
            write_stdout_line("ok: RUST-DOCS-POLICY and README.md matrix blocks are in sync")?;
        } else {
            for d in &drifts {
                eprintln!("drift: {d}");
            }
        }
    }

    if in_sync {
        Ok(ExitCode::Ok)
    } else {
        Ok(ExitCode::Operational)
    }
}

fn write_stderr_line_checked(text: &str) -> VspResult<()> {
    match io::stderr().write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(VspError::Operational(format!(
            "failed to write to stderr: {err}"
        ))),
    }
}

fn validate_golden_target_path(repo_root: &Path, rel_path: &str) -> VspResult<()> {
    let mut current = repo_root.to_path_buf();
    for part in rel_path.split('/').filter(|p| !p.is_empty()) {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(VspError::SafetyRefusal(format!(
                        "vsp dev golden: refusing to traverse or write through symlink: {}",
                        current.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(VspError::Operational(format!(
                    "vsp dev golden: failed to inspect {}: {err}",
                    current.display()
                )));
            }
        }
    }

    let path = repo_root.join(rel_path);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(VspError::SafetyRefusal(format!(
                    "vsp dev golden: refusing to write through symlink: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                return Err(VspError::Operational(format!(
                    "vsp dev golden: target path is a directory, not a regular file: {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(VspError::Operational(format!(
            "vsp dev golden: failed to inspect {}: {err}",
            path.display()
        ))),
    }
}

fn format_digest_pair(pair: &GoldenDigestPair) -> String {
    format!(
        "{} -> {}",
        pair.expected.as_deref().unwrap_or("<missing>"),
        pair.actual.as_deref().unwrap_or("<removed>")
    )
}

fn format_golden_preset_diff(diff: &GoldenPresetDiff, prefix: &str) -> String {
    let mut out = String::new();
    if diff.affected_aliases.is_empty() {
        let _ = writeln!(out, "{prefix}: preset '{}'", diff.preset);
    } else {
        let _ = writeln!(
            out,
            "{prefix}: preset '{}' (aliases: {})",
            diff.preset,
            diff.affected_aliases.join(", ")
        );
    }
    if let Some(ref pair) = diff.settings_digest {
        let _ = writeln!(out, "  merged_settings: {}", format_digest_pair(pair));
    }
    if let Some(ref pair) = diff.extensions_digest {
        let _ = writeln!(out, "  profile_extensions: {}", format_digest_pair(pair));
    }
    if let Some(ref pair) = diff.bundle_digest {
        let _ = writeln!(out, "  canonical_bundle: {}", format_digest_pair(pair));
    }

    if !diff.baseline_verified {
        let _ = writeln!(
            out,
            "  key diff unavailable (no verified baseline snapshot matching expected digest)"
        );
        return out;
    }

    if !diff.setting_diffs.is_empty() {
        let _ = writeln!(out, "  settings:");
        for s in &diff.setting_diffs {
            match s.kind {
                GoldenChangeKind::Added => {
                    let after = s
                        .after
                        .as_ref()
                        .map_or_else(|| "null".to_string(), ToString::to_string);
                    let _ = writeln!(out, "    + {}: {after}", s.key);
                }
                GoldenChangeKind::Removed => {
                    let before = s
                        .before
                        .as_ref()
                        .map_or_else(|| "null".to_string(), ToString::to_string);
                    let _ = writeln!(out, "    - {}: {before}", s.key);
                }
                GoldenChangeKind::Changed => {
                    let before = s
                        .before
                        .as_ref()
                        .map_or_else(|| "null".to_string(), ToString::to_string);
                    let after = s
                        .after
                        .as_ref()
                        .map_or_else(|| "null".to_string(), ToString::to_string);
                    let _ = writeln!(out, "    ~ {}: {before} -> {after}", s.key);
                }
            }
        }
    }

    if !diff.extensions_added.is_empty()
        || !diff.extensions_removed.is_empty()
        || diff.extensions_reordered
    {
        let _ = writeln!(out, "  extensions:");
        for ext in &diff.extensions_added {
            let _ = writeln!(out, "    + {ext}");
        }
        for ext in &diff.extensions_removed {
            let _ = writeln!(out, "    - {ext}");
        }
        if diff.extensions_reordered {
            let _ = writeln!(out, "    ~ extension order changed");
        }
    }

    out
}

/// Checks (`--check`) or atomically regenerates (`--write`) `v2_1_golden_sha256.json` and
/// its companion resolved baseline snapshot `v2_1_golden_baseline.json`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] (exit `4`) if both `check` and `write` are `true`,
/// [`VspError::SafetyRefusal`] (exit `5`) if a fixture path is a symlink during `--write`,
/// or [`VspError::Operational`] (exit `1`) on missing/malformed fixtures or filesystem errors.
pub fn run_dev_golden(
    catalog: &WorkspaceCatalog,
    check: bool,
    write: bool,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    run_dev_golden_with_options(
        catalog,
        DevGoldenOptions {
            check,
            write,
            dry_run: false,
            json,
            quiet,
        },
    )
}

/// Checks or regenerates golden SHA-256 fixtures with explicit [`DevGoldenOptions`].
///
/// When `opts.dry_run` is `true` with `opts.write`, performs ZERO file writes while reporting
/// every moved digest, per-preset key diff, and planned file update.
///
/// # Errors
///
/// Same as [`run_dev_golden`].
pub fn run_dev_golden_with_options(
    catalog: &WorkspaceCatalog,
    opts: DevGoldenOptions,
) -> VspResult<ExitCode> {
    let action = opts.action()?;
    run_dev_golden_with_action(catalog, action, opts.json, opts.quiet)
}

/// Executes a pre-validated [`GoldenAction`] against the repository golden fixtures.
///
/// Preserves the 15 canonical preset + 22 legacy alias parity contract, verifies prior
/// resolved baseline bytes by SHA-256 before reporting key-level diffs, and writes updated
/// fixtures atomically via [`write_file_atomic`].
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if a fixture target is a symlink during
/// `--write`, or [`VspError::Operational`] (exit `1`) on missing/malformed golden fixtures,
/// compilation failures, or filesystem errors.
pub fn run_dev_golden_with_action(
    catalog: &WorkspaceCatalog,
    action: GoldenAction,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    let (write_mode, dry_run) = match action {
        GoldenAction::Check => (false, false),
        GoldenAction::Write { dry_run } => (true, dry_run),
    };
    let should_write = write_mode && !dry_run;

    let repo_root = if catalog_is_embedded(catalog) {
        crate::schema_loader::resolve_repo_dir(None)?
    } else {
        catalog.root.clone()
    };

    let fixture_path = repo_root.join(GOLDEN_FIXTURE_REL_PATH);
    let baseline_path = repo_root.join(GOLDEN_BASELINE_REL_PATH);

    // 1. Read existing golden SHA-256 oracle fixture.
    let existing_fixture_raw = match fs::read_to_string(&fixture_path) {
        Ok(raw) => Some(raw),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !write_mode {
                return Err(VspError::Operational(format!(
                    "vsp dev golden: required golden fixture {GOLDEN_FIXTURE_REL_PATH} is missing in {}",
                    repo_root.display()
                )));
            }
            None
        }
        Err(err) => {
            return Err(VspError::Operational(format!(
                "vsp dev golden: failed to read {}: {err}",
                fixture_path.display()
            )));
        }
    };

    let existing_oracle: Option<GoldenOracleFixture> = match &existing_fixture_raw {
        Some(raw) => {
            let parsed: GoldenOracleFixture = serde_json::from_str(raw).map_err(|err| {
                VspError::Operational(format!(
                    "vsp dev golden: failed to parse {}: {err}",
                    fixture_path.display()
                ))
            })?;
            if parsed.version != 1 {
                return Err(VspError::Operational(format!(
                    "vsp dev golden: unsupported fixture schema version {} in {} (expected 1)",
                    parsed.version,
                    fixture_path.display()
                )));
            }
            Some(parsed)
        }
        None => None,
    };

    // 2. Read companion trusted resolved baseline snapshot, if present.
    let (existing_baseline_raw, existing_baseline, baseline_parse_error) =
        match fs::read_to_string(&baseline_path) {
            Ok(raw) => match serde_json::from_str::<GoldenBaselineSnapshot>(&raw) {
                Ok(parsed) if parsed.version == 1 => (Some(raw), Some(parsed), None),
                Ok(parsed) => (
                    Some(raw),
                    None,
                    Some(format!(
                        "unsupported baseline schema version {} (expected 1)",
                        parsed.version
                    )),
                ),
                Err(err) => (Some(raw), None, Some(err.to_string())),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => (None, None, None),
            Err(err) => {
                return Err(VspError::Operational(format!(
                    "vsp dev golden: failed to read {}: {err}",
                    baseline_path.display()
                )));
            }
        };

    // 3. Compile fresh golden snapshot (preserving existing version/source_commit/note metadata).
    let compiled = compile_golden_snapshot(catalog, existing_oracle.as_ref())?;
    let expected_fixture_json = to_canonical_json_string(&compiled.fixture)?;
    let expected_baseline_json = to_canonical_json_string(&compiled.baseline)?;

    // 4. Compare compiled snapshot against existing oracle & verified prior resolved bytes.
    let mut diff_report = if let Some(ref expected) = existing_oracle {
        let initial = compare_golden_oracle(expected, &compiled, existing_baseline.as_ref(), None)?;
        let needs_embedded_fallback = existing_baseline_raw.is_none()
            && initial.preset_diffs.iter().any(|d| !d.baseline_verified);
        if needs_embedded_fallback {
            let embedded_baseline = crate::schema_loader::load_embedded()
                .ok()
                .and_then(|emb| compile_golden_snapshot(&emb, None).ok())
                .map(|c| c.baseline);
            compare_golden_oracle(
                expected,
                &compiled,
                existing_baseline.as_ref(),
                embedded_baseline.as_ref(),
            )?
        } else {
            initial
        }
    } else {
        GoldenDiffReport {
            drifts: vec![format!("{GOLDEN_FIXTURE_REL_PATH} missing")],
            ..GoldenDiffReport::default()
        }
    };

    if let Some(parse_err) = baseline_parse_error {
        diff_report.drifts.push(format!(
            "{GOLDEN_BASELINE_REL_PATH} is invalid JSON: {parse_err}"
        ));
    }

    // Catch non-canonical formatting/key-ordering drift when all semantic digests match.
    if diff_report.is_clean() {
        if let Some(ref raw) = existing_fixture_raw {
            if raw != &expected_fixture_json {
                diff_report.drifts.push(format!(
                    "{GOLDEN_FIXTURE_REL_PATH} formatting or key order is non-canonical"
                ));
            }
        }
        if let Some(ref raw) = existing_baseline_raw {
            if raw != &expected_baseline_json {
                diff_report.drifts.push(format!(
                    "{GOLDEN_BASELINE_REL_PATH} is out of sync with {GOLDEN_FIXTURE_REL_PATH}"
                ));
            }
        }
    }

    // 5. Perform atomic writes when `--write` is active (and not `--dry-run`).
    let mut updated = Vec::new();
    if write_mode {
        if existing_fixture_raw.as_deref() != Some(expected_fixture_json.as_str()) {
            updated.push(GOLDEN_FIXTURE_REL_PATH.to_string());
        }
        if existing_baseline_raw.as_deref() != Some(expected_baseline_json.as_str()) {
            updated.push(GOLDEN_BASELINE_REL_PATH.to_string());
        }

        if should_write {
            // Validate both target paths (and their parent components under `repo_root`)
            // before mutating either file so a symlink or directory collision leaves both
            // files untouched.
            validate_golden_target_path(&repo_root, GOLDEN_FIXTURE_REL_PATH)?;
            validate_golden_target_path(&repo_root, GOLDEN_BASELINE_REL_PATH)?;

            // Stage and atomically rename the companion baseline first, then the primary
            // SHA-256 fixture; an interrupted write leaves `v2_1_golden_sha256.json` intact.
            write_file_atomic(
                &baseline_path,
                expected_baseline_json.as_bytes(),
                0o644,
                true,
            )?;
            write_file_atomic(&fixture_path, expected_fixture_json.as_bytes(), 0o644, true)?;
        }
    }

    let mode_label = match action {
        GoldenAction::Check => "check",
        GoldenAction::Write { dry_run: false } => "write",
        GoldenAction::Write { dry_run: true } => "dry_run",
    };
    let in_sync = match action {
        GoldenAction::Check => diff_report.is_clean(),
        GoldenAction::Write { dry_run: false } => true,
        GoldenAction::Write { dry_run: true } => diff_report.is_clean() && updated.is_empty(),
    };

    if json {
        let payload = DevGoldenReportDto {
            aggregate_diffs: diff_report.aggregate_diffs,
            baseline_path: GOLDEN_BASELINE_REL_PATH.to_string(),
            drifts: diff_report.drifts,
            dry_run,
            fixture_path: GOLDEN_FIXTURE_REL_PATH.to_string(),
            in_sync,
            mode: mode_label.to_string(),
            preset_diffs: diff_report.preset_diffs,
            updated,
        };
        write_stdout(&to_canonical_json_string(&payload)?)?;
    } else if !quiet {
        if write_mode {
            let mut out = String::new();
            let prefix = if dry_run {
                "would re-baseline"
            } else {
                "re-baselined"
            };
            for p_diff in &diff_report.preset_diffs {
                out.push_str(&format_golden_preset_diff(p_diff, prefix));
            }
            for agg in &diff_report.aggregate_diffs {
                let _ = writeln!(
                    out,
                    "{prefix}: aggregate {}: {} -> {}",
                    agg.name, agg.expected, agg.actual
                );
            }
            for drift in &diff_report.drifts {
                let _ = writeln!(out, "{prefix}: {drift}");
            }
            if updated.is_empty() {
                let _ = writeln!(
                    out,
                    "ok: golden fixture already in sync ({} canonical presets, {} legacy aliases, {} dist digests)",
                    compiled.fixture.counts.canonical_bundles,
                    compiled.fixture.counts.legacy_aliases,
                    compiled.fixture.counts.dist_sha256sums
                );
            } else if dry_run {
                let _ = writeln!(out, "would update: {}", updated.join(", "));
            } else {
                let _ = writeln!(out, "updated: {}", updated.join(", "));
            }
            write_stdout(&out)?;
        } else if in_sync {
            write_stdout(&format!(
                "ok: golden fixture is in sync ({} canonical presets, {} legacy aliases, {} dist digests)\n",
                compiled.fixture.counts.canonical_bundles,
                compiled.fixture.counts.legacy_aliases,
                compiled.fixture.counts.dist_sha256sums
            ))?;
        } else {
            let mut err_out = String::new();
            for p_diff in &diff_report.preset_diffs {
                err_out.push_str(&format_golden_preset_diff(p_diff, "drift"));
            }
            for agg in &diff_report.aggregate_diffs {
                let _ = writeln!(
                    err_out,
                    "drift: aggregate {}: {} -> {}",
                    agg.name, agg.expected, agg.actual
                );
            }
            for drift in &diff_report.drifts {
                let _ = writeln!(err_out, "drift: {drift}");
            }
            let _ = writeln!(
                err_out,
                "run `vsp --catalog . dev golden --write` to re-baseline after reviewing the diff above"
            );
            write_stderr_line_checked(&err_out)?;
        }
    }

    if write_mode || in_sync {
        Ok(ExitCode::Ok)
    } else {
        Ok(ExitCode::Operational)
    }
}

const ASSET_TYPE_CODE_MANIFEST: &str = "Microsoft.VisualStudio.Code.Manifest";
const MAX_EXTENSION_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// Checks (`--check`) or atomically builds (`--write`) `catalog/settings-inventory.json`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] (exit `4`) on conflicting flags,
/// [`VspError::SafetyRefusal`] (exit `5`) on symlink targets during `--write`, or
/// [`VspError::Operational`] (exit `1`) on missing VS Code app bundle, malformed/tampered
/// inventory, or filesystem errors.
pub fn run_dev_inventory(
    catalog: &WorkspaceCatalog,
    check: bool,
    write: bool,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    run_dev_inventory_with_options(
        catalog,
        DevInventoryOptions {
            check,
            write,
            dry_run: false,
            json,
            quiet,
            ..DevInventoryOptions::default()
        },
    )
}

/// Checks or regenerates `catalog/settings-inventory.json` with explicit [`DevInventoryOptions`].
///
/// # Errors
///
/// Same as [`run_dev_inventory`].
pub fn run_dev_inventory_with_options(
    catalog: &WorkspaceCatalog,
    opts: DevInventoryOptions,
) -> VspResult<ExitCode> {
    let action = opts.action()?;
    run_dev_inventory_with_action(catalog, &action, opts.json, opts.quiet)
}

/// Executes a pre-validated [`InventoryAction`] against `catalog/settings-inventory.json`.
///
/// `--check` runs strictly offline across both embedded and `--catalog` catalogs, validating
/// `contentSha256` integrity, policy baseline parity, lockfile version currency, and pack key
/// declarations. `--write` captures baseline settings from the installed VS Code app bundle
/// plus locked extension manifests and writes `catalog/settings-inventory.json` atomically.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) on symlink targets during `--write`,
/// [`VspError::IncompleteObservation`] (exit `7`) if `--fetch-manifests` fails to reach
/// Marketplace, or [`VspError::Operational`] (exit `1`) on missing/malformed inputs.
pub fn run_dev_inventory_with_action(
    catalog: &WorkspaceCatalog,
    action: &InventoryAction,
    json: bool,
    quiet: bool,
) -> VspResult<ExitCode> {
    match action {
        InventoryAction::Check => {
            let inventory = if let Some(inv) = &catalog.settings_inventory {
                inv.clone()
            } else {
                let repo_root = if catalog_is_embedded(catalog) {
                    crate::schema_loader::resolve_repo_dir(None)?
                } else {
                    catalog.root.clone()
                };
                let inv_path = repo_root.join(SETTINGS_INVENTORY_REL_PATH);
                let bytes = fs::read(&inv_path).map_err(|err| {
                    VspError::Operational(format!(
                        "vsp dev inventory: required {SETTINGS_INVENTORY_REL_PATH} missing or unreadable at {}: {err}",
                        inv_path.display()
                    ))
                })?;
                parse_settings_inventory_bytes(&bytes, SETTINGS_INVENTORY_REL_PATH)?
            };

            let audit = audit_settings_inventory(catalog, &inventory);
            let drifts: Vec<String> = audit
                .violations
                .iter()
                .map(|v| format!("{}: {}", v.source, v.message))
                .collect();
            let warnings: Vec<String> = audit
                .warnings
                .iter()
                .map(|w| format!("{}: {}", w.source, w.message))
                .collect();
            let in_sync = drifts.is_empty();

            if json {
                let payload = DevInventoryReportDto {
                    baseline_version: inventory.baseline_version.as_str().to_string(),
                    content_sha256: inventory.content_sha256.as_str().to_string(),
                    core_settings_count: inventory.core_settings.len(),
                    covered_extensions: inventory.extensions.len(),
                    covered_pack_extensions: audit.covered_pack_extensions,
                    default_keybindings_count: inventory.default_keybindings.len(),
                    drifts,
                    dry_run: false,
                    in_sync,
                    inventory_path: SETTINGS_INVENTORY_REL_PATH.to_string(),
                    mode: "check".to_string(),
                    pack_coverage_complete: audit.pack_coverage_complete,
                    total_pack_extensions: audit.total_pack_extensions,
                    uncovered_extensions: inventory.uncovered_extensions.len(),
                    updated: Vec::new(),
                    warnings,
                };
                write_stdout(&to_canonical_json_string(&payload)?)?;
            } else if !quiet {
                for w in &warnings {
                    write_stderr_line_checked(&format!("warning: {w}\n"))?;
                }
                if in_sync {
                    write_stdout_line(&format!(
                        "ok: settings inventory is valid (baseline {}, {} core keys, {}/{} pack extensions covered, {} uncovered total, {} default keybindings)",
                        inventory.baseline_version,
                        inventory.core_settings.len(),
                        audit.covered_pack_extensions,
                        audit.total_pack_extensions,
                        inventory.uncovered_extensions.len(),
                        inventory.default_keybindings.len()
                    ))?;
                } else {
                    for d in &drifts {
                        write_stderr_line_checked(&format!("drift: {d}\n"))?;
                    }
                }
            }

            if in_sync {
                Ok(ExitCode::Ok)
            } else {
                Ok(ExitCode::Operational)
            }
        }
        InventoryAction::Write {
            dry_run,
            vscode_app,
            extensions_dir,
            vsix_cache,
            fetch_manifests,
        } => {
            let repo_root = if catalog_is_embedded(catalog) {
                crate::schema_loader::resolve_repo_dir(None)?
            } else {
                catalog.root.clone()
            };
            let inv_path = repo_root.join(SETTINGS_INVENTORY_REL_PATH);
            let existing_raw = fs::read_to_string(&inv_path).ok();

            let inventory = build_settings_inventory(
                catalog,
                vscode_app.as_deref(),
                extensions_dir.as_deref(),
                vsix_cache.as_deref(),
                *fetch_manifests,
            )?;
            let rendered = to_canonical_json_string(&inventory)?;
            let changed = existing_raw.as_deref() != Some(rendered.as_str());
            let updated = if changed {
                vec![SETTINGS_INVENTORY_REL_PATH.to_string()]
            } else {
                Vec::new()
            };

            if !dry_run {
                validate_golden_target_path(&repo_root, SETTINGS_INVENTORY_REL_PATH)?;
                write_file_atomic(&inv_path, rendered.as_bytes(), 0o644, true)?;
            }

            let audit = audit_settings_inventory(catalog, &inventory);
            let drifts: Vec<String> = audit
                .violations
                .iter()
                .map(|v| format!("{}: {}", v.source, v.message))
                .collect();
            let warnings: Vec<String> = audit
                .warnings
                .iter()
                .map(|w| format!("{}: {}", w.source, w.message))
                .collect();
            let in_sync = drifts.is_empty() && (!dry_run || updated.is_empty());

            if json {
                let payload = DevInventoryReportDto {
                    baseline_version: inventory.baseline_version.as_str().to_string(),
                    content_sha256: inventory.content_sha256.as_str().to_string(),
                    core_settings_count: inventory.core_settings.len(),
                    covered_extensions: inventory.extensions.len(),
                    covered_pack_extensions: audit.covered_pack_extensions,
                    default_keybindings_count: inventory.default_keybindings.len(),
                    drifts,
                    dry_run: *dry_run,
                    in_sync,
                    inventory_path: SETTINGS_INVENTORY_REL_PATH.to_string(),
                    mode: if *dry_run { "dry_run" } else { "write" }.to_string(),
                    pack_coverage_complete: audit.pack_coverage_complete,
                    total_pack_extensions: audit.total_pack_extensions,
                    uncovered_extensions: inventory.uncovered_extensions.len(),
                    updated,
                    warnings,
                };
                write_stdout(&to_canonical_json_string(&payload)?)?;
            } else if !quiet {
                for w in &warnings {
                    write_stderr_line_checked(&format!("warning: {w}\n"))?;
                }
                for d in &drifts {
                    write_stderr_line_checked(&format!("drift: {d}\n"))?;
                }
                let verb = if *dry_run { "would write" } else { "wrote" };
                write_stdout_line(&format!(
                    "{verb} {SETTINGS_INVENTORY_REL_PATH} (baseline {}, {} core keys, {} covered / {} uncovered extensions, {}/{} pack extensions covered, {} default keybindings, sha256={})",
                    inventory.baseline_version,
                    inventory.core_settings.len(),
                    inventory.extensions.len(),
                    inventory.uncovered_extensions.len(),
                    audit.covered_pack_extensions,
                    audit.total_pack_extensions,
                    inventory.default_keybindings.len(),
                    inventory.content_sha256
                ))?;
            }

            if audit.violations.is_empty() {
                Ok(ExitCode::Ok)
            } else {
                Ok(ExitCode::Operational)
            }
        }
    }
}

/// Builds a fresh, self-sealed [`SettingsInventoryManifest`] from a VS Code app bundle
/// (`package.json`, `product.json`, `extensions/*/package.json`, and
/// `out/vs/workbench/workbench.desktop.main.js`) and locked extension manifests.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if the VS Code app bundle cannot be located or parsed,
/// or [`VspError::IncompleteObservation`] if `fetch_manifests` is `true` and Marketplace
/// queries fail.
pub fn build_settings_inventory(
    catalog: &WorkspaceCatalog,
    vscode_app_override: Option<&Path>,
    extensions_dir_override: Option<&Path>,
    vsix_cache_override: Option<&Path>,
    fetch_manifests: bool,
) -> VspResult<SettingsInventoryManifest> {
    let app_dir = resolve_vscode_app_dir(vscode_app_override)?;
    let app_inv = extract_vscode_app_inventory(&app_dir)?;

    let cache_dir = resolve_vsix_cache_dir(vsix_cache_override);
    let local_ext_dir = extensions_dir_override
        .map(Path::to_path_buf)
        .or_else(default_vscode_extensions_dir);
    let local_manifests = local_ext_dir
        .as_deref()
        .map(scan_local_extension_manifests)
        .unwrap_or_default();

    let mut extensions = BTreeMap::new();
    let mut uncovered_extensions = BTreeMap::new();
    let mut used_marketplace = false;

    let settings = RuntimeSettings::from_env();
    let mp_agent = fetch_manifests.then(build_marketplace_http_agent);
    let vsix_agent = fetch_manifests.then(|| {
        ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .https_only(!settings.allow_test_pin_urls)
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(15)))
            .timeout_recv_body(Some(std::time::Duration::from_secs(15)))
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build()
            .into()
    });
    let api_url = settings.effective_marketplace_api_url();
    let host_platform = current_lock_platform();

    if let Some(lockfile) = &catalog.lockfile {
        for (ext_id, entry) in &lockfile.extensions {
            let tier = entry.tier();
            let locked_ver = entry.version().map(|v| v.as_str().to_string());

            // 1. Check local SHA-256-verified VSIX cache for Tier 1 pins.
            let mut resolved: Option<(String, Vec<u8>)> = None;
            if let LockEntry::Tier1(t1) = entry {
                if let Some((sha, _url)) = tier1_target_for_host(t1, host_platform) {
                    let cached = cache_dir.join(format!("{ext_id}-{sha}.vsix"));
                    if cached.is_file() {
                        if let Ok(bytes) = extract_verified_vsix_package_json(&cached, &sha) {
                            resolved = Some(("vsix-cache".to_string(), bytes));
                        }
                    }
                }
            }

            // 2. Check local installed extension manifests matching exact locked version
            //    (or any installed version for Tier 3 unlocked extensions).
            if resolved.is_none() {
                if let Some(candidates) = local_manifests.get(ext_id) {
                    if let Some(ref req_ver) = locked_ver {
                        if let Some((_, bytes)) = candidates.iter().find(|(v, _)| v == req_ver) {
                            resolved = Some(("installed-extension".to_string(), bytes.clone()));
                        }
                    } else if let Some((_, bytes)) = candidates.first() {
                        resolved = Some(("installed-extension".to_string(), bytes.clone()));
                    }
                }
            }

            // 3. Optional Marketplace manifest fetch for missing Tier 1/2 locked versions.
            //    Fetches only the small `Microsoft.VisualStudio.Code.Manifest` (`package.json`)
            //    asset rather than multi-hundred-MB VSIX archives.
            if resolved.is_none() && fetch_manifests {
                if let (Some(ref mp), Some(ref va), Some(ref req_ver)) =
                    (&mp_agent, &vsix_agent, &locked_ver)
                {
                    if matches!(entry, LockEntry::Tier1(_) | LockEntry::Tier2(_)) {
                        if let Some(bytes) = fetch_marketplace_extension_manifest(
                            mp,
                            va,
                            api_url,
                            ext_id,
                            req_ver,
                            settings.allow_test_pin_urls,
                        )? {
                            resolved = Some(("marketplace-manifest".to_string(), bytes));
                            used_marketplace = true;
                        }
                    }
                }
            }

            if let Some((source_label, raw_bytes)) = resolved {
                match parse_extension_manifest_record(ext_id, tier, &source_label, &raw_bytes) {
                    Ok(rec) => {
                        if let Some(ref req_ver) = locked_ver {
                            if rec.version != *req_ver {
                                let reason = format!(
                                    "manifest_version_mismatch (found {}, locked {req_ver})",
                                    rec.version
                                );
                                uncovered_extensions.insert(
                                    ext_id.clone(),
                                    UncoveredExtensionRecord {
                                        locked_version: locked_ver,
                                        reason,
                                        tier,
                                    },
                                );
                                continue;
                            }
                        }
                        extensions.insert(ext_id.clone(), rec);
                    }
                    Err(err) => {
                        uncovered_extensions.insert(
                            ext_id.clone(),
                            UncoveredExtensionRecord {
                                locked_version: locked_ver,
                                reason: format!("manifest_parse_error: {err}"),
                                tier,
                            },
                        );
                    }
                }
            } else {
                let reason = if tier == 3 {
                    "unlocked_tier3_not_cached".to_string()
                } else {
                    "no_local_manifest_for_locked_version".to_string()
                };
                uncovered_extensions.insert(
                    ext_id.clone(),
                    UncoveredExtensionRecord {
                        locked_version: locked_ver,
                        reason,
                        tier,
                    },
                );
            }
        }
    }

    let source = if used_marketplace {
        "vscode-app-bundle+locked-manifests+marketplace-manifest".to_string()
    } else {
        "vscode-app-bundle+locked-manifests".to_string()
    };

    let placeholder_sha = Sha256Hex::try_new("0".repeat(64))?;
    let mut manifest = SettingsInventoryManifest {
        version: SETTINGS_INVENTORY_SCHEMA_VERSION,
        baseline_version: app_inv.version,
        baseline_commit: app_inv.commit,
        platform: host_platform.to_string(),
        source,
        content_sha256: placeholder_sha,
        builtin_languages: app_inv.builtin_languages,
        default_keybindings: app_inv.default_keybindings,
        core_settings: app_inv.core_settings,
        extensions,
        uncovered_extensions,
    };
    manifest.seal_content_sha256()?;
    Ok(manifest)
}

fn tier1_target_for_host(t1: &Tier1Lock, host_platform: &str) -> Option<(String, String)> {
    match t1 {
        Tier1Lock::VerifiedUniversal { digest, .. } => Some((
            digest.sha256.as_str().to_string(),
            digest.vsix_url.as_str().to_string(),
        )),
        Tier1Lock::VerifiedPlatform { targets, .. } => targets
            .iter()
            .find(|(p, _)| p.as_str() == host_platform)
            .or_else(|| targets.iter().next())
            .map(|(_, d)| {
                (
                    d.sha256.as_str().to_string(),
                    d.vsix_url.as_str().to_string(),
                )
            }),
        Tier1Lock::PendingRefresh { .. } => None,
    }
}

fn default_vscode_extensions_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let dir = home.join(".vscode/extensions");
    dir.is_dir().then_some(dir)
}

fn resolve_vscode_app_dir(override_dir: Option<&Path>) -> VspResult<PathBuf> {
    if let Some(dir) = override_dir {
        if dir.join("package.json").is_file() {
            return Ok(dir.to_path_buf());
        }
        return Err(VspError::Operational(format!(
            "vsp dev inventory: --vscode-app {} does not contain package.json",
            dir.display()
        )));
    }

    let mut candidates = Vec::new();
    if let Some(code_bin) = find_code_binary() {
        let canon = fs::canonicalize(&code_bin).unwrap_or(code_bin);
        if let Some(bin_dir) = canon.parent() {
            if let Some(parent) = bin_dir.parent() {
                candidates.push(parent.to_path_buf());
                candidates.push(parent.join("resources/app"));
            }
        }
    }
    candidates.push(PathBuf::from(
        "/Applications/Visual Studio Code.app/Contents/Resources/app",
    ));
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("Applications/Visual Studio Code.app/Contents/Resources/app"));
    }
    candidates.push(PathBuf::from("/usr/share/code/resources/app"));
    candidates.push(PathBuf::from("/opt/visual-studio-code/resources/app"));

    for cand in candidates {
        if cand.join("package.json").is_file() {
            return Ok(cand);
        }
    }

    Err(VspError::Operational(
        "vsp dev inventory: could not locate VS Code app resources directory (pass --vscode-app <DIR>)"
            .to_string(),
    ))
}

struct VsCodeAppInventory {
    version: SemverVersion,
    commit: Option<String>,
    builtin_languages: Vec<String>,
    default_keybindings: Vec<InventoryKeybindingEntry>,
    core_settings: BTreeMap<String, InventorySettingEntry>,
}

fn extract_vscode_app_inventory(app_dir: &Path) -> VspResult<VsCodeAppInventory> {
    let pkg_path = app_dir.join("package.json");
    let pkg_raw = fs::read_to_string(&pkg_path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", pkg_path.display()))
    })?;
    let pkg_json: Value = serde_json::from_str(&pkg_raw).map_err(|err| {
        VspError::Operational(format!("failed to parse {}: {err}", pkg_path.display()))
    })?;
    let raw_version = pkg_json
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            VspError::Operational(format!(
                "{} is missing string field 'version'",
                pkg_path.display()
            ))
        })?;
    let version = SemverVersion::parse(raw_version).map_err(|err| {
        VspError::Operational(format!(
            "invalid VS Code version '{raw_version}' in {}: {err}",
            pkg_path.display()
        ))
    })?;

    let commit = fs::read_to_string(app_dir.join("product.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("commit").and_then(Value::as_str).map(str::to_string));

    let mut core_settings: BTreeMap<String, InventorySettingEntry> = BTreeMap::new();
    let mut builtin_langs: BTreeSet<String> = BTreeSet::new();
    let mut default_keybindings: Vec<InventoryKeybindingEntry> = Vec::new();

    // 1. Parse core workbench (and optional Sessions window) JS bundles.
    let wb_path = app_dir.join("out/vs/workbench/workbench.desktop.main.js");
    if wb_path.is_file() {
        let wb_bytes = fs::read(&wb_path).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", wb_path.display()))
        })?;
        let wb_text = String::from_utf8_lossy(&wb_bytes);
        extract_workbench_settings(&wb_text, &mut core_settings);
        extract_workbench_core_keybindings(&wb_text, &mut default_keybindings);
    }
    let sessions_path = app_dir.join("out/vs/sessions/sessions.desktop.main.js");
    if sessions_path.is_file() {
        let sessions_bytes = fs::read(&sessions_path).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", sessions_path.display()))
        })?;
        let sessions_text = String::from_utf8_lossy(&sessions_bytes);
        extract_workbench_settings(&sessions_text, &mut core_settings);
    }

    // 2. Parse built-in extensions (`extensions/*/package.json`) for settings, language IDs,
    //    and default keybindings.
    let exts_dir = app_dir.join("extensions");
    if exts_dir.is_dir() {
        let mut dirs: Vec<PathBuf> = fs::read_dir(&exts_dir)
            .map_err(|err| {
                VspError::Operational(format!("failed to list {}: {err}", exts_dir.display()))
            })?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let ext_pkg = dir.join("package.json");
            if !ext_pkg.is_file() {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&ext_pkg) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let dir_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("builtin");
            let source_tag = format!("builtin:{dir_name}");
            extract_contributes_configuration(&doc, &source_tag, &mut core_settings);
            if let Some(langs) = doc
                .get("contributes")
                .and_then(|c| c.get("languages"))
                .and_then(Value::as_array)
            {
                for lang in langs {
                    if let Some(id) = lang.get("id").and_then(Value::as_str) {
                        if !id.is_empty() {
                            builtin_langs.insert(id.to_string());
                        }
                    }
                }
            }
            if let Some(kbs) = doc
                .get("contributes")
                .and_then(|c| c.get("keybindings"))
                .and_then(Value::as_array)
            {
                for kb in kbs {
                    if let Some(cmd) = kb.get("command").and_then(Value::as_str) {
                        if !cmd.is_empty() {
                            default_keybindings.push(InventoryKeybindingEntry {
                                command: cmd.to_string(),
                                key: kb.get("key").and_then(Value::as_str).map(str::to_string),
                                linux: kb.get("linux").and_then(Value::as_str).map(str::to_string),
                                mac: kb.get("mac").and_then(Value::as_str).map(str::to_string),
                                source: source_tag.clone(),
                                when: kb.get("when").and_then(Value::as_str).map(str::to_string),
                                win: kb.get("win").and_then(Value::as_str).map(str::to_string),
                            });
                        }
                    }
                }
            }
        }
    }

    default_keybindings.sort_by(|a, b| {
        a.command
            .cmp(&b.command)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.mac.cmp(&b.mac))
            .then_with(|| a.when.cmp(&b.when))
    });
    default_keybindings.dedup();

    Ok(VsCodeAppInventory {
        version,
        commit,
        builtin_languages: builtin_langs.into_iter().collect(),
        default_keybindings,
        core_settings,
    })
}

fn scan_local_extension_manifests(ext_root: &Path) -> BTreeMap<String, Vec<(String, Vec<u8>)>> {
    let mut out: BTreeMap<String, Vec<(String, Vec<u8>)>> = BTreeMap::new();
    let Ok(entries) = fs::read_dir(ext_root) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    paths.sort();

    for dir in paths {
        let pkg_path = dir.join("package.json");
        let Ok(meta) = fs::metadata(&pkg_path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_EXTENSION_MANIFEST_BYTES {
            continue;
        }
        let Ok(raw_bytes) = fs::read(&pkg_path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_slice::<Value>(&raw_bytes) else {
            continue;
        };
        let (Some(pub_name), Some(name), Some(ver)) = (
            doc.get("publisher").and_then(Value::as_str),
            doc.get("name").and_then(Value::as_str),
            doc.get("version").and_then(Value::as_str),
        ) else {
            continue;
        };
        let id = format!("{pub_name}.{name}").to_ascii_lowercase();
        out.entry(id)
            .or_default()
            .push((ver.to_string(), raw_bytes));
    }
    out
}

fn extract_verified_vsix_package_json(
    vsix_path: &Path,
    expected_sha256: &str,
) -> VspResult<Vec<u8>> {
    let vsix_bytes = fs::read(vsix_path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", vsix_path.display()))
    })?;
    let actual = sha256_hex(&vsix_bytes);
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(VspError::SafetyRefusal(format!(
            "cached VSIX {} sha256 mismatch (expected {expected_sha256}, got {actual})",
            vsix_path.display()
        )));
    }
    let unzip_bin = find_binary("unzip").ok_or_else(|| {
        VspError::Operational(
            "vsp dev inventory: 'unzip' is required to inspect cached VSIX manifests".to_string(),
        )
    })?;
    let output = Command::new(unzip_bin)
        .args(["-p", "--"])
        .arg(vsix_path)
        .arg("extension/package.json")
        .output()
        .map_err(|err| {
            VspError::Operational(format!(
                "failed to extract extension/package.json from {}: {err}",
                vsix_path.display()
            ))
        })?;
    if !output.status.success() {
        return Err(VspError::Operational(format!(
            "unzip failed for {}: {}",
            vsix_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    if output.stdout.len() as u64 > MAX_EXTENSION_MANIFEST_BYTES {
        return Err(VspError::SafetyRefusal(format!(
            "extension/package.json inside {} exceeds maximum allowed size",
            vsix_path.display()
        )));
    }
    Ok(output.stdout)
}

fn fetch_marketplace_extension_manifest(
    mp_agent: &ureq::Agent,
    vsix_agent: &ureq::Agent,
    api_url: &str,
    ext_id: &str,
    target_version: &str,
    allow_test_urls: bool,
) -> VspResult<Option<Vec<u8>>> {
    // Fast path for official VS Marketplace: fetch the exact-version manifest directly via the
    // official `*.gallery.vsassets.io` asset-by-name endpoint (~15 KB vs multi-MB extensionquery
    // version history payloads).
    if api_url.starts_with("https://marketplace.visualstudio.com/") {
        if let Some((publisher, name)) = ext_id.split_once('.') {
            let direct_url = format!(
                "https://{publisher}.gallery.vsassets.io/_apis/public/gallery/publisher/{publisher}/extension/{name}/{target_version}/assetbyname/{ASSET_TYPE_CODE_MANIFEST}"
            );
            match fetch_manifest_bytes_from_url(
                vsix_agent,
                &direct_url,
                ext_id,
                target_version,
                allow_test_urls,
            ) {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(first_err) => {
                    let platform_url =
                        format!("{direct_url}?targetPlatform={}", current_lock_platform());
                    match fetch_manifest_bytes_from_url(
                        vsix_agent,
                        &platform_url,
                        ext_id,
                        target_version,
                        allow_test_urls,
                    ) {
                        Ok(bytes) => return Ok(Some(bytes)),
                        Err(_) => return Err(first_err),
                    }
                }
            }
        }
    }

    // Fallback (and mock-registry test path): query the gallery extensionquery API with compact
    // latest-version flags (`IncludeLatestVersionOnly | IncludeFiles` = 0x102).
    const FLAGS_MANIFEST_LATEST: u32 = 0x102;
    let req = ExtensionQueryRequest {
        filters: vec![ExtensionQueryFilter {
            criteria: vec![ExtensionQueryCriterion::by_extension_id(ext_id)],
            page_number: 1,
            page_size: 1,
        }],
        asset_types: vec![ASSET_TYPE_CODE_MANIFEST.to_string()],
        flags: FLAGS_MANIFEST_LATEST,
    };
    let resp = post_extension_query(mp_agent, api_url, &req, "dev inventory")?;
    let versions = resp.first_extension_versions(ext_id)?;
    let manifest_url = versions.iter().find_map(|v| {
        if v.trimmed_version() != Some(target_version) {
            return None;
        }
        v.files.iter().find_map(|f| {
            (f.asset_type == ASSET_TYPE_CODE_MANIFEST)
                .then_some(f.source.as_deref())
                .flatten()
                .map(str::to_string)
        })
    });
    let Some(raw_url) = manifest_url else {
        return Ok(None);
    };
    let bytes = fetch_manifest_bytes_from_url(
        vsix_agent,
        &raw_url,
        ext_id,
        target_version,
        allow_test_urls,
    )?;
    Ok(Some(bytes))
}

fn fetch_manifest_bytes_from_url(
    vsix_agent: &ureq::Agent,
    raw_url: &str,
    ext_id: &str,
    target_version: &str,
    allow_test_urls: bool,
) -> VspResult<Vec<u8>> {
    const MAX_REDIRECTS: usize = 5;
    let mut current_url = RefreshVsixUrl::parse(raw_url, allow_test_urls)?
        .as_str()
        .to_string();
    let mut hops = 0usize;
    let mut response = vsix_agent.get(&current_url).call().map_err(|err| {
        VspError::IncompleteObservation(format!(
            "failed to download manifest for '{ext_id}@{target_version}': {err}"
        ))
    })?;
    while matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        if hops >= MAX_REDIRECTS {
            return Err(VspError::IncompleteObservation(format!(
                "manifest download for '{ext_id}@{target_version}' exceeded {MAX_REDIRECTS} redirects"
            )));
        }
        let Some(loc) = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
        else {
            return Err(VspError::IncompleteObservation(format!(
                "manifest redirect for '{ext_id}@{target_version}' missing Location header"
            )));
        };
        let base = url::Url::parse(&current_url).map_err(|err| {
            VspError::Operational(format!("invalid redirect base URL '{current_url}': {err}"))
        })?;
        let resolved = base.join(loc).map_err(|err| {
            VspError::SafetyRefusal(format!(
                "invalid manifest redirect Location '{loc}' for '{ext_id}': {err}"
            ))
        })?;
        current_url = RefreshVsixUrl::parse(resolved.as_str(), allow_test_urls)?
            .as_str()
            .to_string();
        hops += 1;
        response = vsix_agent.get(&current_url).call().map_err(|err| {
            VspError::IncompleteObservation(format!(
                "failed to follow manifest redirect for '{ext_id}@{target_version}': {err}"
            ))
        })?;
    }
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(VspError::IncompleteObservation(format!(
            "manifest download for '{ext_id}@{target_version}' returned HTTP {status}"
        )));
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_EXTENSION_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            VspError::IncompleteObservation(format!(
                "failed to read manifest body for '{ext_id}@{target_version}': {err}"
            ))
        })?;
    if bytes.len() as u64 > MAX_EXTENSION_MANIFEST_BYTES {
        return Err(VspError::SafetyRefusal(format!(
            "manifest for '{ext_id}@{target_version}' exceeds maximum allowed size"
        )));
    }
    Ok(bytes)
}

fn parse_extension_manifest_record(
    expected_id: &str,
    tier: u8,
    source_label: &str,
    raw_bytes: &[u8],
) -> VspResult<InventoryExtensionRecord> {
    let doc: Value = serde_json::from_slice(raw_bytes).map_err(|err| {
        VspError::Operational(format!(
            "invalid extension package.json for '{expected_id}': {err}"
        ))
    })?;
    let pub_name = doc
        .get("publisher")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = doc.get("name").and_then(Value::as_str).unwrap_or_default();
    let observed_id = format!("{pub_name}.{name}").to_ascii_lowercase();
    if observed_id != expected_id.to_ascii_lowercase() {
        return Err(VspError::Operational(format!(
            "manifest identity mismatch: expected '{expected_id}', got '{observed_id}'"
        )));
    }
    let version = doc
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            VspError::Operational(format!(
                "manifest for '{expected_id}' is missing string 'version'"
            ))
        })?
        .to_string();

    let mut settings = BTreeMap::new();
    let source_tag = format!("extension:{expected_id}");
    extract_contributes_configuration(&doc, &source_tag, &mut settings);

    let mut kb_cmds: BTreeSet<String> = BTreeSet::new();
    let mut kb_entries: Vec<InventoryKeybindingEntry> = Vec::new();
    if let Some(kbs) = doc
        .get("contributes")
        .and_then(|c| c.get("keybindings"))
        .and_then(Value::as_array)
    {
        for kb in kbs {
            if let Some(cmd) = kb.get("command").and_then(Value::as_str) {
                if !cmd.is_empty() {
                    kb_cmds.insert(cmd.to_string());
                    kb_entries.push(InventoryKeybindingEntry {
                        command: cmd.to_string(),
                        key: kb.get("key").and_then(Value::as_str).map(str::to_string),
                        linux: kb.get("linux").and_then(Value::as_str).map(str::to_string),
                        mac: kb.get("mac").and_then(Value::as_str).map(str::to_string),
                        source: source_tag.clone(),
                        when: kb.get("when").and_then(Value::as_str).map(str::to_string),
                        win: kb.get("win").and_then(Value::as_str).map(str::to_string),
                    });
                }
            }
        }
    }
    kb_entries.sort_by(|a, b| {
        a.command
            .cmp(&b.command)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.mac.cmp(&b.mac))
            .then_with(|| a.linux.cmp(&b.linux))
            .then_with(|| a.win.cmp(&b.win))
            .then_with(|| a.when.cmp(&b.when))
    });
    kb_entries.dedup();

    let manifest_sha256 = Sha256Hex::try_new(sha256_hex(raw_bytes))?;
    Ok(InventoryExtensionRecord {
        keybinding_commands: kb_cmds.into_iter().collect(),
        keybindings: kb_entries,
        manifest_sha256,
        settings,
        source: source_label.to_string(),
        tier,
        version,
    })
}

fn extract_contributes_configuration(
    doc: &Value,
    source_tag: &str,
    out: &mut BTreeMap<String, InventorySettingEntry>,
) {
    let Some(config) = doc.get("contributes").and_then(|c| c.get("configuration")) else {
        return;
    };
    let mut sections: Vec<&Value> = Vec::new();
    match config {
        Value::Object(_) => sections.push(config),
        Value::Array(arr) => sections.extend(arr.iter()),
        _ => return,
    }
    for section in sections {
        let Some(props) = section.get("properties").and_then(Value::as_object) else {
            continue;
        };
        for (key, prop_val) in props {
            if !is_valid_setting_key(key) {
                continue;
            }
            let entry = extract_json_schema_setting_entry(prop_val, source_tag);
            out.entry(key.clone()).or_insert(entry);
        }
    }
}

fn extract_json_schema_setting_entry(prop: &Value, source_tag: &str) -> InventorySettingEntry {
    let ty = match prop.get("type") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(arr)) => {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            (!parts.is_empty()).then(|| parts.join("|"))
        }
        _ => None,
    };
    let enum_vals = prop
        .get("enum")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .cloned();
    let default = prop.get("default").cloned();
    let scope = prop
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_string);
    InventorySettingEntry {
        default,
        r#enum: enum_vals,
        scope,
        source: Some(source_tag.to_string()),
        r#type: ty,
    }
}

fn is_setting_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-' || b == b'/'
}

fn is_valid_setting_key(key: &str) -> bool {
    if key.len() < 3 || key.len() > 160 || !key.contains('.') {
        return false;
    }
    let bytes = key.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    if bytes.last() == Some(&b'.') || bytes.last() == Some(&b'/') {
        return false;
    }
    let mut prev_dot = false;
    let mut segments = 1usize;
    for &b in bytes {
        if b == b'.' {
            if prev_dot {
                return false;
            }
            prev_dot = true;
            segments += 1;
        } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'/' {
            prev_dot = false;
        } else {
            return false;
        }
    }
    segments >= 2
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_js_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn find_matching_delim(
    bytes: &[u8],
    start: usize,
    open: u8,
    close: u8,
    max_len: usize,
) -> Option<usize> {
    if bytes.get(start) != Some(&open) {
        return None;
    }
    let limit = bytes.len().min(start.saturating_add(max_len));
    let mut depth = 0usize;
    let mut i = start;
    let mut quote: Option<u8> = None;
    let mut esc = false;
    while i < limit {
        let b = bytes[i];
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' || b == b'`' {
            quote = Some(b);
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Matches a short double-quoted setting-key literal `"a.b"` starting at `open_pos` without
/// skipping unrelated JS tokens, keeping scanning immune to regex and template literals.
fn scan_setting_key_literal(bytes: &[u8], open_pos: usize) -> Option<usize> {
    if bytes.get(open_pos) != Some(&b'"') {
        return None;
    }
    let n = bytes.len();
    let start = open_pos + 1;
    let limit = n.min(start + 161);
    let mut j = start;
    while j < limit {
        let b = bytes[j];
        if b == b'"' {
            return (j > start).then_some(j);
        }
        if !is_setting_key_char(b) {
            return None;
        }
        j += 1;
    }
    None
}

fn build_js_setting_const_map(wb: &str) -> BTreeMap<String, Vec<String>> {
    let bytes = wb.as_bytes();
    let n = bytes.len();
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut i = 0usize;
    while i < n {
        if bytes[i] == b'"' {
            if let Some(j) = scan_setting_key_literal(bytes, i) {
                let start = i + 1;
                if let Some(lit) = wb.get(start..j) {
                    if is_valid_setting_key(lit) {
                        // Look backward for `IDENT = "` or `PROP: "` (handling `OBJ.PROP = "`).
                        let mut k = i;
                        while k > 0 && bytes[k - 1].is_ascii_whitespace() {
                            k -= 1;
                        }
                        if k > 0 && (bytes[k - 1] == b'=' || bytes[k - 1] == b':') {
                            let sep = bytes[k - 1];
                            // Exclude `==` / `===` / `!=` comparisons.
                            if !(sep == b'='
                                && k >= 2
                                && (bytes[k - 2] == b'='
                                    || bytes[k - 2] == b'!'
                                    || bytes[k - 2] == b'<'
                                    || bytes[k - 2] == b'>'))
                            {
                                k -= 1;
                                while k > 0 && bytes[k - 1].is_ascii_whitespace() {
                                    k -= 1;
                                }
                                let id_end = k;
                                while k > 0 && is_js_ident_continue(bytes[k - 1]) {
                                    k -= 1;
                                }
                                if id_end > k && is_js_ident_start(bytes[k]) {
                                    if let Some(ident) = wb.get(k..id_end) {
                                        if ident.len() <= 48 {
                                            map.entry(ident.to_string())
                                                .or_default()
                                                .insert(lit.to_string());
                                            // Also record `OBJ.PROP` if preceded by `.`.
                                            if k >= 2 && bytes[k - 1] == b'.' {
                                                let mut m = k - 1;
                                                while m > 0 && is_js_ident_continue(bytes[m - 1]) {
                                                    m -= 1;
                                                }
                                                if k - 1 > m && is_js_ident_start(bytes[m]) {
                                                    if let Some(qualified) = wb.get(m..id_end) {
                                                        if qualified.len() <= 64 {
                                                            map.entry(qualified.to_string())
                                                                .or_default()
                                                                .insert(lit.to_string());
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                i = j + 1;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    map.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

fn looks_like_setting_schema_object(body: &str) -> bool {
    const MARKERS: &[&str] = &[
        "type:",
        "\"type\":",
        "enum:",
        "\"enum\":",
        "default:",
        "\"default\":",
        "description:",
        "markdownDescription:",
        "deprecationMessage:",
        "markdownDeprecationMessage:",
        "scope:",
        "restricted:",
        "anyOf:",
        "oneOf:",
    ];
    MARKERS.iter().any(|m| body.contains(m))
}

fn map_vscode_scope_number(num: u8) -> Option<&'static str> {
    match num {
        1 => Some("application"),
        2 => Some("machine"),
        3 => Some("application-machine"),
        4 => Some("window"),
        5 => Some("resource"),
        6 => Some("language-overridable"),
        7 => Some("machine-overridable"),
        _ => None,
    }
}

fn extract_js_schema_entry(body: &str) -> InventorySettingEntry {
    let ty = extract_js_field_string(body, "type");
    let scope = extract_js_field_u8(body, "scope")
        .and_then(map_vscode_scope_number)
        .map(str::to_string)
        .or_else(|| extract_js_field_string(body, "scope"));
    let enum_vals = extract_js_field_enum(body);
    let default = extract_js_field_default(body);
    InventorySettingEntry {
        default,
        r#enum: enum_vals,
        scope,
        source: Some("core".to_string()),
        r#type: ty,
    }
}

fn find_top_level_js_field<'a>(body: &'a str, field: &str) -> Option<&'a str> {
    let bytes = body.as_bytes();
    if bytes.first() != Some(&b'{') || bytes.last() != Some(&b'}') {
        return None;
    }
    let mut i = 1usize;
    let limit = bytes.len() - 1;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut esc = false;
    let mut at_key = true;

    while i < limit {
        let b = bytes[i];
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if depth == 0 && at_key {
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            let (key_slice, after_key) = if b == b'"' {
                let start = i + 1;
                let mut j = start;
                while j < limit && bytes[j] != b'"' {
                    if bytes[j] == b'\\' {
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                (body.get(start..j), j + 1)
            } else if is_js_ident_start(b) {
                let mut j = i + 1;
                while j < limit && is_js_ident_continue(bytes[j]) {
                    j += 1;
                }
                (body.get(i..j), j)
            } else {
                (None, i + 1)
            };
            if let Some(k) = key_slice {
                let mut p = after_key;
                while p < limit && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < limit && bytes[p] == b':' {
                    if k == field {
                        return body.get(p + 1..limit);
                    }
                    at_key = false;
                    i = p + 1;
                    continue;
                }
            }
            at_key = false;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            quote = Some(b);
        } else if b == b'{' || b == b'[' || b == b'(' {
            depth += 1;
        } else if b == b'}' || b == b']' || b == b')' {
            depth = depth.saturating_sub(1);
        } else if b == b',' && depth == 0 {
            at_key = true;
        }
        i += 1;
    }
    None
}

fn extract_js_field_string(body: &str, field: &str) -> Option<String> {
    let rest = find_top_level_js_field(body, field)?.trim_start();
    if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        let val = &after_q[..end];
        if !val.contains('\\') {
            return Some(val.to_string());
        }
    }
    None
}

fn extract_js_field_u8(body: &str, field: &str) -> Option<u8> {
    let rest = find_top_level_js_field(body, field)?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    // Ensure followed by delimiter, not `.` or identifier char.
    let next = rest.as_bytes().get(digits.len()).copied();
    if matches!(
        next,
        None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
    ) {
        digits.parse::<u8>().ok()
    } else {
        None
    }
}

fn extract_js_field_enum(body: &str) -> Option<Vec<Value>> {
    let rest = find_top_level_js_field(body, "enum")?.trim_start();
    if !rest.starts_with('[') {
        return None;
    }
    let end = find_matching_delim(rest.as_bytes(), 0, b'[', b']', 4096)?;
    let arr_str = rest.get(..=end)?;
    // Parse strictly as JSON array (handles string/number/bool literal arrays cleanly).
    let normalized = arr_str.replace("!0", "true").replace("!1", "false");
    match serde_json::from_str::<Value>(&normalized).ok()? {
        Value::Array(items) if !items.is_empty() => Some(items),
        _ => None,
    }
}

fn extract_js_field_default(body: &str) -> Option<Value> {
    let rest = find_top_level_js_field(body, "default")?.trim_start();
    if let Some(after) = rest.strip_prefix("!0") {
        if matches!(
            after.as_bytes().first(),
            None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
        ) {
            return Some(Value::Bool(true));
        }
    }
    if let Some(after) = rest.strip_prefix("!1") {
        if matches!(
            after.as_bytes().first(),
            None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
        ) {
            return Some(Value::Bool(false));
        }
    }
    if let Some(after) = rest.strip_prefix("true") {
        if matches!(
            after.as_bytes().first(),
            None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
        ) {
            return Some(Value::Bool(true));
        }
    }
    if let Some(after) = rest.strip_prefix("false") {
        if matches!(
            after.as_bytes().first(),
            None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
        ) {
            return Some(Value::Bool(false));
        }
    }
    if let Some(after) = rest.strip_prefix("null") {
        if matches!(
            after.as_bytes().first(),
            None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
        ) {
            return Some(Value::Null);
        }
    }
    if rest.starts_with('"') {
        let bytes = rest.as_bytes();
        let mut i = 1usize;
        let mut esc = false;
        while i < bytes.len() {
            if esc {
                esc = false;
            } else if bytes[i] == b'\\' {
                esc = true;
            } else if bytes[i] == b'"' {
                return serde_json::from_str::<Value>(&rest[..=i]).ok();
            }
            i += 1;
        }
        return None;
    }
    if rest.starts_with('[') {
        let end = find_matching_delim(rest.as_bytes(), 0, b'[', b']', 2048)?;
        let normalized = rest[..=end].replace("!0", "true").replace("!1", "false");
        return serde_json::from_str::<Value>(&normalized).ok();
    }
    if rest.starts_with('{') {
        let end = find_matching_delim(rest.as_bytes(), 0, b'{', b'}', 2048)?;
        if end == 1 {
            return Some(Value::Object(serde_json::Map::new()));
        }
        return None;
    }
    // Numeric literal (int / float).
    let num_end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'-' || *b == b'.')
        .count();
    if num_end > 0 {
        let next = rest.as_bytes().get(num_end).copied();
        if matches!(
            next,
            None | Some(b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
        ) {
            return serde_json::from_str::<Value>(&rest[..num_end]).ok();
        }
    }
    None
}

fn merge_inventory_entry(
    out: &mut BTreeMap<String, InventorySettingEntry>,
    key: String,
    candidate: InventorySettingEntry,
) {
    match out.get_mut(&key) {
        None => {
            out.insert(key, candidate);
        }
        Some(existing) => {
            if existing.r#type.is_none() && candidate.r#type.is_some() {
                existing.r#type = candidate.r#type;
            }
            if existing.r#enum.is_none() && candidate.r#enum.is_some() {
                existing.r#enum = candidate.r#enum;
            }
            if existing.default.is_none() && candidate.default.is_some() {
                existing.default = candidate.default;
            }
            if existing.scope.is_none() && candidate.scope.is_some() {
                existing.scope = candidate.scope;
            }
        }
    }
}

/// Extracts baseline VS Code core settings from `out/vs/workbench/workbench.desktop.main.js`.
///
/// Handles:
/// 1. Direct literal setting schema entries (`"key.name": { type/enum/default/scope/... }`)
/// 2. Computed constant setting schema entries (`[CONST]: { ... }` and `[OBJ.PROP]: { ... }`)
/// 3. `EditorOption` registrations (`super(NUM, "optName", ...)` / `new X(NUM, "optName", ...)`)
fn extract_workbench_settings(wb: &str, out: &mut BTreeMap<String, InventorySettingEntry>) {
    let const_map = build_js_setting_const_map(wb);
    let bytes = wb.as_bytes();
    let n = bytes.len();

    // Pass 1: Direct `"dotted.key":{...}` and computed `[EXPR]:{...}` schema objects.
    let mut i = 0usize;
    while i < n {
        if bytes[i] == b'"' {
            if let Some(j) = scan_setting_key_literal(bytes, i) {
                let start = i + 1;
                if let Some(key) = wb.get(start..j) {
                    if is_valid_setting_key(key) {
                        let mut p = j + 1;
                        while p < n && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < n && bytes[p] == b':' {
                            p += 1;
                            while p < n && bytes[p].is_ascii_whitespace() {
                                p += 1;
                            }
                            if p < n && bytes[p] == b'{' {
                                if let Some(end) = find_matching_delim(bytes, p, b'{', b'}', 24_576)
                                {
                                    if let Some(body) = wb.get(p..=end) {
                                        if looks_like_setting_schema_object(body) {
                                            merge_inventory_entry(
                                                out,
                                                key.to_string(),
                                                extract_js_schema_entry(body),
                                            );
                                        }
                                    }
                                }
                            } else if p < n && is_js_ident_start(bytes[p]) {
                                // Handle indirect schema references inside `properties:{"key":Var}`
                                // such as `"editor.codeActionsOnSave":HXn`.
                                let lookback_start = i.saturating_sub(24);
                                if wb
                                    .get(lookback_start..i)
                                    .is_some_and(|pre| pre.contains("properties:{"))
                                {
                                    merge_inventory_entry(
                                        out,
                                        key.to_string(),
                                        InventorySettingEntry {
                                            source: Some("core".to_string()),
                                            ..InventorySettingEntry::default()
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
                i = j + 1;
            } else {
                i += 1;
            }
        } else if bytes[i] == b'[' {
            // Check computed property key `[IDENT]:{` or `[OBJ.PROP]:{`.
            let start = i + 1;
            let mut j = start;
            while j < n && bytes[j] != b']' && j - start <= 64 {
                j += 1;
            }
            if j < n && bytes[j] == b']' {
                let mut p = j + 1;
                while p < n && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < n && bytes[p] == b':' {
                    p += 1;
                    while p < n && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < n && bytes[p] == b'{' {
                        if let Some(expr) = wb.get(start..j).map(str::trim) {
                            let resolved = const_map.get(expr).or_else(|| {
                                expr.rsplit_once('.')
                                    .and_then(|(_, prop)| const_map.get(prop))
                            });
                            if let Some(keys) = resolved {
                                if keys.len() <= 3 {
                                    if let Some(end) =
                                        find_matching_delim(bytes, p, b'{', b'}', 24_576)
                                    {
                                        if let Some(body) = wb.get(p..=end) {
                                            if looks_like_setting_schema_object(body) {
                                                let entry = extract_js_schema_entry(body);
                                                for k in keys {
                                                    merge_inventory_entry(
                                                        out,
                                                        k.clone(),
                                                        entry.clone(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            i += 1;
        } else {
            i += 1;
        }
    }

    // Pass 2: `EditorOption` registrations (`super(NUM,"optName",...)` / `new X(NUM,"optName",...)`).
    let mut pos = 0usize;
    while pos < n {
        let Some(rel_paren) = wb[pos..].find('(') else {
            break;
        };
        let paren = pos + rel_paren;
        pos = paren + 1;

        // Check preceding token is `super` or `new <Ident>`.
        let is_editor_ctor = wb[..paren].ends_with("super")
            || (paren >= 5 && {
                let mut k = paren;
                while k > 0 && is_js_ident_continue(bytes[k - 1]) {
                    k -= 1;
                }
                k >= 4
                    && bytes[k - 1].is_ascii_whitespace()
                    && wb[..k - 1].trim_end().ends_with("new")
            });
        if !is_editor_ctor {
            continue;
        }

        // Expect `<digits>,"<optName>"` right inside `(`.
        let mut p = paren + 1;
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        let d_start = p;
        while p < n && bytes[p].is_ascii_digit() {
            p += 1;
        }
        if p == d_start || p - d_start > 3 {
            continue;
        }
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if bytes.get(p) != Some(&b',') {
            continue;
        }
        p += 1;
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if bytes.get(p) != Some(&b'"') {
            continue;
        }
        let s_start = p + 1;
        let mut s_end = s_start;
        while s_end < n && bytes[s_end] != b'"' && s_end - s_start <= 80 {
            s_end += 1;
        }
        if bytes.get(s_end) != Some(&b'"') || s_end == s_start {
            continue;
        }
        let Some(opt_name) = wb.get(s_start..s_end) else {
            continue;
        };
        if !opt_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
            || !opt_name.as_bytes()[0].is_ascii_lowercase()
        {
            continue;
        }
        let full_key = if opt_name.starts_with("editor.") {
            opt_name.to_string()
        } else {
            format!("editor.{opt_name}")
        };
        if !is_valid_setting_key(&full_key) {
            continue;
        }

        // Check closing call args for an inline schema object `{...}`.
        let mut entry = InventorySettingEntry {
            source: Some("core".to_string()),
            ..InventorySettingEntry::default()
        };
        if let Some(call_end) = find_matching_delim(bytes, paren, b'(', b')', 8192) {
            if let Some(call_args) = wb.get(s_end + 1..call_end) {
                if let Some(brace_rel) = call_args.find('{') {
                    let abs_brace = s_end + 1 + brace_rel;
                    if let Some(b_end) = find_matching_delim(bytes, abs_brace, b'{', b'}', 8192) {
                        if let Some(body) = wb.get(abs_brace..=b_end) {
                            if looks_like_setting_schema_object(body) {
                                entry = extract_js_schema_entry(body);
                            }
                        }
                    }
                }
            }
        }
        merge_inventory_entry(out, full_key, entry);
    }

    // Pass 3: `properties:{...}` configuration blocks whose entries reference variable schemas
    // (for example `"workbench.iconTheme":Yeo`, `"workbench.preferredDarkColorTheme":SDa`).
    let mut prop_pos = 0usize;
    while let Some(rel) = wb[prop_pos..].find("properties:{") {
        let brace = prop_pos + rel + "properties:".len();
        prop_pos = brace + 1;
        let Some(end) = find_matching_delim(bytes, brace, b'{', b'}', 65_536) else {
            continue;
        };
        let mut cursor = brace + 1;
        let mut depth = 0usize;
        let mut at_top_key = true;
        while cursor < end {
            let b = bytes[cursor];
            if depth == 0 && at_top_key {
                if b.is_ascii_whitespace() {
                    cursor += 1;
                    continue;
                }
                if b == b'"' {
                    if let Some(close) = scan_setting_key_literal(bytes, cursor) {
                        if let Some(key) = wb.get(cursor + 1..close) {
                            if is_valid_setting_key(key) {
                                let mut colon = close + 1;
                                while colon < end && bytes[colon].is_ascii_whitespace() {
                                    colon += 1;
                                }
                                if colon < end && bytes[colon] == b':' {
                                    let mut val_start = colon + 1;
                                    while val_start < end && bytes[val_start].is_ascii_whitespace()
                                    {
                                        val_start += 1;
                                    }
                                    if val_start < end
                                        && (bytes[val_start] == b'{'
                                            || is_js_ident_start(bytes[val_start]))
                                    {
                                        merge_inventory_entry(
                                            out,
                                            key.to_string(),
                                            InventorySettingEntry {
                                                source: Some("core".to_string()),
                                                ..InventorySettingEntry::default()
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        cursor = close + 1;
                        at_top_key = false;
                        continue;
                    }
                }
                at_top_key = false;
            }
            match b {
                b'"' => {
                    cursor += 1;
                    let mut esc = false;
                    while cursor < end {
                        if esc {
                            esc = false;
                        } else if bytes[cursor] == b'\\' {
                            esc = true;
                        } else if bytes[cursor] == b'"' {
                            break;
                        }
                        cursor += 1;
                    }
                }
                b'{' | b'[' | b'(' => depth += 1,
                b'}' | b']' | b')' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => at_top_key = true,
                _ => {}
            }
            cursor += 1;
        }
    }
}

fn extract_workbench_core_keybindings(wb: &str, out: &mut Vec<InventoryKeybindingEntry>) {
    // Capture presence of well-known core workbench navigation & editor commands that carry
    // built-in default keybindings (used by Group 8 conflict analysis).
    const CORE_COMMANDS: &[(&str, &str, &str)] = &[
        ("editor.action.revealDefinition", "f12", "f12"),
        ("editor.action.goToImplementation", "ctrl+f12", "cmd+f12"),
        ("editor.action.goToReferences", "shift+f12", "shift+f12"),
        (
            "editor.action.referenceSearch.trigger",
            "shift+f12",
            "shift+f12",
        ),
        ("workbench.action.showAllSymbols", "ctrl+t", "cmd+t"),
        ("workbench.action.gotoSymbol", "ctrl+shift+o", "cmd+shift+o"),
    ];
    for &(cmd, key, mac) in CORE_COMMANDS {
        let quoted = format!("\"{cmd}\"");
        if wb.contains(&quoted) {
            out.push(InventoryKeybindingEntry {
                command: cmd.to_string(),
                key: Some(key.to_string()),
                linux: None,
                mac: Some(mac.to_string()),
                source: "core".to_string(),
                when: None,
                win: None,
            });
        }
    }
}

/// Extracts §12 (`# 12. Docs Policy for AI Agents`) inner ` ```md ... ``` ` block from `docs/rust.md`.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if `rust.md` cannot be read or contains an empty §12 block.
pub fn extract_rust_policy_block(rust_md_path: &Path) -> VspResult<String> {
    let raw = fs::read_to_string(rust_md_path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", rust_md_path.display()))
    })?;
    let mut found_section = false;
    let mut in_block = false;
    let mut inner_fence = false;
    let mut lines = Vec::new();

    for line in raw.lines() {
        if !found_section {
            if line.starts_with("# 12. Docs Policy for AI Agents") {
                found_section = true;
            }
            continue;
        }
        if !in_block {
            if line == "```md" {
                in_block = true;
            }
            continue;
        }
        if line.starts_with("```")
            && line.len() > 3
            && line[3..].bytes().all(|b| b.is_ascii_lowercase())
        {
            inner_fence = true;
            lines.push(line);
            continue;
        }
        if line == "```" {
            if inner_fence {
                inner_fence = false;
                lines.push(line);
                continue;
            }
            break;
        }
        lines.push(line);
    }

    if lines.is_empty() {
        return Err(VspError::Operational(format!(
            "empty or missing §12 Docs Policy block in {}",
            rust_md_path.display()
        )));
    }
    Ok(lines.join("\n"))
}

/// Renders the deterministic `<!-- BEGIN GENERATED-MATRIX --> ... <!-- END GENERATED-MATRIX -->`
/// block labeling `Packs` cleanly and referencing bundle filenames without dead raw-branch
/// `exports/*.code-profile` markdown links.
///
/// # Errors
///
/// Returns [`VspError`] if any profile fails module resolution.
pub fn render_readme_matrix_block(catalog: &WorkspaceCatalog) -> VspResult<String> {
    let mut out = String::new();
    out.push_str(README_MATRIX_BEGIN);
    out.push('\n');
    let _ = writeln!(
        out,
        "### Profiles ({} Compiled Recipes)\n",
        catalog.profiles.len()
    );
    out.push_str("| Profile | Description | Included Packs | Extensions | Bundle Artifact |\n");
    out.push_str("| --- | --- | --- | ---: | --- |\n");

    for (prof_name, recipe) in &catalog.profiles {
        let resolved =
            resolve_profile_recipe(catalog, prof_name, &[], &[], Some(UxPreset::Default), None)?;
        let exts = compile_profile_extensions(catalog, &resolved)?;
        let packs_str = resolved.join(", ");
        let bundle_cell = format!("`{prof_name}.code-profile`");
        let _ = writeln!(
            out,
            "| `{prof_name}` | {} | `{packs_str}` | {} | {bundle_cell} |",
            recipe.description,
            exts.len()
        );
    }

    out.push_str("\n### Packs (`packs/`)\n\n");
    out.push_str("| Kind | Pack ID | Description | Requires | Conflicts |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");

    for kind in [
        crate::model::ModuleKind::Capability,
        crate::model::ModuleKind::Toolchain,
        crate::model::ModuleKind::Ux,
    ] {
        for def in catalog.modules.values() {
            if def.manifest.kind != kind {
                continue;
            }
            let reqs = if def.manifest.requires.is_empty() {
                "—".to_string()
            } else {
                def.manifest.requires.join(", ")
            };
            let confs = if def.manifest.conflicts.is_empty() {
                "—".to_string()
            } else {
                def.manifest.conflicts.join(", ")
            };
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {reqs} | {confs} |",
                def.manifest.kind.as_str(),
                def.manifest.id,
                def.manifest.description
            );
        }
    }

    out.push_str(README_MATRIX_END);
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
enum MarkerState {
    None,
    Valid(String),
    Malformed(String),
}

fn inspect_marker_pair(content: &str, begin_mark: &str, end_mark: &str) -> MarkerState {
    let b_raw_tok = begin_mark
        .trim_start_matches("<!-- ")
        .trim_end_matches(" -->");
    let e_raw_tok = end_mark
        .trim_start_matches("<!-- ")
        .trim_end_matches(" -->");

    let mut b_cnt = 0usize;
    let mut e_cnt = 0usize;
    let mut b_raw = 0usize;
    let mut e_raw = 0usize;
    let mut b_line = 0usize;
    let mut e_line = 0usize;

    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        let bc = line.matches(begin_mark).count();
        if bc > 0 {
            if b_line == 0 {
                b_line = lineno;
            }
            b_cnt += bc;
        }
        let ec = line.matches(end_mark).count();
        if ec > 0 {
            if e_line == 0 {
                e_line = lineno;
            }
            e_cnt += ec;
        }
        b_raw += line.matches(b_raw_tok).count();
        e_raw += line.matches(e_raw_tok).count();
    }

    if b_raw != b_cnt || e_raw != e_cnt {
        return MarkerState::Malformed(format!(
            "corrupted sentinel (exact begin={b_cnt} end={e_cnt}, raw begin={b_raw} end={e_raw})"
        ));
    }
    if b_cnt == 0 && e_cnt == 0 {
        return MarkerState::None;
    }
    if b_cnt == 1 && e_cnt == 1 && b_line < e_line {
        let block: Vec<&str> = content
            .lines()
            .skip(b_line - 1)
            .take(e_line - b_line + 1)
            .collect();
        return MarkerState::Valid(block.join("\n"));
    }
    if b_cnt > 0 && e_cnt == 0 {
        return MarkerState::Malformed(format!("unmatched BEGIN marker (begin={b_cnt}, end=0)"));
    }
    if b_cnt == 0 && e_cnt > 0 {
        return MarkerState::Malformed(format!("unmatched END marker (begin=0, end={e_cnt})"));
    }
    if b_cnt != 1 || e_cnt != 1 {
        return MarkerState::Malformed(format!(
            "multiple policy markers (begin={b_cnt}, end={e_cnt})"
        ));
    }
    MarkerState::Malformed(format!(
        "marker order invalid (begin line {b_line} >= end line {e_line})"
    ))
}

fn replace_marker_block(
    content: &str,
    begin_mark: &str,
    end_mark: &str,
    replacement: &str,
) -> String {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in content.lines() {
        if line.contains(begin_mark) {
            in_block = true;
            out.push(replacement);
            continue;
        }
        if line.contains(end_mark) {
            in_block = false;
            continue;
        }
        if !in_block {
            out.push(line);
        }
    }
    let mut joined = out.join("\n");
    joined.push('\n');
    joined
}

/// Configures `git config core.hooksPath scripts/git-hooks` idempotently.
///
/// Forwards to [`run_dev_hooks_with_options`] with `dry_run = false`.
/// Refuses to overwrite an existing non-default `core.hooksPath` with
/// [`VspError::SafetyRefusal`] (exit `5`).
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if a different `core.hooksPath` is already
/// configured, or [`VspError::Operational`] if `git` fails or a hook script is not executable.
pub fn run_dev_hooks(repo_root: &Path, json: bool, quiet: bool) -> VspResult<ExitCode> {
    run_dev_hooks_with_options(
        repo_root,
        DevHooksOptions {
            dry_run: false,
            json,
            quiet,
        },
    )
}

/// Configures `git config core.hooksPath scripts/git-hooks` with explicit [`DevHooksOptions`].
///
/// When `opts.dry_run` is `true`, validates the hook scripts on disk and reports the planned
/// configuration without invoking `git config`.
///
/// # Errors
///
/// Same as [`run_dev_hooks`].
pub fn run_dev_hooks_with_options(repo_root: &Path, opts: DevHooksOptions) -> VspResult<ExitCode> {
    let target = "scripts/git-hooks";

    // Verify the hook BEFORE any `git config` write or success report.
    verify_hooks_usable(&repo_root.join(target))?;

    if opts.dry_run {
        if opts.json {
            let payload = DevHooksReportDto {
                dry_run: Some(true),
                hooks_path: target.to_string(),
                status: "dry_run".to_string(),
            };
            write_stdout(&to_canonical_json_string(&payload)?)?;
        } else if !opts.quiet {
            write_stdout_line(&format!(
                "vsp dev hooks (dry-run): would set core.hooksPath = {target}"
            ))?;
        }
        return Ok(ExitCode::Ok);
    }

    let git_bin = find_binary("git")
        .ok_or_else(|| VspError::Operational("git executable not found on PATH".to_string()))?;
    let get_out = Command::new(&git_bin)
        .arg("-C")
        .arg(repo_root)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .map_err(|err| VspError::Operational(format!("failed to invoke git: {err}")))?;

    let current = if get_out.status.success() {
        String::from_utf8_lossy(&get_out.stdout).trim().to_string()
    } else {
        String::new()
    };

    if current.is_empty() {
        let set_out = Command::new(&git_bin)
            .arg("-C")
            .arg(repo_root)
            .args(["config", "core.hooksPath", target])
            .output()
            .map_err(|err| VspError::Operational(format!("failed to invoke git config: {err}")))?;
        if !set_out.status.success() {
            return Err(VspError::Operational(format!(
                "git config core.hooksPath failed: {}",
                String::from_utf8_lossy(&set_out.stderr).trim()
            )));
        }
        if opts.json {
            let payload = DevHooksReportDto {
                dry_run: None,
                hooks_path: target.to_string(),
                status: "installed".to_string(),
            };
            write_stdout(&to_canonical_json_string(&payload)?)?;
        } else if !opts.quiet {
            write_stdout_line(&format!("vsp dev hooks: set core.hooksPath = {target}"))?;
        }
        return Ok(ExitCode::Ok);
    }

    if current == target {
        if opts.json {
            let payload = DevHooksReportDto {
                dry_run: None,
                hooks_path: target.to_string(),
                status: "already_installed".to_string(),
            };
            write_stdout(&to_canonical_json_string(&payload)?)?;
        } else if !opts.quiet {
            write_stdout_line(&format!(
                "vsp dev hooks: already installed (core.hooksPath = {target})"
            ))?;
        }
        return Ok(ExitCode::Ok);
    }

    Err(VspError::SafetyRefusal(format!(
        "refusing to overwrite existing core.hooksPath = {current} (expected unset or '{target}')"
    )))
}

fn verify_hooks_usable(hooks_dir: &Path) -> VspResult<()> {
    if !hooks_dir.is_dir() {
        return Err(VspError::Operational(format!(
            "hooks directory {} is missing; core.hooksPath was not changed",
            hooks_dir.display()
        )));
    }
    let pre_commit = hooks_dir.join("pre-commit");
    if !pre_commit.is_file() {
        return Err(VspError::Operational(format!(
            "required hook {} is missing; core.hooksPath was not changed",
            pre_commit.display()
        )));
    }
    fs::File::open(&pre_commit).map_err(|err| {
        VspError::Operational(format!(
            "hook {} is not readable: {err}",
            pre_commit.display()
        ))
    })?;

    let entries = fs::read_dir(hooks_dir).map_err(|err| {
        VspError::Operational(format!(
            "cannot list hooks directory {}: {err}",
            hooks_dir.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            VspError::Operational(format!(
                "cannot list hooks directory {}: {err}",
                hooks_dir.display()
            ))
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path)
                .map_err(|err| {
                    VspError::Operational(format!("cannot examine {}: {err}", path.display()))
                })?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(VspError::Operational(format!(
                    "hook {} is not executable; run 'chmod +x {}'",
                    path.display(),
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Options controlling [`audit_extensions_with_options`] and [`run_dev_audit_with_options`].
#[derive(Debug, Clone, Default)]
pub struct DevAuditOptions {
    /// Optional path to write the canonical JSON audit report atomically (`--out`).
    pub out: Option<PathBuf>,
    /// Optional newline- or JSON-array file of extension IDs to audit (`--extensions-file`).
    pub extensions_file: Option<PathBuf>,
    /// Optional profile names whose resolved extensions should be audited.
    pub profiles: Vec<String>,
    /// Override Visual Studio Marketplace `extensionquery` API URL (`--marketplace-url`).
    pub marketplace_url: Option<String>,
    /// Override Open VSX Registry API base URL (`--openvsx-url`).
    pub openvsx_url: Option<String>,
    /// Run strictly offline without querying registries (marks registry fields unobserved and
    /// exits `7` [`ExitCode::IncompleteObservation`]).
    pub offline: bool,
    /// Optional local VS Code extensions directory used for manifest/activation inspection.
    pub extensions_dir: Option<PathBuf>,
    /// Optional VSIX cache directory used for locked VSIX manifest/activation inspection.
    pub vsix_cache: Option<PathBuf>,
    /// Emit machine-readable JSON output on stdout (`--json`).
    pub json: bool,
    /// Suppress informational human stdout output (`--quiet`).
    pub quiet: bool,
}

/// Per-extension registry metadata, activation, and vetting audit record emitted by
/// `vsp dev audit --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionAuditRecordDto {
    /// Sorted `activationEvents` observed in the locked VSIX or local extension manifest.
    pub activation_events: Vec<String>,
    /// Primary security advisory URL/reference recorded in `catalog/extensions.jsonc`, if any.
    pub advisory: Option<String>,
    /// Version-scoped compromised releases recorded in `catalog/extensions.jsonc`.
    pub compromised_versions: Vec<String>,
    /// Lowercase extension identifier (`publisher.name`).
    pub id: String,
    /// Observed Marketplace (or Open VSX fallback) install/download count; `None` if unobserved.
    pub install_count: Option<u64>,
    /// Observed latest release timestamp (RFC 3339); `None` if unobserved.
    pub last_release_date: Option<String>,
    /// Observed license identifier or link; `None` if unobserved.
    pub license: Option<String>,
    /// Whether the extension is published on Visual Studio Marketplace; `None` if unobserved.
    pub marketplace_available: Option<bool>,
    /// Whether the publisher is domain-verified on Visual Studio Marketplace; `None` if unobserved.
    pub marketplace_verified_publisher: Option<bool>,
    /// Whether the extension is published on Open VSX; `None` if unobserved.
    pub open_vsx_available: Option<bool>,
    /// Whether the Open VSX publisher namespace is verified; `None` if unobserved.
    pub open_vsx_namespace_verified: Option<bool>,
    /// Selected upstream registry (`"marketplace"` or `"open-vsx"`) per registry preference rule.
    pub preferred_registry: Option<String>,
    /// Lowercase publisher prefix (`publisher`).
    pub publisher: String,
    /// `true` when the locked/local manifest declares the eager `*` startup activation event.
    pub startup_activation: bool,
    /// Catalog lifecycle status (`"active"`, `"superseded"`, `"removed"`, `"compromised"`, `"retired"`, or `"external"`).
    pub status: String,
    /// Security lock tier from `vsp.lock.json` (`1`, `2`, `3`), when locked.
    pub tier: Option<u8>,
    /// Effective verified-publisher status (Marketplace domain-verified or Open VSX verified namespace).
    pub verified_publisher: Option<bool>,
    /// Locked or observed latest extension version string.
    pub version: Option<String>,
}

/// Typed CLI JSON DTO emitted by `vsp dev audit --json` (Draft 2020-12 JSON Schema enabled).
///
/// Field declaration order matches canonical alphabetical camelCase wire serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevAuditReportDto {
    /// RFC 3339 UTC timestamp when this audit report was generated.
    pub audited_at: String,
    /// Number of extension records included in [`Self::records`].
    pub catalog_extension_count: usize,
    /// `true` when either Visual Studio Marketplace or Open VSX could not be reached (triggers exit `7`).
    pub incomplete_observation: bool,
    /// Whether Visual Studio Marketplace queries succeeded during this audit run.
    pub marketplace_reachable: bool,
    /// Whether Open VSX Registry queries succeeded during this audit run.
    pub open_vsx_reachable: bool,
    /// Deterministic sorted per-extension audit records.
    pub records: Vec<ExtensionAuditRecordDto>,
    /// Whether a `vsce-sign` VSIX signature verifier binary was discovered on this host.
    pub signature_verifier_available: bool,
    /// Filesystem path of the discovered `vsce-sign` verifier binary, if available.
    pub signature_verifier_path: Option<String>,
    /// Sorted extension IDs whose locked/local manifest activates eagerly on startup (`*`).
    pub startup_activation_extensions: Vec<String>,
    /// Sorted active pack extension IDs lacking a vetting record in `catalog/extensions.jsonc`.
    pub unvetted_extensions: Vec<String>,
    /// Human-readable audit warnings (unreachable registries, missing advisories, unverified Open VSX namespaces).
    pub warnings: Vec<String>,
}

fn collect_audit_extension_ids(
    catalog: &WorkspaceCatalog,
    opts: &DevAuditOptions,
) -> VspResult<Vec<String>> {
    if let Some(ref ext_file) = opts.extensions_file {
        if !ext_file.is_file() {
            return Err(VspError::TargetMissing(format!(
                "extensions file not found: {}",
                ext_file.display()
            )));
        }
        let raw = fs::read_to_string(ext_file).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", ext_file.display()))
        })?;
        let mut ids = BTreeSet::new();
        if let Ok(items) = serde_json::from_str::<Vec<ExtensionsFileItem>>(&raw) {
            for item in items {
                let id = item.extension_id().trim();
                if !id.is_empty() {
                    ids.insert(id.to_ascii_lowercase());
                }
            }
        } else {
            for line in raw.lines() {
                let no_comment = line.split('#').next().unwrap_or("").trim();
                if !no_comment.is_empty() {
                    ids.insert(no_comment.to_ascii_lowercase());
                }
            }
        }
        return Ok(ids.into_iter().collect());
    }
    if !opts.profiles.is_empty() {
        let mut ids = BTreeSet::new();
        for profile in &opts.profiles {
            let resolved = resolve_profile_recipe(catalog, profile, &[], &[], None, None)?;
            let compiled = compile_profile_extensions(catalog, &resolved)?;
            for entry in compiled {
                ids.insert(entry.identifier.id.to_ascii_lowercase());
            }
        }
        return Ok(ids.into_iter().collect());
    }
    Ok(catalog
        .extensions
        .extensions
        .keys()
        .map(|k| k.to_ascii_lowercase())
        .collect())
}

fn extract_local_manifest_facts_for_audit(
    catalog: &WorkspaceCatalog,
    ext_id: &str,
    cache_dir: &Path,
    local_manifests: &BTreeMap<String, Vec<(String, Vec<u8>)>>,
) -> Option<ManifestFacts> {
    let lock_entry = catalog
        .lockfile
        .as_ref()
        .and_then(|lf| lf.extensions.get(ext_id));
    let locked_ver = lock_entry
        .and_then(|e| e.version())
        .map(|v| v.as_str().to_string());
    let host_platform = current_lock_platform();

    // 1. Prefer SHA-256-verified cached Tier 1 VSIX on disk.
    if let Some(LockEntry::Tier1(t1)) = lock_entry {
        if let Some((sha, _url)) = tier1_target_for_host(t1, host_platform) {
            let cached = cache_dir.join(format!("{ext_id}-{sha}.vsix"));
            if cached.is_file() && is_zip_archive_file(&cached) {
                if let Ok(facts) = extract_vsix_manifest_facts(&cached) {
                    return Some(facts);
                }
            }
        }
    }

    // 2. Fallback to local installed extension manifest matching exact locked version (or latest
    //    local version for unlocked Tier 3 extensions).
    if let Some(candidates) = local_manifests.get(ext_id) {
        let raw_bytes = if let Some(ref req_ver) = locked_ver {
            candidates
                .iter()
                .find(|(v, _)| v == req_ver)
                .map(|(_, b)| b.as_slice())
        } else {
            candidates.first().map(|(_, b)| b.as_slice())
        };
        if let Some(bytes) = raw_bytes {
            if let Ok(facts) = extract_vsix_manifest_facts_from_bytes(bytes, &[]) {
                return Some(facts);
            }
        }
    }

    None
}

/// Runs the maintainer registry metadata, startup-activation, and vetting audit over `catalog`
/// and returns a structured [`DevAuditReportDto`].
///
/// Never runs during `vsp sync`. When `opts.offline` is `true` or either Visual Studio
/// Marketplace or Open VSX cannot be reached, unread fields remain `None` and
/// `report.incomplete_observation` is set to `true` (so [`run_dev_audit_with_options`] exits `7`).
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] or [`VspError::Operational`] if `--profile` or
/// `--extensions-file` cannot be resolved.
pub fn audit_extensions_with_options(
    catalog: &WorkspaceCatalog,
    opts: &DevAuditOptions,
) -> VspResult<DevAuditReportDto> {
    let audit_ids = collect_audit_extension_ids(catalog, opts)?;
    let settings = RuntimeSettings::from_env();
    let mp_url = opts
        .marketplace_url
        .as_deref()
        .unwrap_or_else(|| settings.effective_marketplace_api_url())
        .to_string();
    let ovsx_env = std::env::var("VSP_OPEN_VSX_API_URL").ok();
    let ovsx_url = opts
        .openvsx_url
        .as_deref()
        .or_else(|| ovsx_env.as_deref().filter(|s| !s.trim().is_empty()))
        .unwrap_or(DEFAULT_OPEN_VSX_API_URL)
        .to_string();

    let cache_dir = resolve_vsix_cache_dir(opts.vsix_cache.as_deref());
    let local_ext_dir = opts
        .extensions_dir
        .clone()
        .or_else(default_vscode_extensions_dir);
    let local_manifests = local_ext_dir
        .as_deref()
        .map(scan_local_extension_manifests)
        .unwrap_or_default();

    let verifier_path = probe_vsix_signature_verifier(None);
    let mut warnings: Vec<String> = Vec::new();
    let mut mp_map: BTreeMap<String, MarketplaceExtension> = BTreeMap::new();
    let mut ovsx_map: BTreeMap<String, Option<OpenVsxExtensionResponse>> = BTreeMap::new();

    let mut marketplace_reachable = !opts.offline;
    let mut open_vsx_reachable = !opts.offline;

    if opts.offline {
        warnings.push(
            "offline mode enabled: Visual Studio Marketplace and Open VSX metadata marked unobserved"
                .to_string(),
        );
    } else {
        let mp_agent = build_marketplace_http_agent();
        for chunk in audit_ids.chunks(40) {
            let req = ExtensionQueryRequest::for_audit_batch(chunk);
            match post_extension_query(&mp_agent, &mp_url, &req, "dev audit") {
                Ok(resp) => match resp.first_result_extensions() {
                    Ok(exts) => {
                        for ext in exts {
                            if let Some(full_id) = ext.full_id() {
                                mp_map.insert(full_id.to_ascii_lowercase(), ext.clone());
                            }
                        }
                    }
                    Err(err) => {
                        marketplace_reachable = false;
                        warnings.push(format!(
                            "Visual Studio Marketplace response incomplete: {err}"
                        ));
                        break;
                    }
                },
                Err(err) => {
                    marketplace_reachable = false;
                    warnings.push(format!("Visual Studio Marketplace unreachable: {err}"));
                    break;
                }
            }
        }

        let ovsx_agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .build()
            .into();
        for ext_id in &audit_ids {
            match fetch_open_vsx_extension(&ovsx_agent, &ovsx_url, ext_id) {
                Ok(entry) => {
                    ovsx_map.insert(ext_id.clone(), entry);
                }
                Err(err) => {
                    open_vsx_reachable = false;
                    warnings.push(format!("Open VSX registry unreachable: {err}"));
                    break;
                }
            }
        }
    }

    let mut pack_ext_ids: BTreeSet<String> = BTreeSet::new();
    for module in catalog.modules.values() {
        for ext_id in module
            .manifest
            .extensions
            .workspace
            .iter()
            .chain(module.manifest.extensions.profile.iter())
        {
            pack_ext_ids.insert(ext_id.to_ascii_lowercase());
        }
    }

    let mut records = Vec::with_capacity(audit_ids.len());
    let mut startup_activation_extensions = Vec::new();
    let mut unvetted_extensions = Vec::new();

    for ext_id in &audit_ids {
        let cat_rec = catalog.extension_record(ext_id);
        let publisher = cat_rec
            .map(|r| r.publisher.to_ascii_lowercase())
            .or_else(|| ext_id.split_once('.').map(|(p, _)| p.to_string()))
            .unwrap_or_default();
        let status = cat_rec
            .map(|r| r.status.as_str().to_string())
            .unwrap_or_else(|| "external".to_string());
        let advisory = cat_rec.and_then(|r| r.advisory.clone());
        let compromised_versions = cat_rec
            .map(|r| r.compromised_versions.clone())
            .unwrap_or_default();

        if let Some(rec) = cat_rec {
            if !rec.has_valid_compromise_advisory() {
                warnings.push(format!(
                    "compromise record '{ext_id}' is missing a primary advisory reference"
                ));
            }
            if rec.status == ExtensionStatus::Active
                && pack_ext_ids.contains(ext_id)
                && rec.vetting.is_none()
            {
                unvetted_extensions.push(ext_id.clone());
            }
        }

        let lock_entry = catalog
            .lockfile
            .as_ref()
            .and_then(|lf| lf.extensions.get(ext_id));
        let tier = lock_entry.map(LockEntry::tier);
        let locked_ver = lock_entry
            .and_then(LockEntry::version)
            .map(|v| v.as_str().to_string());

        let local_facts =
            extract_local_manifest_facts_for_audit(catalog, ext_id, &cache_dir, &local_manifests);
        let startup_activation = local_facts
            .as_ref()
            .is_some_and(ManifestFacts::has_startup_activation);
        if startup_activation {
            startup_activation_extensions.push(ext_id.clone());
        }
        let activation_events = local_facts
            .as_ref()
            .map(|f| f.activation_events.clone())
            .unwrap_or_default();
        let manifest_license = local_facts.as_ref().and_then(|f| f.license.clone());

        let mp_ext = marketplace_reachable.then(|| mp_map.get(ext_id)).flatten();
        let marketplace_available = marketplace_reachable.then(|| mp_ext.is_some());
        let marketplace_verified_publisher =
            mp_ext.and_then(MarketplaceExtension::is_verified_publisher);

        let ovsx_entry = open_vsx_reachable
            .then(|| ovsx_map.get(ext_id).and_then(Option::as_ref))
            .flatten();
        let open_vsx_available = open_vsx_reachable.then(|| ovsx_entry.is_some());
        let open_vsx_namespace_verified =
            ovsx_entry.map(OpenVsxExtensionResponse::is_namespace_verified);

        let install_count = mp_ext
            .and_then(MarketplaceExtension::install_count)
            .or_else(|| ovsx_entry.and_then(|o| o.download_count));
        let last_release_date = mp_ext
            .and_then(MarketplaceExtension::latest_release_date)
            .map(str::to_string)
            .or_else(|| ovsx_entry.and_then(|o| o.timestamp.clone()));
        let license = manifest_license
            .or_else(|| ovsx_entry.and_then(|o| o.license.clone()))
            .or_else(|| {
                mp_ext
                    .and_then(|e| e.versions.as_deref())
                    .and_then(|vs| vs.first())
                    .and_then(|v| v.license_link())
                    .map(str::to_string)
            });
        let verified_publisher = marketplace_verified_publisher.or(open_vsx_namespace_verified);
        let version = locked_ver
            .or_else(|| {
                mp_ext
                    .and_then(|e| e.versions.as_deref())
                    .and_then(|vs| vs.first())
                    .and_then(|v| v.trimmed_version())
                    .map(str::to_string)
            })
            .or_else(|| ovsx_entry.and_then(|o| o.version.clone()));

        let preferred_registry = match (marketplace_available, open_vsx_available) {
            (Some(mp_ok), Some(ovsx_ok)) => select_preferred_registry(
                mp_ok,
                ovsx_ok,
                open_vsx_namespace_verified.unwrap_or(false),
                false,
            )
            .selected
            .map(|s| s.as_str().to_string()),
            (Some(true), None) => Some(
                crate::marketplace::RegistrySource::Marketplace
                    .as_str()
                    .to_string(),
            ),
            (None, Some(true)) => Some(
                crate::marketplace::RegistrySource::OpenVsx
                    .as_str()
                    .to_string(),
            ),
            _ => None,
        };

        records.push(ExtensionAuditRecordDto {
            activation_events,
            advisory,
            compromised_versions,
            id: ext_id.clone(),
            install_count,
            last_release_date,
            license,
            marketplace_available,
            marketplace_verified_publisher,
            open_vsx_available,
            open_vsx_namespace_verified,
            preferred_registry,
            publisher,
            startup_activation,
            status,
            tier,
            verified_publisher,
            version,
        });
    }

    startup_activation_extensions.sort();
    unvetted_extensions.sort();

    let incomplete_observation = !marketplace_reachable || !open_vsx_reachable;
    Ok(DevAuditReportDto {
        audited_at: Rfc3339Timestamp::now_utc().to_rfc3339_utc_secs(),
        catalog_extension_count: records.len(),
        incomplete_observation,
        marketplace_reachable,
        open_vsx_reachable,
        records,
        signature_verifier_available: verifier_path.is_some(),
        signature_verifier_path: verifier_path.map(|p| p.display().to_string()),
        startup_activation_extensions,
        unvetted_extensions,
        warnings,
    })
}

/// Runs `vsp dev audit`, optionally writing the JSON report to `opts.out`, emitting stdout
/// safely (handling `BrokenPipe`), and returning [`ExitCode::IncompleteObservation`] (`7`)
/// whenever a registry could not be reached.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if `opts.out` is a symlink, or
/// [`VspError::Operational`] on filesystem/serialization errors.
pub fn run_dev_audit_with_options(
    catalog: &WorkspaceCatalog,
    opts: &DevAuditOptions,
) -> VspResult<ExitCode> {
    let report = audit_extensions_with_options(catalog, opts)?;
    let canonical = to_canonical_json_string(&report)?;

    if let Some(ref out_path) = opts.out {
        if let Ok(meta) = fs::symlink_metadata(out_path) {
            if meta.file_type().is_symlink() {
                return Err(VspError::SafetyRefusal(format!(
                    "vsp dev audit: refusing to write through symlink {}",
                    out_path.display()
                )));
            }
        }
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|err| {
                    VspError::Operational(format!(
                        "vsp dev audit: failed to create parent directory {}: {err}",
                        parent.display()
                    ))
                })?;
            }
        }
        write_file_atomic(out_path, canonical.as_bytes(), 0o644, false)?;
    }

    if opts.json {
        write_stdout(&canonical)?;
    } else if !opts.quiet {
        for warn in &report.warnings {
            let _ = writeln!(io::stderr(), "warning: {warn}");
        }
        write_stdout_line(&format!(
            "vsp dev audit: audited {} extension(s) (marketplace={}, open-vsx={}, startup_activation={}, unvetted={}, signature_verifier={})",
            report.catalog_extension_count,
            if report.marketplace_reachable { "reachable" } else { "unreachable" },
            if report.open_vsx_reachable { "reachable" } else { "unreachable" },
            report.startup_activation_extensions.len(),
            report.unvetted_extensions.len(),
            if report.signature_verifier_available { "available" } else { "missing" },
        ))?;
        if !report.startup_activation_extensions.is_empty() {
            write_stdout_line(&format!(
                "startup activation (*): {}",
                report.startup_activation_extensions.join(", ")
            ))?;
        }
    }

    if report.incomplete_observation {
        Ok(ExitCode::IncompleteObservation)
    } else {
        Ok(ExitCode::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_loader::load_from_dir;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repo root")
            .to_path_buf()
    }

    #[test]
    fn semver_range_evaluator_matches_vscode_engines() {
        // Caret semantics (`^`)
        assert!(semver_satisfies("1.147.0", "^1.80.0"));
        assert!(!semver_satisfies("1.79.0", "^1.80.0"));
        assert!(!semver_satisfies("2.0.0", "^1.80.0"));
        assert!(semver_satisfies("0.8.5", "^0.8.0"));
        assert!(!semver_satisfies("0.9.0", "^0.8.0"));
        assert!(semver_satisfies("0.0.3", "^0.0.3"));
        assert!(!semver_satisfies("0.0.4", "^0.0.3"));
        assert!(semver_satisfies("1.85.0", "^v1.80.0-insider"));

        // Tilde semantics (`~`)
        assert!(semver_satisfies("1.80.9", "~1.80.0"));
        assert!(!semver_satisfies("1.81.0", "~1.80.0"));
        assert!(!semver_satisfies("1.79.9", "~1.80.0"));

        // Compound space-AND and OR (`||`)
        assert!(semver_satisfies("1.147.0", ">= 1.80.0 <2.0.0"));
        assert!(!semver_satisfies("2.0.0", ">= 1.80.0 <2.0.0"));
        assert!(semver_satisfies("1.147.0", "^1.99.0 || ^1.100.0"));
        assert!(!semver_satisfies("1.50.0", "^1.99.0 || ^1.100.0"));

        // Wildcards (`*`, `x`, `X`) and bare exact vs partial versions
        assert!(semver_satisfies("1.147.0", "*"));
        assert!(semver_satisfies("1.147.0", "x"));
        assert!(semver_satisfies("1.147.0", "1.x"));
        assert!(semver_satisfies("1.147.0", "1.X"));
        assert!(semver_satisfies("1.80.5", "1.80.x"));
        assert!(!semver_satisfies("1.81.0", "1.80.x"));
        assert!(semver_satisfies("1.80.5", "=1.80.x"));
        assert!(semver_satisfies("1.80.0", "1.80.0"));
        assert!(!semver_satisfies("1.80.1", "1.80.0"));
        assert!(semver_satisfies("1.80.5", "1.80"));
        assert!(!semver_satisfies("1.81.0", "1.80"));

        // Prerelease VS Code version + invalid inputs
        assert!(semver_satisfies("1.147.0-insider", "^1.80.0"));
        assert!(!semver_satisfies("not-a-version", "^1.80.0"));
        assert!(!semver_satisfies("1.147.0", "not-a-range"));
    }

    /// Astra A03: missing engine metadata is missing evidence, not `*`.
    #[test]
    fn missing_engine_metadata_is_not_treated_as_compatible() {
        use crate::marketplace::SelectedCompatVersion;

        let parse_ext = |val: serde_json::Value| -> MarketplaceExtension {
            serde_json::from_value(val).expect("parse marketplace ext")
        };

        let with_engine = parse_ext(
            serde_json::json!({"versions": [{"version": "1.2.3", "properties": [
            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "^1.80.0"}]}]}),
        );
        assert_eq!(
            with_engine
                .pick_compat_version("a.b")
                .expect("valid engine"),
            Some(SelectedCompatVersion {
                version: "1.2.3".to_string(),
                engine: "^1.80.0".to_string(),
                prerelease: false,
            })
        );
        let explicit_star = parse_ext(
            serde_json::json!({"versions": [{"version": "1.0.0", "properties": [
            {"key": "Microsoft.VisualStudio.Code.Engine", "value": "*"}]}]}),
        );
        assert!(matches!(
            explicit_star.pick_compat_version("a.b"),
            Ok(Some(_))
        ));

        for missing in [
            serde_json::json!({"versions": [{"version": "1.2.3"}]}),
            serde_json::json!({"versions": [{"version": "1.2.3", "properties": []}]}),
            serde_json::json!({"versions": [{"version": "1.2.3", "properties": [
                {"key": "Microsoft.VisualStudio.Code.Engine", "value": " "}]}]}),
            serde_json::json!({"versions": [{"properties": []}]}),
        ] {
            let ext = parse_ext(missing.clone());
            let err = ext
                .pick_compat_version("a.b")
                .expect_err(&format!("expected err for {missing}"));
            assert_eq!(err.exit_code(), ExitCode::IncompleteObservation);
        }
        assert_eq!(
            parse_ext(serde_json::json!({"versions": []}))
                .pick_compat_version("a.b")
                .expect("empty versions"),
            None
        );
    }

    /// Astra A04: the hook is verified before `core.hooksPath` is written, and `dry_run`
    /// never mutates git config.
    #[cfg(unix)]
    #[test]
    fn dev_hooks_requires_executable_pre_commit_before_git_config() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().expect("tmp");
        let repo = tmp.path();
        let init = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["init", "-q"])
            .status()
            .expect("git init");
        assert!(init.success());
        let hooks_path = || {
            let out = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["config", "--get", "core.hooksPath"])
                .output()
                .expect("git config");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        assert_eq!(
            run_dev_hooks(repo, false, true)
                .expect_err("missing dir")
                .exit_code(),
            ExitCode::Operational
        );
        let hooks = repo.join("scripts/git-hooks");
        fs::create_dir_all(&hooks).expect("mkdir hooks");
        assert!(run_dev_hooks(repo, false, true).is_err());
        let pre_commit = hooks.join("pre-commit");
        fs::write(&pre_commit, "#!/bin/sh\nexit 0\n").expect("write hook");
        fs::set_permissions(&pre_commit, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(run_dev_hooks(repo, false, true).is_err());
        assert_eq!(
            hooks_path(),
            "",
            "core.hooksPath must not be set by a refused run"
        );

        // Usable hook: dry-run succeeds with ZERO git config mutations.
        fs::set_permissions(&pre_commit, fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(
            run_dev_hooks_with_options(
                repo,
                DevHooksOptions {
                    dry_run: true,
                    json: false,
                    quiet: true,
                }
            )
            .expect("dry-run hooks"),
            ExitCode::Ok
        );
        assert_eq!(hooks_path(), "", "dry-run must not set core.hooksPath");

        assert_eq!(
            run_dev_hooks(repo, false, true).expect("install"),
            ExitCode::Ok
        );
        assert_eq!(hooks_path(), "scripts/git-hooks");
        assert_eq!(
            run_dev_hooks(repo, false, true).expect("again"),
            ExitCode::Ok
        );

        fs::set_permissions(&pre_commit, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(run_dev_hooks(repo, false, true).is_err());
    }

    /// Astra A05: a missing source document fails the docs check.
    #[test]
    fn dev_docs_check_fails_when_a_source_document_is_missing() {
        let mut catalog = load_from_dir(&repo_root()).expect("catalog");
        let tmp = tempfile::TempDir::new().expect("tmp");
        catalog.root = tmp.path().to_path_buf();
        let err = run_dev_docs(&catalog, true, false, false, true).expect_err("no sources");
        assert_eq!(err.exit_code(), ExitCode::Operational);
        assert!(err.to_string().contains("docs/rust.md"));

        fs::create_dir_all(tmp.path().join("docs")).expect("mkdir docs");
        fs::copy(
            repo_root().join("docs/rust.md"),
            tmp.path().join("docs/rust.md"),
        )
        .expect("copy rust.md");
        let err = run_dev_docs(&catalog, true, false, false, true).expect_err("no README");
        assert!(err.to_string().contains("README.md"));
    }

    /// SOL-08 + CARBON-09: `dev docs` renders `Packs` without dead `exports/*.code-profile`
    /// markdown links, honors `dry_run = true` with zero writes, and passes `--check` after `--write`.
    #[test]
    fn dev_docs_round_trip_renders_packs_and_honors_dry_run() {
        let root = repo_root();
        let mut catalog = load_from_dir(&root).expect("v2 catalog");
        let tmp = tempfile::TempDir::new().expect("tmp");
        fs::create_dir_all(tmp.path().join("docs")).expect("mkdir docs");
        fs::copy(root.join("docs/rust.md"), tmp.path().join("docs/rust.md")).expect("copy rust.md");
        fs::copy(root.join("README.md"), tmp.path().join("README.md")).expect("copy README.md");
        for doc in AGENT_DOC_FILES {
            fs::copy(root.join(doc), tmp.path().join(doc)).expect("copy agent doc");
        }
        catalog.root = tmp.path().to_path_buf();

        let readme_before = fs::read_to_string(tmp.path().join("README.md")).expect("read before");

        // Dry-run write must perform zero writes.
        let dry = run_dev_docs_with_options(
            &catalog,
            DevDocsOptions {
                check: false,
                write: true,
                dry_run: true,
                json: false,
                quiet: true,
            },
        )
        .expect("dry-run docs");
        assert_eq!(dry, ExitCode::Ok);
        assert_eq!(
            fs::read_to_string(tmp.path().join("README.md")).expect("read after dry"),
            readme_before,
            "dry-run must not modify README.md"
        );

        // Real `--write` updates README.md to the new Packs matrix without dead links.
        let wrote = run_dev_docs(&catalog, false, true, false, true).expect("docs write");
        assert_eq!(wrote, ExitCode::Ok);
        let readme_after = fs::read_to_string(tmp.path().join("README.md")).expect("read after");
        assert!(readme_after.contains("### Packs (`packs/`)"));
        assert!(readme_after
            .contains("| Profile | Description | Included Packs | Extensions | Bundle Artifact |"));
        assert!(!readme_after.contains("](exports/"));

        // Follow-up `--check` passes cleanly.
        let checked = run_dev_docs(&catalog, true, false, false, true).expect("docs check");
        assert_eq!(checked, ExitCode::Ok);
    }

    /// CARBON-09: `dev pins --refresh` with `dry_run = true` performs ZERO file writes and
    /// ZERO VSIX cache writes.
    #[test]
    fn dev_pins_refresh_dry_run_performs_zero_writes() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let tmp = tempfile::TempDir::new().expect("tmp");
        let lock_path = tmp.path().join("vsp.lock.json");
        let cache_dir = tmp.path().join("cache");
        let initial = serde_json::json!({
            "version": 2,
            "pinRequired": false,
            "platforms": ["darwin-arm64", "universal"],
            "extensions": {
                "editorconfig.editorconfig": {
                    "tier": 1,
                    "universal": true,
                    "status": "pending_refresh",
                    "targets": {}
                }
            }
        })
        .to_string();
        fs::write(&lock_path, &initial).expect("write lock");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw);
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let cl = text[..head_end]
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
                let (ct, body) = if req.starts_with("POST") {
                    let payload = serde_json::json!({"results":[{"extensions":[{"versions":[{
                        "version": "1.0.0",
                        "properties": [],
                        "files": [{"assetType":"Microsoft.VisualStudio.Services.VSIXPackage","source":format!("http://{addr}/p.vsix")}]
                    }]}]}]});
                    ("application/json", payload.to_string().into_bytes())
                } else {
                    ("application/octet-stream", b"dry-run-bytes".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });

        let api_url = format!("http://{addr}/query");
        let code = refresh_lockfile_with_request(&RefreshLockfileRequest {
            catalog_root: tmp.path(),
            lock_path: &lock_path,
            dry_run: true,
            accept_manifest_changes: false,
            json: false,
            quiet: true,
            api_url: &api_url,
            allow_test: true,
            cache_dir: Some(&cache_dir),
        })
        .expect("dry-run refresh");
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(
            fs::read_to_string(&lock_path).expect("read lock"),
            initial,
            "dry-run refresh must not modify vsp.lock.json"
        );
        assert!(
            !cache_dir.exists(),
            "dry-run refresh must not create or write VSIX cache files"
        );
    }
}
