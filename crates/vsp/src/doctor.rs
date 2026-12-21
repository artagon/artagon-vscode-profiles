//! Read-only environment, catalog, lockfile, Default-profile security, user-configuration,
//! and parallelized live VS Code auditor powering `vsp doctor [--strict]`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::thread;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::exit_codes::{ExitCode, VspError};
use crate::jsonc::parse_jsonc_value;
use crate::model::{JsonValueType, TypedJsonValue, WorkspaceCatalog};
use crate::policy::{audit_workspace_autonomy_settings, validate_repository};
use crate::provenance::{load_profile_provenance, ProfileProvenance};
use crate::schema_loader::{LockEntry, LockEntryStatus, LockfileManifest, Tier1Lock, Tier2Lock};
use crate::settings::RuntimeSettings;
use crate::types::{CleanSemver, ProfileName};
use crate::user_config::{ExtensionTrustTier, UserConfig, UserOverlay, USER_UNLOCKED_LABEL};
use crate::vscode::{
    find_code_binary, find_storage_profile_location, list_installed_extensions,
    list_storage_profiles, resolve_vscode_store_with_settings, run_code_command,
    InstalledExtension,
};
use crate::vsix::{
    evaluate_auto_update_delay, find_exempt_publisher_drifts,
    is_auto_update_delay_exempt_publisher, load_lockfile_strict, SignatureStatus, MAX_VSIX_WORKERS,
};

const OPTIONAL_RTK_NOT_ENABLED_MSG: &str = "optional rtk-terminal wrappers not enabled";

/// Maximum allowed minor-version delta between the installed VS Code host binary and the
/// declared policy baseline before `vsp doctor` emits a version-skew warning.
pub const MAX_ALLOWED_VSCODE_MINOR_DRIFT: u64 = 4;

/// Severity of an individual [`DoctorCheck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckSeverity {
    /// Check passed cleanly.
    Pass,
    /// Advisory warning (treated as failure under `--strict`).
    Warn,
    /// Hard operational, catalog, or security failure.
    Fail,
}

/// Exhaustive diagnostic category emitted by `vsp doctor`.
///
/// Serializes to the exact kebab-case wire strings (`"catalog"`, `"default-profile"`,
/// `"user-config"`, etc.) and implements [`PartialEq<&str>`] so callers comparing
/// `check.category == "rtk"` continue compiling alongside exhaustive `match` checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DoctorCategory {
    /// Repository catalog, module DAG, security deny-list, and UX symmetry audit (`"catalog"`).
    Catalog,
    /// VS Code `code` CLI availability check (`"code"`).
    Code,
    /// Default-profile APPLICATION-scope security expectations (`"default-profile"`).
    DefaultProfile,
    /// Live extension enumeration across Default and named profiles (`"extensions"`).
    Extensions,
    /// Host operating system and VS Code baseline compatibility check (`"host"`).
    Host,
    /// Unified `vsp.lock.json` integrity and pending pin summary (`"lockfile"`).
    Lockfile,
    /// Pin override (`ARTAGON_VSCODE_PINS_FILE`) or installed pin version drift (`"pins"`).
    Pins,
    /// Recorded sync provenance warnings (`--allow-unlocked`, trust bypass, unpinned Tier 2; `"provenance"`).
    Provenance,
    /// Conditional XDG RTK shell wrapper presence audit (`"rtk"`).
    Rtk,
    /// Live security findings such as installed compromised extensions (`"security"`).
    Security,
    /// VS Code `globalStorage/storage.json` profile enumeration audit (`"storage"`).
    Storage,
    /// VS Code store path resolution audit (`"store"`).
    Store,
    /// Personal `${XDG_CONFIG_HOME:-~/.config}/vsp/config.jsonc` audit (`"user-config"`).
    UserConfig,
}

impl DoctorCategory {
    /// Returns the canonical kebab-case wire string for this diagnostic category.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::Code => "code",
            Self::DefaultProfile => "default-profile",
            Self::Extensions => "extensions",
            Self::Host => "host",
            Self::Lockfile => "lockfile",
            Self::Pins => "pins",
            Self::Provenance => "provenance",
            Self::Rtk => "rtk",
            Self::Security => "security",
            Self::Storage => "storage",
            Self::Store => "store",
            Self::UserConfig => "user-config",
        }
    }
}

impl fmt::Display for DoctorCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for DoctorCategory {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<&str> for DoctorCategory {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for DoctorCategory {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<String> for DoctorCategory {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<DoctorCategory> for &str {
    fn eq(&self, other: &DoctorCategory) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<DoctorCategory> for str {
    fn eq(&self, other: &DoctorCategory) -> bool {
        self == other.as_str()
    }
}

impl PartialEq<DoctorCategory> for String {
    fn eq(&self, other: &DoctorCategory) -> bool {
        self.as_str() == other.as_str()
    }
}

/// Typed APPLICATION-scope Default-profile setting expectation evaluated by `vsp doctor`.
///
/// Pairs each setting key with a strictly typed [`TypedJsonValue`] (guaranteeing JSON type and
/// expected value match by construction) and its human-readable security rationale.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpectationSpec {
    /// VS Code setting key audited in the Default profile (for example `"telemetry.telemetryLevel"`).
    pub key: String,
    /// Strictly typed expected JSON value.
    pub expected: TypedJsonValue,
    /// Human-readable security rationale emitted when the setting is missing or mismatched.
    pub reason: String,
}

impl ExpectationSpec {
    /// Returns the expected [`JsonValueType`] implied by [`Self::expected`].
    #[must_use]
    pub const fn expected_type(&self) -> JsonValueType {
        self.expected.value_type()
    }

    /// Returns `true` when `actual` matches [`Self::expected`] in both JSON type and value.
    #[must_use]
    pub fn matches(&self, actual: &Value) -> bool {
        self.expected.matches_json(actual)
    }
}

/// Single diagnostic finding emitted by [`run_doctor`].
#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    /// Severity (`pass`, `warn`, or `fail`).
    pub severity: CheckSeverity,
    /// Logical check category (e.g. `catalog`, `lockfile`, `default-profile`, `extensions`, `rtk`).
    pub category: DoctorCategory,
    /// Human-readable diagnostic message.
    pub message: String,
}

/// Aggregated diagnostic report produced by [`run_doctor`] / [`run_doctor_with_options`].
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    /// Ordered list of diagnostic checks executed.
    pub checks: Vec<DoctorCheck>,
    /// Number of `pass` checks.
    pub passes: usize,
    /// Number of `warn` checks.
    pub warns: usize,
    /// Number of `fail` checks.
    pub fails: usize,
    /// `true` when external observation (e.g., `code --list-extensions`) failed.
    pub incomplete_observation: bool,
    /// Whether `--strict` mode was requested.
    pub strict: bool,
    /// Number of Tier 1 lock entries in `vsp.lock.json` currently marked `pending_refresh`
    /// (informational count; does not by itself fail `--strict`).
    pub pending_tier1_pins: usize,
    /// Number of Tier 2 lock entries in `vsp.lock.json` currently lacking a verified version
    /// (`pending_refresh` / `version: null`; informational count).
    pub pending_tier2_pins: usize,
    /// Catalog-external extensions that the user configuration enables by exact ID
    /// (Tier 3 `user-unlocked`), sorted and unique. Omitted from JSON when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub user_unlocked_extensions: Vec<String>,
}

impl DoctorReport {
    /// Computes the authoritative [`ExitCode`] for this audit report:
    /// - `7` (`IncompleteObservation`) when any live observation failed
    /// - `1` (`Operational`) when any check failed, or when `strict` and `warns > 0`
    /// - `0` (`Ok`) when clean.
    #[must_use]
    pub const fn exit_code(&self) -> ExitCode {
        if self.incomplete_observation {
            ExitCode::IncompleteObservation
        } else if self.fails > 0 || (self.strict && self.warns > 0) {
            ExitCode::Operational
        } else {
            ExitCode::Ok
        }
    }

