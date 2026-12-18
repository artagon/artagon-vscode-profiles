//! Maintainer operations backing `vsp dev pins`, `vsp dev compat`, `vsp dev docs`,
//! `vsp dev golden`, and `vsp dev hooks`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use crate::exit_codes::{write_stdout, write_stdout_line, ExitCode, VspError, VspResult};
use crate::marketplace::{
    post_extension_query, ExtensionQueryRequest, MarketplaceExtension, FLAGS_COMPAT_ALL_VERSIONS,
    FLAGS_COMPAT_LATEST,
};
use crate::model::{ExtensionPinsManifest, PinVsixUrl, PinsLoadState, UxPreset, WorkspaceCatalog};
use crate::provenance::write_file_atomic;
use crate::resolver::{
    compare_golden_oracle, compile_golden_snapshot, compile_profile_extensions,
    resolve_profile_recipe, to_canonical_json_string, GoldenAggregateDiff, GoldenBaselineSnapshot,
    GoldenChangeKind, GoldenDiffReport, GoldenDigestPair, GoldenOracleFixture, GoldenPresetDiff,
    GOLDEN_BASELINE_REL_PATH, GOLDEN_FIXTURE_REL_PATH,
};
use crate::schema_loader::{
    parse_lockfile_manifest_bytes, LockEntry, LockEntryStatus, LockTargetDigest, LockfileManifest,
    RawLockEntryDto, RawLockTargetDigestDto, RawLockfileDto, Tier1Lock, Tier2Lock,
};
use crate::settings::RuntimeSettings;
use crate::types::{
    redact_url_userinfo, CleanSemver, HostPlatform, MarketplaceVsixUrl, Rfc3339Timestamp,
    SemverVersion, Sha256Hex, VsixDownloadUrl,
};
use crate::vscode::{find_binary, find_code_binary, run_code_command};
use crate::vsix::{
    build_marketplace_http_agent, build_vsix_http_agent, catalog_is_embedded,
    download_and_cache_vsix_with_agent, load_lockfile_strict, query_marketplace_extension_versions,
    query_marketplace_universal_pin_with_agent,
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
    now: Rfc3339Timestamp,
    emit_stdout: bool,
}

/// Parameters for refreshing a v2.2 `vsp.lock.json` against an explicit Marketplace endpoint.
struct RefreshLockfileRequest<'a> {
    catalog_root: &'a Path,
    lock_path: &'a Path,
    dry_run: bool,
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
        json,
        quiet,
        api_url,
        allow_test,
        cache_dir: cache_dir.as_deref(),
    })
}

fn refresh_tier1_universal(
    ctx: &LockfileRefreshContext<'_>,
    ext_id: &str,
) -> VspResult<RefreshedLockEntry> {
    let versions = query_marketplace_extension_versions(ctx.mp_agent, ext_id, ctx.api_url)?;
    let (chosen_ver, vsix_url_raw) = versions
        .into_iter()
        .find_map(|v| {
            let is_universal = v
                .target_platform
                .as_deref()
                .is_none_or(|tp| tp.eq_ignore_ascii_case("universal"));
            if !v.is_prerelease && is_universal {
                v.vsix_url.map(|url| (v.version, url))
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
                sha256: Some(sha_str),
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
) -> VspResult<Option<RefreshedLockEntry>> {
    let versions = query_marketplace_extension_versions(ctx.mp_agent, ext_id, ctx.api_url)?;
    let mut matched_targets: Vec<(HostPlatform, Sha256Hex, RefreshVsixUrl)> = Vec::new();
    let mut selected_version: Option<SemverVersion> = None;

    for &plat in lock_platforms {
        let matched = versions.iter().find_map(|v| {
            let plat_match = v
                .target_platform
                .as_deref()
                .is_some_and(|tp| tp.eq_ignore_ascii_case(plat.as_str()));
            if !v.is_prerelease && plat_match {
                v.vsix_url.as_deref().map(|url| (&v.version, url))
            } else {
                None
            }
        });
        if let Some((ver_raw, vsix_url_raw)) = matched {
            let validated_url = RefreshVsixUrl::parse(vsix_url_raw, ctx.allow_test)?;
            let sha_raw = download_and_cache_vsix_with_agent(
                ctx.vsix_agent,
                validated_url.as_str(),
                ext_id,
                ctx.effective_cache,
                ctx.allow_test,
            )?;
            let sha256 = Sha256Hex::try_new(sha_raw)?;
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
            sha256: None,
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
                Tier1Lock::VerifiedUniversal { .. }
                | Tier1Lock::PendingRefresh {
                    universal: Some(true),
                    ..
                },
            ) => {
                match refresh_tier1_universal(&ctx, ext_id)? {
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
                Tier1Lock::VerifiedPlatform { .. }
                | Tier1Lock::PendingRefresh {
                    universal: Some(false) | None,
                    ..
                },
            ) => match refresh_tier1_platform(&ctx, ext_id, &lock_platforms)? {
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
            },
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