    fn record(
        &mut self,
        severity: CheckSeverity,
        category: DoctorCategory,
        message: impl Into<String>,
    ) {
        match severity {
            CheckSeverity::Pass => self.passes += 1,
            CheckSeverity::Warn => self.warns += 1,
            CheckSeverity::Fail => self.fails += 1,
        }
        self.checks.push(DoctorCheck {
            severity,
            category,
            message: message.into(),
        });
    }
}

/// Runs the full read-only `vsp doctor` audit.
///
/// Equivalent to [`run_doctor_with_options`] with `user_config = None`. Callers that also
/// invoke [`audit_user_config`] afterward automatically have `defaults.rtkTerminal = true`
/// reflected in the `rtk` check.
///
/// Audits:
/// 1. Repository catalog, module DAG, security deny-list, pins, and UX symmetry.
/// 2. Unified fail-closed `vsp.lock.json` lockfile integrity and informational pending pin
///    counts (`pending_tier1_pins`, `pending_tier2_pins`), plus active
///    `ARTAGON_VSCODE_PINS_FILE` override detection.
/// 3. Default-profile APPLICATION-scope security keys derived from
///    `catalog.policy.default_profile_expectations` layered on the built-in floor
///    (`telemetry.telemetryLevel == "off"`,
///    `security.workspace.trust.untrustedFiles == "prompt"`, and exact JSON string
///    `extensions.autoUpdate == "off"`).
/// 4. Conditional XDG RTK shell wrapper audit: emits `PASS` (`optional rtk-terminal wrappers
///    not enabled`) when wrappers are absent unless `user_config.defaults.rtk_terminal == true`
///    or any synced profile provenance includes `rtk-terminal`.
/// 5. Parallelized live VS Code extension scan across `default` and all profiles in
///    `storage.json` on a bounded 4-worker pool ([`MAX_VSIX_WORKERS`]): flags compromised
///    extensions as `FAIL`, pin version drift and provenance bypasses (`--allow-unlocked`,
///    publisher allowlist bypass, `ARTAGON_VSCODE_PINS_FILE` override, unpinned Tier 2 IDs) as
///    `WARN`, and failed `code --list-extensions` probes or missing `code`/store as
///    `incomplete_observation = true` (exit `7`).
#[must_use]
pub fn run_doctor(
    catalog: &WorkspaceCatalog,
    vscode_data_dir: Option<&Path>,
    strict: bool,
) -> DoctorReport {
    run_doctor_with_options(catalog, vscode_data_dir, strict, None)
}

/// Observed host operating system metadata evaluated by [`evaluate_host_os_support`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostOsInfo {
    /// Normalized OS family (`"macos"`, `"linux"`, or `"windows"`).
    pub os: String,
    /// OS release version string (for example `"15.3"` on macOS or `"ubuntu-24.04"` on Linux).
    pub release: String,
    /// CPU architecture (for example `"aarch64"`, `"arm64"`, `"x86_64"`, or `"armv7l"`).
    pub arch: String,
}

impl HostOsInfo {
    /// Parses a colon-delimited test override specification `"<os>:<release>:<arch>"`.
    #[must_use]
    pub fn parse_spec(raw: &str) -> Option<Self> {
        let mut parts = raw.trim().splitn(3, ':');
        let os = parts.next()?.trim().to_ascii_lowercase();
        let release = parts.next()?.trim().to_string();
        let arch = parts.next()?.trim().to_ascii_lowercase();
        if os.is_empty() || release.is_empty() || arch.is_empty() {
            return None;
        }
        Some(Self { os, release, arch })
    }
}

/// Evaluates whether an installed VS Code host version has drifted more than
/// [`MAX_ALLOWED_VSCODE_MINOR_DRIFT`] (4) minor versions ahead of or behind `baseline_version`.
///
/// Returns `None` if either version string cannot be parsed as `MAJOR.MINOR.PATCH`.
#[must_use]
pub fn evaluate_vscode_version_skew(
    host_version: &str,
    baseline_version: &str,
) -> Option<(CheckSeverity, String)> {
    let host = CleanSemver::parse(host_version).ok()?;
    let base = CleanSemver::parse(baseline_version).ok()?;
    let host_str = host.to_string();
    let base_str = base.to_string();
    let (h_maj, h_min) = parse_major_minor(&host_str)?;
    let (b_maj, b_min) = parse_major_minor(&base_str)?;

    if h_maj > b_maj {
        return Some((
            CheckSeverity::Warn,
            format!(
                "installed VS Code {host} is ahead of policy baseline {base} (> {MAX_ALLOWED_VSCODE_MINOR_DRIFT} minor versions); review policy baseline"
            ),
        ));
    }
    if h_maj < b_maj {
        return Some((
            CheckSeverity::Warn,
            format!(
                "installed VS Code {host} is behind policy baseline {base} (> {MAX_ALLOWED_VSCODE_MINOR_DRIFT} minor versions); upgrade VS Code"
            ),
        ));
    }
    if h_min > b_min.saturating_add(MAX_ALLOWED_VSCODE_MINOR_DRIFT) {
        let delta = h_min - b_min;
        return Some((
            CheckSeverity::Warn,
            format!(
                "installed VS Code {host} is {delta} minor version(s) ahead of policy baseline {base} (> {MAX_ALLOWED_VSCODE_MINOR_DRIFT} minors); review policy baseline"
            ),
        ));
    }
    if b_min > h_min.saturating_add(MAX_ALLOWED_VSCODE_MINOR_DRIFT) {
        let delta = b_min - h_min;
        return Some((
            CheckSeverity::Warn,
            format!(
                "installed VS Code {host} is {delta} minor version(s) behind policy baseline {base} (> {MAX_ALLOWED_VSCODE_MINOR_DRIFT} minors); upgrade VS Code"
            ),
        ));
    }
    Some((
        CheckSeverity::Pass,
        format!(
            "installed VS Code {host} is within {MAX_ALLOWED_VSCODE_MINOR_DRIFT} minor versions of policy baseline {base}"
        ),
    ))
}

/// Evaluates whether the host operating system release in `host` is supported by the VS Code
/// `baseline_version` (for example `1.151.0`).
///
/// When unsupported, emits [`CheckSeverity::Warn`] naming both the host OS release and the
/// last VS Code version that supported it.
#[must_use]
pub fn evaluate_host_os_support(
    host: &HostOsInfo,
    baseline_version: &str,
) -> (CheckSeverity, String) {
    match host.os.as_str() {
        "macos" | "darwin" => {
            if let Some(major) = parse_leading_u64(&host.release) {
                let last_supported = match major {
                    0..=10 => Some("1.97"),
                    11 => Some("1.106"),
                    12 => Some("1.116"),
                    13 | 14 => Some("1.150"),
                    _ => None,
                };
                if let Some(last_ver) = last_supported {
                    return (
                        CheckSeverity::Warn,
                        format!(
                            "host OS macOS {} ({}) is no longer supported by VS Code baseline {baseline_version} (last supported VS Code release: {last_ver})",
                            host.release, host.arch
                        ),
                    );
                }
            }
            (
                CheckSeverity::Pass,
                format!(
                    "host OS macOS {} ({}) is supported by VS Code baseline {baseline_version}",
                    host.release, host.arch
                ),
            )
        }
        "linux" => {
            let is_arm32 =
                host.arch.starts_with("arm") && host.arch != "arm64" && host.arch != "aarch64";
            if is_arm32 {
                return (
                    CheckSeverity::Warn,
                    format!(
                        "host OS Linux {} ({}) is no longer supported by VS Code baseline {baseline_version} (last supported VS Code release: 1.150)",
                        host.release, host.arch
                    ),
                );
            }
            if is_unsupported_linux_release(&host.release) {
                return (
                    CheckSeverity::Warn,
                    format!(
                        "host OS Linux {} ({}) is no longer supported by VS Code baseline {baseline_version} (last supported VS Code release: 1.85)",
                        host.release, host.arch
                    ),
                );
            }
            (
                CheckSeverity::Pass,
                format!(
                    "host OS Linux {} ({}) is supported by VS Code baseline {baseline_version}",
                    host.release, host.arch
                ),
            )
        }
        "windows" | "win32" => {
            if let Some(major) = parse_leading_u64(&host.release) {
                if major < 10 {
                    return (
                        CheckSeverity::Warn,
                        format!(
                            "host OS Windows {} ({}) is no longer supported by VS Code baseline {baseline_version} (last supported VS Code release: 1.85)",
                            host.release, host.arch
                        ),
                    );
                }
            }
            (
                CheckSeverity::Pass,
                format!(
                    "host OS Windows {} ({}) is supported by VS Code baseline {baseline_version}",
                    host.release, host.arch
                ),
            )
        }
        _ => (
            CheckSeverity::Pass,
            format!(
                "host OS {} {} ({}) observed against VS Code baseline {baseline_version}",
                host.os, host.release, host.arch
            ),
        ),
    }
}

fn parse_major_minor(clean_semver: &str) -> Option<(u64, u64)> {
    let mut parts = clean_semver.split('.');
    let maj = parts.next()?.parse::<u64>().ok()?;
    let min = parts.next()?.parse::<u64>().ok()?;
    Some((maj, min))
}

fn parse_leading_u64(raw: &str) -> Option<u64> {
    let digits: String = raw
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

fn is_unsupported_linux_release(release: &str) -> bool {
    let lower = release.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("glibc-") {
        if let Some((maj, min)) = parse_major_minor(rest) {
            return (maj, min) < (2, 28);
        }
    }
    if let Some(rest) = lower.strip_prefix("ubuntu-") {
        if let Some(maj) = parse_leading_u64(rest) {
            return maj < 20;
        }
    }
    if let Some(rest) = lower.strip_prefix("debian-") {
        if let Some(maj) = parse_leading_u64(rest) {
            return maj < 10;
        }
    }
    if let Some(rest) = lower.strip_prefix("centos-") {
        if let Some(maj) = parse_leading_u64(rest) {
            return maj < 8;
        }
    }
    false
}

/// Detects host OS release and architecture, honoring an optional `VSP_TEST_HOST_OS`
/// (`"<os>:<release>:<arch>"`) override for deterministic offline testing.
#[must_use]
pub fn detect_host_os_info() -> Option<HostOsInfo> {
    if let Ok(raw) = std::env::var("VSP_TEST_HOST_OS") {
        if !raw.trim().is_empty() {
            return HostOsInfo::parse_spec(&raw);
        }
    }
    let arch = std::env::consts::ARCH.to_string();
    if cfg!(target_os = "macos") {
        let out = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let release = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if release.is_empty() {
            return None;
        }
        return Some(HostOsInfo {
            os: "macos".to_string(),
            release,
            arch,
        });
    }
    if cfg!(target_os = "linux") {
        let release = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|raw| parse_linux_os_release(&raw))
            .unwrap_or_else(|| "unknown".to_string());
        return Some(HostOsInfo {
            os: "linux".to_string(),
            release,
            arch,
        });
    }
    if cfg!(target_os = "windows") {
        return Some(HostOsInfo {
            os: "windows".to_string(),
            release: "10".to_string(),
            arch,
        });
    }
    None
}

fn parse_linux_os_release(raw: &str) -> Option<String> {
    let mut id = None;
    let mut version_id = None;
    for line in raw.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("ID=") {
            id = Some(v.trim_matches('"').to_ascii_lowercase());
        } else if let Some(v) = line.strip_prefix("VERSION_ID=") {
            version_id = Some(v.trim_matches('"').to_string());
        }
    }
    match (id, version_id) {
        (Some(distro), Some(ver)) if !distro.is_empty() && !ver.is_empty() => {
            Some(format!("{distro}-{ver}"))
        }
        (Some(distro), None) if !distro.is_empty() => Some(distro),
        _ => None,
    }
}

fn probe_code_version(code_bin: &Path) -> Option<String> {
    let mut cmd = Command::new(code_bin);
    cmd.arg("--version");
    let out = run_code_command(&mut cmd, "code --version").ok()?;
    if !out.success {
        return None;
    }
    let first_line = out.stdout.lines().find(|l| !l.trim().is_empty())?.trim();
    CleanSemver::parse(first_line).ok().map(|v| v.to_string())
}

fn catalog_baseline_vscode_version(catalog: &WorkspaceCatalog) -> Option<&str> {
    catalog
        .policy
        .as_ref()
        .map(|p| p.vscode_version.as_str())
        .or_else(|| {
            catalog
                .setting_scopes
                .as_ref()
                .map(|s| s.vscode_version.as_str())
        })
}

/// Host agent-sandbox availability state used by `vsp doctor` to verify whether a profile
/// enabling `chat.agent.sandbox.enabled: "on"` can be enforced on the current host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxHostCapability {
    /// `true` when the host can provide VS Code's built-in agent sandbox.
    pub available: bool,
    /// Short description of the detected backend or why the sandbox is unavailable.
    pub detail: String,
}

/// Detects whether the current host provides VS Code's agent sandbox (`sandbox-exec` on macOS,
/// `bwrap` on Linux; unavailable on Windows), honoring optional `VSP_TEST_SANDBOX_AVAILABLE=0|1`
/// for deterministic offline testing.
#[must_use]
pub fn detect_sandbox_capability(host_os: Option<&HostOsInfo>) -> SandboxHostCapability {
    if let Ok(raw) = std::env::var("VSP_TEST_SANDBOX_AVAILABLE") {
        let trimmed = raw.trim();
        if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
            return SandboxHostCapability {
                available: true,
                detail: "test override enabled".to_string(),
            };
        }
        if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
            return SandboxHostCapability {
                available: false,
                detail: "test override disabled".to_string(),
            };
        }
    }
    let os_name = host_os
        .map(|h| h.os.to_ascii_lowercase())
        .unwrap_or_else(|| std::env::consts::OS.to_ascii_lowercase());
    match os_name.as_str() {
        "macos" | "darwin" => {
            if Path::new("/usr/bin/sandbox-exec").is_file() {
                SandboxHostCapability {
                    available: true,
                    detail: "macOS sandbox-exec available".to_string(),
                }
            } else {
                SandboxHostCapability {
                    available: false,
                    detail: "macOS /usr/bin/sandbox-exec not found".to_string(),
                }
            }
        }
        "linux" => {
            if which::which("bwrap").is_ok() {
                SandboxHostCapability {
                    available: true,
                    detail: "Linux bubblewrap (bwrap) available".to_string(),
                }
            } else {
                SandboxHostCapability {
                    available: false,
                    detail: "Linux bubblewrap (bwrap) not found on PATH".to_string(),
                }
            }
        }
        other => SandboxHostCapability {
            available: false,
            detail: format!("VS Code agent sandbox is unsupported on {other}"),
        },
    }
}

/// Audits a workspace's `.vscode/settings.json` strictly read-only against the autonomy
/// deny-list and records any findings into `report` under [`DoctorCategory::Security`].
///
/// Never modifies the workspace settings file.
pub fn audit_workspace_autonomy(
    catalog: &WorkspaceCatalog,
    workspace_root: &Path,
    report: &mut DoctorReport,
) {
    let audit = audit_workspace_autonomy_settings(catalog, workspace_root);
    for v in audit.violations {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::Security,
            format!(
                "workspace autonomy finding ({}): {} (workspace settings override profile defaults; file untouched)",
                v.source, v.message
            ),
        );
    }
    for w in audit.warnings {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::Security,
            format!(
                "workspace autonomy advisory ({}): {} (file untouched)",
                w.source, w.message
            ),
        );
    }
}

/// Evaluates whether any profile setting `chat.agent.sandbox.enabled: "on"` can be satisfied
/// by `capability`, recording a [`CheckSeverity::Warn`] under [`DoctorCategory::Host`] when
/// the configured sandbox is not available on this host.
pub fn evaluate_profile_sandbox_support(
    profile_name: &str,
    settings_path: &Path,
    capability: &SandboxHostCapability,
    report: &mut DoctorReport,
) {
    if !settings_path.is_file() {
        return;
    }
    let Ok(raw) = fs::read_to_string(settings_path) else {
        return;
    };
    let Ok(Value::Object(obj)) = parse_jsonc_value(&raw, &settings_path.display().to_string())
    else {
        return;
    };
    let sandbox_on = obj
        .get("chat.agent.sandbox.enabled")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("on"));
    if !sandbox_on {
        return;
    }
    if capability.available {
        report.record(
            CheckSeverity::Pass,
            DoctorCategory::Host,
            format!(
                "profile '{profile_name}' configures chat.agent.sandbox.enabled=on ({})",
                capability.detail
            ),
        );
    } else {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::Host,
            format!(
                "profile '{profile_name}' sets chat.agent.sandbox.enabled=\"on\", but the configured sandbox is not available on this host ({})",
                capability.detail
            ),
        );
    }
}

/// Runs the full read-only `vsp doctor` audit with optional pre-loaded personal [`UserConfig`].
#[must_use]
pub fn run_doctor_with_options(
    catalog: &WorkspaceCatalog,
    vscode_data_dir: Option<&Path>,
    strict: bool,
    user_config: Option<&UserConfig>,
) -> DoctorReport {
    let detected_host = detect_host_os_info();
    run_doctor_with_host(
        catalog,
        vscode_data_dir,
        strict,
        user_config,
        detected_host.as_ref(),
    )
}

/// Runs the full read-only `vsp doctor` audit with an explicit [`HostOsInfo`] override
/// (enabling deterministic offline host-support tests without mutating environment variables).
#[must_use]
pub fn run_doctor_with_host(
    catalog: &WorkspaceCatalog,
    vscode_data_dir: Option<&Path>,
    strict: bool,
    user_config: Option<&UserConfig>,
    host_os: Option<&HostOsInfo>,
) -> DoctorReport {
    let sandbox_cap = detect_sandbox_capability(host_os);
    run_doctor_with_host_and_sandbox(
        catalog,
        vscode_data_dir,
        strict,
        user_config,
        host_os,
        Some(&sandbox_cap),
        None,
    )
}

/// Maximum directory depth traversed by [`count_watched_directories_bounded`].
pub const MAX_LINUX_WATCHER_WALK_DEPTH: usize = 32;
/// Hard ceiling on directories traversed by [`count_watched_directories_bounded`] even when the
/// host `fs.inotify.max_user_watches` limit is very high.
pub const MAX_LINUX_WATCHER_WALK_DIRS: usize = 200_000;

/// Result of counting watched directories beneath a workspace root with early-exit bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchedDirectoryCount {
    /// Number of non-symlink directories counted before completing or stopping at the bound.
    pub count: usize,
    /// `true` when traversal stopped early because the directory bound or depth cap was reached.
    pub truncated: bool,
}

/// Evaluation result for Linux `fs.inotify.max_user_watches` vs workspace directory count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LinuxWatcherAssessment {
    /// Current Linux inotify watcher limit (`fs.inotify.max_user_watches`).
    pub limit: u64,
    /// Number of watched subdirectories counted under the selected workspace root (a lower bound
    /// when [`Self::truncated`] is `true`).
    pub watched_dirs: usize,
    /// `true` when `watched_dirs` exceeds `limit`.
    pub exceeded: bool,
    /// `true` when traversal stopped early due to the limit, hard directory ceiling, or depth cap.
    #[serde(default)]
    pub truncated: bool,
    /// Human-readable diagnostic message naming both the limit and watched directory count.
    pub message: String,
}

/// Evaluates whether a Linux host's `fs.inotify.max_user_watches` `limit` can cover
/// `watched_dirs` watched directories in a workspace.
#[must_use]
pub fn evaluate_linux_watcher_limit(limit: u64, watched_dirs: usize) -> LinuxWatcherAssessment {
    evaluate_linux_watcher_limit_bounded(
        limit,
        WatchedDirectoryCount {
            count: watched_dirs,
            truncated: false,
        },
    )
}

/// Evaluates whether a Linux host's `fs.inotify.max_user_watches` `limit` can cover a
/// [`WatchedDirectoryCount`] result, formatting capped counts as `>=N`.
#[must_use]
pub fn evaluate_linux_watcher_limit_bounded(
    limit: u64,
    counted: WatchedDirectoryCount,
) -> LinuxWatcherAssessment {
    let watched_dirs = counted.count;
    let exceeded = (watched_dirs as u64) > limit;
    let count_label = if counted.truncated {
        format!(">={watched_dirs}")
    } else {
        watched_dirs.to_string()
    };
    let message = if exceeded {
        format!(
            "Linux file watcher limit fs.inotify.max_user_watches={limit} is below workspace watched directory count ({count_label}); raise fs.inotify.max_user_watches or sync with --with large-repo"
        )
    } else if counted.truncated {
        format!(
            "Linux file watcher limit fs.inotify.max_user_watches={limit} covers workspace watched directory count ({count_label}, traversal bound reached)"
        )
    } else {
        format!(
            "Linux file watcher limit fs.inotify.max_user_watches={limit} covers workspace watched directory count ({count_label})"
        )
    };
    LinuxWatcherAssessment {
        limit,
        watched_dirs,
        exceeded,
        truncated: counted.truncated,
        message,
    }
}

/// Counts non-symlink directories beneath `workspace_root` that VS Code's file watcher tracks,
/// skipping `.git`, `node_modules`, and `target` subtrees, bounded by [`MAX_LINUX_WATCHER_WALK_DIRS`]
/// and [`MAX_LINUX_WATCHER_WALK_DEPTH`].
#[must_use]
pub fn count_watched_directories(workspace_root: &Path) -> usize {
    count_watched_directories_bounded(workspace_root, MAX_LINUX_WATCHER_WALK_DIRS).count
}

/// Counts non-symlink directories beneath `workspace_root`, stopping as soon as the count exceeds
/// `max_dirs` (or reaches [`MAX_LINUX_WATCHER_WALK_DIRS`] / [`MAX_LINUX_WATCHER_WALK_DEPTH`]) so
/// `vsp doctor` never performs unbounded directory walks.
#[must_use]
pub fn count_watched_directories_bounded(
    workspace_root: &Path,
    max_dirs: usize,
) -> WatchedDirectoryCount {
    let stop_after = max_dirs.min(MAX_LINUX_WATCHER_WALK_DIRS);
    let mut stack: Vec<(PathBuf, usize)> = vec![(workspace_root.to_path_buf(), 0)];
    let mut count = 0usize;
    let mut truncated = false;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if matches!(name, ".git" | "node_modules" | "target") {
                    continue;
                }
            }
            count += 1;
            if count > stop_after {
                truncated = true;
                return WatchedDirectoryCount { count, truncated };
            }
            if depth + 1 >= MAX_LINUX_WATCHER_WALK_DEPTH {
                truncated = true;
            } else {
                stack.push((path, depth + 1));
            }
        }
    }
    WatchedDirectoryCount { count, truncated }
}

fn looks_like_workspace_root(dir: &Path) -> bool {
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    looks_like_workspace_root_with_home(dir, home_dir.as_deref())
}

fn looks_like_workspace_root_with_home(dir: &Path, home_dir: Option<&Path>) -> bool {
    if dir.parent().is_none() {
        return false;
    }
    if let Some(home) = home_dir {
        let same_as_home = match (fs::canonicalize(dir), fs::canonicalize(home)) {
            (Ok(d), Ok(h)) => d == h,
            _ => dir == home,
        };
        if same_as_home {
            return false;
        }
    }
    if dir.join(".git").exists() {
        return true;
    }
    let vscode_dir = dir.join(".vscode");
    [
        "settings.json",
        "extensions.json",
        "tasks.json",
        "launch.json",
    ]
    .iter()
    .any(|name| vscode_dir.join(name).is_file())
}

fn read_linux_inotify_max_user_watches() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Audits Linux `fs.inotify.max_user_watches` against `workspace_root` and records a
/// [`DoctorCategory::Host`] finding when `limit_override` or `/proc/sys/fs/inotify/max_user_watches`
/// is available.
pub fn audit_linux_watcher_limit(
    workspace_root: &Path,
    limit_override: Option<u64>,
    report: &mut DoctorReport,
) {
    let Some(limit) = limit_override.or_else(read_linux_inotify_max_user_watches) else {
        return;
    };
    let bound = usize::try_from(limit).unwrap_or(MAX_LINUX_WATCHER_WALK_DIRS);
    let counted = count_watched_directories_bounded(workspace_root, bound);
    let assessment = evaluate_linux_watcher_limit_bounded(limit, counted);
    report.record(
        if assessment.exceeded {
            CheckSeverity::Warn
        } else {
            CheckSeverity::Pass
        },
        DoctorCategory::Host,
        assessment.message,
    );
}

/// Runs the full read-only `vsp doctor` audit with explicit [`HostOsInfo`],
/// [`SandboxHostCapability`], and optional workspace root overrides for deterministic offline
/// testing without mutating process-global state.
#[must_use]
pub fn run_doctor_with_host_and_sandbox(
    catalog: &WorkspaceCatalog,
    vscode_data_dir: Option<&Path>,
    strict: bool,
    user_config: Option<&UserConfig>,
    host_os: Option<&HostOsInfo>,
    sandbox_capability: Option<&SandboxHostCapability>,
    workspace_root: Option<&Path>,
) -> DoctorReport {
    run_doctor_with_overrides(
        catalog,
        vscode_data_dir,
        strict,
        user_config,
        host_os,
        sandbox_capability,
        workspace_root,
        None,
    )
}

/// Runs the full read-only `vsp doctor` audit with explicit host, sandbox, workspace, and
/// Linux `fs.inotify.max_user_watches` overrides for deterministic offline testing.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn run_doctor_with_overrides(
    catalog: &WorkspaceCatalog,
    vscode_data_dir: Option<&Path>,
    strict: bool,
    user_config: Option<&UserConfig>,
    host_os: Option<&HostOsInfo>,
    sandbox_capability: Option<&SandboxHostCapability>,
    workspace_root: Option<&Path>,
    linux_watcher_limit: Option<u64>,
) -> DoctorReport {
    let settings = RuntimeSettings::from_env();
    let mut report = DoctorReport {
        checks: Vec::new(),
        passes: 0,
        warns: 0,
        fails: 0,
        incomplete_observation: false,
        strict,
        pending_tier1_pins: 0,
        pending_tier2_pins: 0,
        user_unlocked_extensions: Vec::new(),
    };

    // 1. Catalog & repository integrity.
    let validation = validate_repository(catalog);
    if validation.is_ok() {
        report.record(
            CheckSeverity::Pass,
            DoctorCategory::Catalog,
            format!(
                "catalog, modules, profiles, pins, and security invariants valid ({} files)",
                validation.checked_files
            ),
        );
    } else {
        report.record(
            CheckSeverity::Fail,
            DoctorCategory::Catalog,
            format!(
                "repository validation reported {} error(s) (run 'vsp dev validate' for details)",
                validation.violations.len()
            ),
        );
    }

    // 1b. Host OS support check against declared VS Code policy baseline.
    let baseline_vscode = catalog_baseline_vscode_version(catalog);
    if let (Some(host), Some(baseline)) = (host_os, baseline_vscode) {
        let (sev, msg) = evaluate_host_os_support(host, baseline);
        report.record(sev, DoctorCategory::Host, msg);
    }

    // 2. Unified fail-closed `vsp.lock.json` audit + ARTAGON_VSCODE_PINS_FILE override warning.
    let pins_override = settings.pins_file_override.as_ref();
    if let Some(override_path) = pins_override {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::Pins,
            format!(
                "ARTAGON_VSCODE_PINS_FILE={} overrides catalog vsp.lock.json (supply-chain lock verification overridden)",
                override_path.display()
            ),
        );
    }

    let mut locked_versions: BTreeMap<String, String> = BTreeMap::new();
    let mut loaded_lockfile: Option<LockfileManifest> = None;
    match load_lockfile_strict(catalog) {
        Err(err) => {
            report.record(
                CheckSeverity::Fail,
                DoctorCategory::Lockfile,
                format!("vsp.lock.json is unreadable or malformed: {err}"),
            );
        }
        Ok(Some(lockfile)) => {
            let mut pending_t1 = 0usize;
            let mut pending_t2 = 0usize;
            let mut sig_unverified: Vec<String> = Vec::new();
            let mut sig_failed: Vec<String> = Vec::new();
            for (id, entry) in &lockfile.extensions {
                match entry {
                    LockEntry::Tier1(Tier1Lock::PendingRefresh { .. }) => {
                        pending_t1 += 1;
                    }
                    LockEntry::Tier2(Tier2Lock::PendingRefresh { .. }) => {
                        pending_t2 += 1;
                    }
                    LockEntry::Tier1(_) | LockEntry::Tier2(_) | LockEntry::Tier3 => {}
                }
                match entry.signature_status() {
                    Some(SignatureStatus::Unverified) => sig_unverified.push(id.clone()),
                    Some(SignatureStatus::Failed) => sig_failed.push(id.clone()),
                    Some(SignatureStatus::Verified) | None => {}
                }
                if pins_override.is_none() && entry.status() == Some(LockEntryStatus::Verified) {
                    if let Some(ver) = entry.version() {
                        locked_versions.insert(id.to_ascii_lowercase(), ver.as_str().to_string());
                    }
                }
            }
            report.pending_tier1_pins = pending_t1;
            report.pending_tier2_pins = pending_t2;
            report.record(
                CheckSeverity::Pass,
                DoctorCategory::Lockfile,
                format!(
                    "vsp.lock.json valid ({} entries; pending_tier1_pins={pending_t1}, pending_tier2_pins={pending_t2})",
                    lockfile.extensions.len()
                ),
            );
            for id in sig_failed {
                report.record(
                    CheckSeverity::Fail,
                    DoctorCategory::Lockfile,
                    format!("vsp.lock.json pin '{id}' recorded failed VSIX signature verification"),
                );
            }
            if !sig_unverified.is_empty() {
                report.record(
                    CheckSeverity::Warn,
                    DoctorCategory::Lockfile,
                    format!(
                        "vsp.lock.json signature-unverified pin(s) ({}): {}",
                        sig_unverified.len(),
                        sig_unverified.join(", ")
                    ),
                );
            }
            loaded_lockfile = Some(lockfile);
        }
        Ok(None) => {}
    }

    // 3. VS Code store resolution & Default profile APPLICATION-scope security keys.
    let store = match resolve_vscode_store_with_settings(vscode_data_dir, true, &settings) {
        Ok(s) => Some(s),
        Err(err) => {
            // The live profile scan cannot run against an unresolved store, so the audit
            // is incomplete (exit 7), not only failed.
            report.incomplete_observation = true;
            report.record(
                CheckSeverity::Fail,
                DoctorCategory::Store,
                format!("audit incomplete — VS Code store configuration mismatch: {err}"),
            );
            resolve_vscode_store_with_settings(vscode_data_dir, false, &settings).ok()
        }
    };

    if let Some(ref st) = store {
        let user_settings = st.user_dir.join("settings.json");
        audit_default_profile_settings(catalog, &user_settings, &mut report);
    }

    // 3b. Read-only workspace `.vscode/settings.json` autonomy audit (explicit workspace root
    //     or current working directory when `.vscode/settings.json` is present).
    if let Some(ws_root) = workspace_root {
        audit_workspace_autonomy(catalog, ws_root, &mut report);
    } else if let Ok(cwd) = std::env::current_dir() {
        audit_workspace_autonomy(catalog, &cwd, &mut report);
    }

    // 3c. Linux file watcher limit (`fs.inotify.max_user_watches`) check for the selected workspace.
    //     When `workspace_root` is omitted, only crawl `cwd` if it looks like a workspace root
    //     (`.git` or `.vscode` present) so non-workspace roots like `$HOME` or `/` are never walked.
    if host_os.is_some_and(|h| h.os.eq_ignore_ascii_case("linux")) {
        if let Some(ws_root) = workspace_root {
            audit_linux_watcher_limit(ws_root, linux_watcher_limit, &mut report);
        } else if let Ok(cwd) = std::env::current_dir() {
            if looks_like_workspace_root(&cwd) {
                audit_linux_watcher_limit(&cwd, linux_watcher_limit, &mut report);
            }
        }
    }

    // Collect and validate profile names + provenance upfront so both the conditional RTK wrapper
    // check and the parallelized live extension scan share one consistent typed view.
    let mut raw_profile_names = vec!["default".to_string()];
    let mut storage_enum_err: Option<String> = None;
    if let Some(ref st) = store {
        match list_storage_profiles(&st.user_dir) {
            Ok(named) => raw_profile_names.extend(named),
            Err(err) => {
                storage_enum_err = Some(err.to_string());
            }
        }
    }

    let mut scan_profiles: Vec<ProfileName> = Vec::with_capacity(raw_profile_names.len());
    let mut invalid_profile_errors: Vec<VspError> = Vec::new();
    for raw in raw_profile_names {
        match ProfileName::try_new(raw) {
            Ok(valid) => scan_profiles.push(valid),
            Err(err) => invalid_profile_errors.push(err.into_vsp_error()),
        }
    }

    let provenances: Vec<Option<ProfileProvenance>> = match &store {
        Some(st) => scan_profiles
            .iter()
            .map(|prof| load_profile_provenance(&st.user_dir, prof.as_str()))
            .collect(),
        None => vec![None; scan_profiles.len()],
    };

    // 3c. Configured agent-sandbox host availability audit across Default + registered profiles.
    if let (Some(ref st), Some(cap)) = (&store, sandbox_capability) {
        for prof in &scan_profiles {
            let settings_path = if prof.as_str() == "default" {
                st.user_dir.join("settings.json")
            } else if let Ok(Some(loc)) = find_storage_profile_location(&st.user_dir, prof.as_str())
            {
                st.user_dir.join("profiles").join(loc).join("settings.json")
            } else {
                continue;
            };
            evaluate_profile_sandbox_support(prof.as_str(), &settings_path, cap, &mut report);
        }
    }

    // 4. Conditional XDG RTK wrappers presence (supports both v2.2 `vsp/rtk` and legacy
    //    `artagon-vscode/rtk`). Only WARN when `defaults.rtkTerminal == true` or any synced
    //    profile provenance includes `rtk-terminal`.
    let rtk_profile_requiring = scan_profiles
        .iter()
        .zip(&provenances)
        .find_map(|(prof, prov)| {
            prov.as_ref()
                .filter(|p| p.resolved_modules.iter().any(|m| m == "rtk-terminal"))
                .map(|_| prof.as_str())
        });
    let rtk_enabled_in_config = user_config.is_some_and(|c| c.defaults.rtk_terminal == Some(true));
    let xdg_base = settings.effective_xdg_config_home();
    audit_rtk_wrappers_at(
        &mut report,
        &xdg_base,
        rtk_enabled_in_config,
        rtk_profile_requiring,
    );

    // 5. Live VS Code extension scan across Default + all registered profiles (parallelized
    //    across at most MAX_VSIX_WORKERS = 4 workers with deterministic result ordering).
    match find_code_binary() {
        None => {
            // Without `code`, installed extensions cannot be observed. A compromised
            // extension could be present, so this is an incomplete audit (exit 7) and never
            // a warning or a clean exit.
            report.incomplete_observation = true;
            report.record(
                CheckSeverity::Fail,
                DoctorCategory::Code,
                "audit incomplete — VS Code 'code' CLI not on PATH (live profile inspection was not done)",
            );
        }
        Some(code_bin) => {
            report.record(
                CheckSeverity::Pass,
                DoctorCategory::Code,
                format!("tool available: {}", code_bin.display()),
            );

            if let (Some(host_ver), Some(baseline)) =
                (probe_code_version(&code_bin), baseline_vscode)
            {
                if let Some((sev, msg)) = evaluate_vscode_version_skew(&host_ver, baseline) {
                    report.record(sev, DoctorCategory::Code, msg);
                }
            }

            if let Some(err_msg) = storage_enum_err {
                report.incomplete_observation = true;
                report.record(
                    CheckSeverity::Fail,
                    DoctorCategory::Storage,
                    format!(
                        "storage.json is malformed; could not enumerate named VS Code profiles: {err_msg}"
                    ),
                );
            }

            if let Some(ref st) = store {
                for err in invalid_profile_errors {
                    report.incomplete_observation = true;
                    report.record(
                        CheckSeverity::Fail,
                        DoctorCategory::Extensions,
                        err.to_string(),
                    );
                }

                let scan_results = scan_profiles_parallel(&code_bin, st, &scan_profiles);

                for ((prof, prov_opt), list_res) in scan_profiles
                    .iter()
                    .zip(provenances.iter())
                    .zip(scan_results)
                {
                    if let Some(prov) = prov_opt {
                        if prov.publisher_trust_bypass {
                            report.record(
                                CheckSeverity::Warn,
                                DoctorCategory::Provenance,
                                format!(
                                    "profile '{}' was last synced with ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER=1 (publisher allowlist bypassed at {})",
                                    prof, prov.last_sync_at
                                ),
                            );
                        }
                        if prov.unlocked_bypass {
                            report.record(
                                CheckSeverity::Warn,
                                DoctorCategory::Provenance,
                                format!(
                                    "profile '{}' was last synced with --allow-unlocked (unverified VSIX state recorded at {})",
                                    prof, prov.last_sync_at
                                ),
                            );
                        }
                        if prov.pins_file_override {
                            report.record(
                                CheckSeverity::Warn,
                                DoctorCategory::Provenance,
                                format!(
                                    "profile '{}' was synced with ARTAGON_VSCODE_PINS_FILE override (re-run --repair-pins without the override to clear; recorded at {})",
                                    prof, prov.last_sync_at
                                ),
                            );
                        }
                        if !prov.tier2_unpinned.is_empty() {
                            report.record(
                                CheckSeverity::Warn,
                                DoctorCategory::Provenance,
                                format!(
                                    "profile '{}' has {} unpinned Tier 2 extension(s) ({}) installed without a verified version lock (recorded at {})",
                                    prof,
                                    prov.tier2_unpinned.len(),
                                    prov.tier2_unpinned.join(", "),
                                    prov.last_sync_at
                                ),
                            );
                        }
                    }

                    match list_res {
                        Err(err) => {
                            report.incomplete_observation = true;
                            report.record(
                                CheckSeverity::Fail,
                                DoctorCategory::Extensions,
                                err.to_string(),
                            );
                        }
                        Ok(installed) => {
                            let exempt_drifts = if pins_override.is_none() {
                                loaded_lockfile
                                    .as_ref()
                                    .map(|lf| find_exempt_publisher_drifts(&installed, lf))
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            let exempt_drift_ids: BTreeSet<String> = exempt_drifts
                                .iter()
                                .map(|d| d.extension_id.clone())
                                .collect();
                            for drift in &exempt_drifts {
                                report.record(
                                    CheckSeverity::Warn,
                                    DoctorCategory::Pins,
                                    format!("profile '{prof}': {}", drift.message),
                                );
                            }

                            let mut exempt_installed: Vec<String> = Vec::new();
                            for ext in &installed {
                                let ext_lc = ext.id.to_ascii_lowercase();
                                if let Some((publisher, _)) = ext_lc.split_once('.') {
                                    if is_auto_update_delay_exempt_publisher(publisher) {
                                        exempt_installed.push(ext_lc.clone());
                                    }
                                }
                                if let Some(rec) = catalog.extension_record(&ext.id) {
                                    let build_uninstall_hint = || {
                                        // A write to a `String` cannot fail.
                                        let mut hint = String::from("code");
                                        if let Some(ref dr) = st.data_root {
                                            let _ =
                                                write!(hint, " --user-data-dir '{}'", dr.display());
                                        }
                                        if !prof.is_default() {
                                            let _ = write!(hint, " --profile '{prof}'");
                                        }
                                        let _ = write!(hint, " --uninstall-extension {}", ext.id);
                                        hint
                                    };
                                    if let Some(imitated) = rec
                                        .impersonates
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        let hint = build_uninstall_hint();
                                        report.record(
                                            CheckSeverity::Fail,
                                            DoctorCategory::Security,
                                            format!(
                                                "SECURITY: impersonating extension '{}' installed in profile '{}' (imitates '{}'; remove via: {hint})",
                                                ext.id, prof, imitated
                                            ),
                                        );
                                    } else if rec.requires_step0_removal(ext.version.as_deref()) {
                                        let hint = build_uninstall_hint();
                                        report.record(
                                            CheckSeverity::Fail,
                                            DoctorCategory::Security,
                                            format!(
                                                "SECURITY: compromised extension '{}' installed in profile '{}' (remove via: {hint})",
                                                ext.id, prof
                                            ),
                                        );
                                    }
                                }
                                if exempt_drift_ids.contains(&ext_lc) {
                                    continue;
                                }
                                let expected_pin_ver = catalog
                                    .lookup_pin(&ext.id)
                                    .map(|p| p.version.as_str())
                                    .or_else(|| locked_versions.get(&ext_lc).map(String::as_str));
                                if let (Some(inst_ver), Some(pin_ver)) =
                                    (&ext.version, expected_pin_ver)
                                {
                                    if pin_ver != *inst_ver {
                                        report.record(
                                            CheckSeverity::Warn,
                                            DoctorCategory::Pins,
                                            format!(
                                                "profile '{}': pinned extension '{}' version drift (installed={}, pinned={})",
                                                prof, ext.id, inst_ver, pin_ver
                                            ),
                                        );
                                    }
                                }
                            }
                            if !exempt_installed.is_empty() {
                                exempt_installed.sort();
                                exempt_installed.dedup();
                                report.record(
                                    CheckSeverity::Pass,
                                    DoctorCategory::Extensions,
                                    format!(
                                        "profile '{prof}': {} installed extension(s) from extensions.autoUpdateDelay-exempt publishers ({})",
                                        exempt_installed.len(),
                                        exempt_installed.join(", ")
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    report
}

fn scan_profiles_parallel(
    code_bin: &Path,
    store: &crate::vscode::VsCodeStore,
    profiles: &[ProfileName],
) -> Vec<crate::exit_codes::VspResult<Vec<InstalledExtension>>> {
    if profiles.len() <= 1 {
        return profiles
            .iter()
            .map(|p| list_installed_extensions(code_bin, store, p.as_str()))
            .collect();
    }

    let worker_count = profiles.len().min(MAX_VSIX_WORKERS);
    let queue: Mutex<VecDeque<(usize, &ProfileName)>> =
        Mutex::new(profiles.iter().enumerate().collect());
    let mut slots: Vec<Option<crate::exit_codes::VspResult<Vec<InstalledExtension>>>> =
        (0..profiles.len()).map(|_| None).collect();
    let results: Mutex<Vec<(usize, crate::exit_codes::VspResult<Vec<InstalledExtension>>)>> =
        Mutex::new(Vec::with_capacity(profiles.len()));

    thread::scope(|scope| {
        let workers: Vec<_> = (0..worker_count)
            .map(|_| {
                let queue_ref = &queue;
                let results_ref = &results;
                scope.spawn(move || loop {
                    let next = queue_ref
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .pop_front();
                    let Some((idx, prof)) = next else {
                        break;
                    };
                    let outcome = list_installed_extensions(code_bin, store, prof.as_str());
                    results_ref
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((idx, outcome));
                })
            })
            .collect();
        for worker in workers {
            let _ = worker.join();
        }
    });

    for (idx, outcome) in results.into_inner().unwrap_or_else(PoisonError::into_inner) {
        if let Some(slot) = slots.get_mut(idx) {
            *slot = Some(outcome);
        }
    }

    slots
        .into_iter()
        .enumerate()
        .map(|(idx, slot)| {
            slot.unwrap_or_else(|| {
                Err(VspError::IncompleteObservation(format!(
                    "audit incomplete — doctor scan worker missing result for profile '{}'",
                    profiles.get(idx).map_or("unknown", ProfileName::as_str)
                )))
            })
        })
        .collect()
}

fn audit_rtk_wrappers_at(
    report: &mut DoctorReport,
    xdg_base: &Path,
    rtk_enabled_in_config: bool,
    rtk_profile_requiring: Option<&str>,
) {
    let vsp_rtk = xdg_base.join("vsp/rtk");
    let legacy_rtk = xdg_base.join("artagon-vscode/rtk");
    let has_rtk = |dir: &Path| {
        dir.join("rtk-init.bash").is_file()
            && dir.join("rtk-init.fish").is_file()
            && dir.join("rtk-init.zsh").is_file()
    };
    if has_rtk(&vsp_rtk) {
        report.record(
            CheckSeverity::Pass,
            DoctorCategory::Rtk,
            format!("XDG RTK wrappers installed at {}", vsp_rtk.display()),
        );
    } else if has_rtk(&legacy_rtk) {
        report.record(
            CheckSeverity::Pass,
            DoctorCategory::Rtk,
            format!("XDG RTK wrappers installed at {}", legacy_rtk.display()),
        );
    } else if let Some(prof) = rtk_profile_requiring {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::Rtk,
            format!(
                "XDG RTK wrappers not yet installed at {} (profile '{prof}' enables rtk-terminal)",
                vsp_rtk.display()
            ),
        );
    } else if rtk_enabled_in_config {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::Rtk,
            format!(
                "XDG RTK wrappers not yet installed at {} (user config sets defaults.rtkTerminal = true)",
                vsp_rtk.display()
            ),
        );
    } else {
        report.record(
            CheckSeverity::Pass,
            DoctorCategory::Rtk,
            OPTIONAL_RTK_NOT_ENABLED_MSG,
        );
    }
}

/// Adds the personal user configuration findings to `report`.
///
/// - `PASS` when no user configuration exists, or when the loaded configuration is valid.
/// - `WARN` for each catalog-external extension that a custom profile enables by exact ID
///   (Tier 3 `user-unlocked`). These IDs are also recorded in
///   [`DoctorReport::user_unlocked_extensions`]. With `--strict`, a warning fails the audit.
/// - If `config` sets `defaults.rtkTerminal = true` and XDG RTK wrappers were not installed,
///   upgrades the optional `rtk` `PASS` check recorded by [`run_doctor`] to `WARN`.
///
/// `config` must be the configuration that produced `overlay`. An invalid configuration is
/// rejected before this function runs (exit `4` or `5`), so it is not reported here.
pub fn audit_user_config(
    report: &mut DoctorReport,
    config_path: &Path,
    config: Option<&UserConfig>,
    overlay: &UserOverlay,
) {
    let Some(cfg) = config else {
        report.record(
            CheckSeverity::Pass,
            DoctorCategory::UserConfig,
            format!(
                "no user config at {} (built-in defaults in use)",
                config_path.display()
            ),
        );
        return;
    };

    if cfg.defaults.rtk_terminal == Some(true) {
        if let Some(rtk_check) = report.checks.iter_mut().find(|c| {
            c.category == DoctorCategory::Rtk
                && c.severity == CheckSeverity::Pass
                && c.message == OPTIONAL_RTK_NOT_ENABLED_MSG
        }) {
            let vsp_rtk = RuntimeSettings::from_env()
                .effective_xdg_config_home()
                .join("vsp/rtk");
            rtk_check.severity = CheckSeverity::Warn;
            rtk_check.message = format!(
                "XDG RTK wrappers not yet installed at {} (user config sets defaults.rtkTerminal = true)",
                vsp_rtk.display()
            );
            report.passes = report.passes.saturating_sub(1);
            report.warns += 1;
        }
    }

    report.record(
        CheckSeverity::Pass,
        DoctorCategory::UserConfig,
        format!(
            "user config valid: {} ({} custom profile(s))",
            cfg.path.display(),
            cfg.profiles.len()
        ),
    );

    let mut unlocked: Vec<String> = Vec::new();
    for (name, profile) in &overlay.profiles {
        for extra in &profile.extra_extensions {
            if extra.tier == ExtensionTrustTier::UserUnlocked {
                report.record(
                    CheckSeverity::Warn,
                    DoctorCategory::UserConfig,
                    format!(
                        "{USER_UNLOCKED_LABEL} (Tier 3): profile '{name}' enables catalog-external extension '{}' by exact ID (no publisher allowlist entry and no VSIX pin verification)",
                        extra.id
                    ),
                );
                unlocked.push(extra.id.clone());
            }
        }
    }
    unlocked.sort();
    unlocked.dedup();
    report.user_unlocked_extensions = unlocked;
}

/// Records a personal user configuration that cannot be loaded or applied as a `FAIL`
/// check in `report`.
///
/// The audit does not stop on this error: `vsp doctor` records it and still reports every
/// other check (compromised extensions, pin drift, provenance). A stale configuration,
/// for example one that names an extension which the catalog later marked `compromised`,
/// must never hide those findings.
pub fn audit_user_config_error(report: &mut DoctorReport, config_path: &Path, error: &VspError) {
    report.record(
        CheckSeverity::Fail,
        DoctorCategory::UserConfig,
        format!(
            "user config {} cannot be used (exit {} when a command needs it): {error}",
            config_path.display(),
            error.exit_code().as_i32()
        ),
    );
}

fn json_value_type(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn audit_default_profile_settings(
    catalog: &WorkspaceCatalog,
    settings_path: &Path,
    report: &mut DoctorReport,
) {
    if !settings_path.is_file() {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::DefaultProfile,
            format!(
                "Default profile settings.json not found: {}",
                settings_path.display()
            ),
        );
        return;
    }

    let raw = match fs::read_to_string(settings_path) {
        Ok(s) => s,
        Err(err) => {
            report.record(
                CheckSeverity::Warn,
                DoctorCategory::DefaultProfile,
                format!(
                    "Default profile settings.json unreadable ({}): {err}",
                    settings_path.display()
                ),
            );
            return;
        }
    };

    let Ok(Value::Object(obj)) = parse_jsonc_value(&raw, &settings_path.display().to_string())
    else {
        report.record(
            CheckSeverity::Warn,
            DoctorCategory::DefaultProfile,
            format!(
                "Default profile settings.json could not be parsed as a JSON object: {}",
                settings_path.display()
            ),
        );
        return;
    };

    // Merge built-in security floor with declarative `catalog/policy.jsonc`
    // `defaultProfileExpectations` (policy can add expectations and refine rationale, never
    // weaken the built-in 3-key floor).
    let mut expectations: Vec<ExpectationSpec> = vec![
        ExpectationSpec {
            key: "telemetry.telemetryLevel".to_string(),
            expected: TypedJsonValue::String("off".to_string()),
            reason: "application-scope requires \"off\" in Default profile".to_string(),
        },
        ExpectationSpec {
            key: "security.workspace.trust.untrustedFiles".to_string(),
            expected: TypedJsonValue::String("prompt".to_string()),
            reason: "application-scope requires \"prompt\" in Default profile".to_string(),
        },
        ExpectationSpec {
            key: "extensions.autoUpdate".to_string(),
            expected: TypedJsonValue::String("off".to_string()),
            reason: "application-scope requires \"off\" to prevent auto-updates advancing install-time VSIX pins".to_string(),
        },
    ];

    if let Some(policy) = &catalog.policy {
        for (key, exp) in &policy.default_profile_expectations {
            if let Some(existing) = expectations.iter_mut().find(|spec| spec.key == *key) {
                if !exp.reason.is_empty() && exp.expected == existing.expected {
                    existing.reason = format!(
                        "application-scope requires {} ({})",
                        exp.expected, exp.reason
                    );
                }
            } else {
                let reason = if exp.reason.is_empty() {
                    format!("policy requires {} {}", exp.value_type(), exp.expected)
                } else {
                    format!(
                        "policy requires {} {} ({})",
                        exp.value_type(),
                        exp.expected,
                        exp.reason
                    )
                };
                expectations.push(ExpectationSpec {
                    key: key.clone(),
                    expected: exp.expected.clone(),
                    reason,
                });
            }
        }
    }

    for spec in expectations {
        match obj.get(&spec.key) {
            Some(actual) if spec.matches(actual) => {
                let expected_disp = match &spec.expected {
                    TypedJsonValue::String(s) => s.clone(),
                    other => other.to_string(),
                };
                report.record(
                    CheckSeverity::Pass,
                    DoctorCategory::DefaultProfile,
                    format!("Default profile {} == {expected_disp}", spec.key),
                );
            }
            Some(actual) => {
                let vtype = json_value_type(actual);
                let actual_disp = if matches!(spec.expected, TypedJsonValue::String(_)) {
                    actual
                        .as_str()
                        .map_or_else(|| actual.to_string(), ToString::to_string)
                } else {
                    actual.to_string()
                };
                report.record(
                    CheckSeverity::Warn,
                    DoctorCategory::DefaultProfile,
                    format!(
                        "Default profile ({}) has {}={actual_disp} (type={vtype}; {})",
                        settings_path.display(),
                        spec.key,
                        spec.reason
                    ),
                );
            }
            None => {
                report.record(
                    CheckSeverity::Warn,
                    DoctorCategory::DefaultProfile,
                    format!(
                        "Default profile ({}) has {}=MISSING (type=missing; {})",
                        settings_path.display(),
                        spec.key,
                        spec.reason
                    ),
                );
            }
        }
    }

    // Update cooldown expectation (`extensions.autoUpdateDelay >= 24` hours).
    let auto_update_disabled = obj
        .get("extensions.autoUpdate")
        .is_some_and(|val| val.as_str() == Some("off"));
    match obj.get("extensions.autoUpdateDelay") {
        Some(actual) => {
            let assessment = evaluate_auto_update_delay(Some(actual));
            report.record(
                if assessment.compliant {
                    CheckSeverity::Pass
                } else {
                    CheckSeverity::Warn
                },
                DoctorCategory::DefaultProfile,
                format!(
                    "Default profile ({}): {}",
                    settings_path.display(),
                    assessment.message
                ),
            );
        }
        None if auto_update_disabled => {
            report.record(
                CheckSeverity::Pass,
                DoctorCategory::DefaultProfile,
                "Default profile extensions.autoUpdateDelay unset (auto-updates disabled via extensions.autoUpdate; set >= 24 hours if re-enabled)",
            );
        }
        None => {
            let assessment = evaluate_auto_update_delay(None);
            report.record(
                CheckSeverity::Warn,
                DoctorCategory::DefaultProfile,
                format!(
                    "Default profile ({}): {}",
                    settings_path.display(),
                    assessment.message
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn empty_report() -> DoctorReport {
        DoctorReport {
            checks: Vec::new(),
            passes: 0,
            warns: 0,
            fails: 0,
            incomplete_observation: false,
            strict: true,
            pending_tier1_pins: 0,
            pending_tier2_pins: 0,
            user_unlocked_extensions: Vec::new(),
        }
    }

    #[test]
    fn rtk_audit_is_optional_pass_by_default_and_warns_only_when_enabled() {
        let tmp = TempDir::new().expect("tempdir");

        let mut clean = empty_report();
        audit_rtk_wrappers_at(&mut clean, tmp.path(), false, None);
        assert_eq!(clean.warns, 0);
        assert_eq!(clean.passes, 1);
        assert_eq!(clean.checks[0].message, OPTIONAL_RTK_NOT_ENABLED_MSG);

        let mut cfg_enabled = empty_report();
        audit_rtk_wrappers_at(&mut cfg_enabled, tmp.path(), true, None);
        assert_eq!(cfg_enabled.warns, 1);
        assert_eq!(cfg_enabled.checks[0].severity, CheckSeverity::Warn);
        assert!(cfg_enabled.checks[0]
            .message
            .contains("defaults.rtkTerminal = true"));

        let mut prof_enabled = empty_report();
        audit_rtk_wrappers_at(&mut prof_enabled, tmp.path(), false, Some("rust"));
        assert_eq!(prof_enabled.warns, 1);
        assert!(prof_enabled.checks[0]
            .message
            .contains("profile 'rust' enables rtk-terminal"));
    }

    #[test]
    fn linux_watcher_walk_bounds_count_depth_symlinks_and_workspace_root_guard() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();

        // Non-workspace directory, filesystem root, bare `.vscode/extensions/`, and `$HOME`
        // (even with `.vscode/extensions/` or `.vscode/settings.json`) are never crawled by cwd fallback.
        let fake_home = TempDir::new().expect("fake home");
        fs::create_dir_all(fake_home.path().join(".vscode/extensions"))
            .expect("mkdir home .vscode");
        fs::write(fake_home.path().join(".vscode/argv.json"), "{}\n").expect("write argv.json");
        assert!(!looks_like_workspace_root_with_home(
            fake_home.path(),
            Some(fake_home.path())
        ));
        fs::write(fake_home.path().join(".vscode/settings.json"), "{}\n")
            .expect("write home settings");
        assert!(!looks_like_workspace_root_with_home(
            fake_home.path(),
            Some(fake_home.path())
        ));

        assert!(!looks_like_workspace_root_with_home(
            root,
            Some(fake_home.path())
        ));
        assert!(!looks_like_workspace_root_with_home(
            Path::new("/"),
            Some(fake_home.path())
        ));
        fs::create_dir_all(root.join(".vscode/extensions")).expect("mkdir .vscode/extensions");
        assert!(
            !looks_like_workspace_root_with_home(root, Some(fake_home.path())),
            "bare .vscode/extensions without workspace config file must not trigger workspace crawl"
        );
        fs::write(root.join(".vscode/settings.json"), "{}\n").expect("write ws settings");
        assert!(looks_like_workspace_root_with_home(
            root,
            Some(fake_home.path())
        ));
        fs::remove_dir_all(root.join(".vscode/extensions")).expect("clean .vscode/extensions");

        // Build 20 directories plus a symlink cycle back to root.
        for i in 0..20 {
            fs::create_dir_all(root.join(format!("pkg/d-{i}"))).expect("mkdir sub");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root, root.join("pkg/cycle-to-root"))
                .expect("create symlink cycle");
        }

        // Bounded walk stops immediately at max_dirs + 1 instead of traversing all 22 dirs.
        let bounded = count_watched_directories_bounded(root, 4);
        assert_eq!(bounded.count, 5);
        assert!(bounded.truncated);

        // Full walk skips symlink cycle and finishes cleanly with exact directory count (.vscode + pkg + 20 d-* = 22).
        let full = count_watched_directories_bounded(root, 1_000);
        assert_eq!(full.count, 22);
        assert!(!full.truncated);

        // Deep chain beyond MAX_LINUX_WATCHER_WALK_DEPTH sets `truncated = true` and terminates cleanly.
        let deep_tmp = TempDir::new().expect("deep tempdir");
        let mut cur = deep_tmp.path().to_path_buf();
        for i in 0..(MAX_LINUX_WATCHER_WALK_DEPTH + 4) {
            cur = cur.join(format!("l{i}"));
            fs::create_dir(&cur).expect("mkdir deep");
        }
        let deep = count_watched_directories_bounded(deep_tmp.path(), 1_000);
        assert_eq!(deep.count, MAX_LINUX_WATCHER_WALK_DEPTH);
        assert!(deep.truncated);
    }
}
