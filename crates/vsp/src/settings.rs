//! Typed runtime environment settings (`BaseSettings` equivalent backed by `envconfig`).
//!
//! Consolidates all 21 process environment variables read across `crates/vsp` into a single
//! immutable [`RuntimeSettings`] snapshot with:
//! - Exact raw `Option<String>` ingestion via `envconfig::Envconfig` (zero TOML/auto-coercion),
//! - Fail-closed `== "1"` semantics on all security bypass and mode flags,
//! - Presence-only (`no-color.org`) handling of `NO_COLOR` (including `NO_COLOR=""`),
//! - Exact timeout precedence (`VSP_CODE_TIMEOUT_SECS` > `VSP_CODE_TIMEOUT_MS` > `120s`, and
//!   `VSP_LOCK_TIMEOUT_MS` > `10s`) with graceful fallback on malformed values,
//! - Pure deterministic [`RuntimeSettings::from_map`] for parallel unit tests with zero global
//!   `std::env` mutation.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use envconfig::Envconfig;

use crate::marketplace::DEFAULT_MARKETPLACE_API_URL;
use crate::storage::DEFAULT_LOCK_TIMEOUT;
use crate::types::redact_url_userinfo;
use crate::vscode::DEFAULT_CODE_TIMEOUT_SECS;

/// Module-private `envconfig` loader keeping all 21 environment variables as raw `Option<String>`
/// so no implicit type coercion or parse failure occurs on malformed optional overrides.
#[derive(Envconfig)]
struct RawEnvSettings {
    #[envconfig(from = "VSPCLI_ROOT")]
    catalog_root_override: Option<String>,
    #[envconfig(from = "ARTAGON_VSCODE_PINS_FILE")]
    pins_file_override: Option<String>,
    #[envconfig(from = "HOME")]
    home_dir: Option<String>,
    #[envconfig(from = "XDG_CONFIG_HOME")]
    xdg_config_home: Option<String>,
    #[envconfig(from = "XDG_STATE_HOME")]
    xdg_state_home: Option<String>,
    #[envconfig(from = "XDG_CACHE_HOME")]
    xdg_cache_home: Option<String>,
    #[envconfig(from = "XDG_BIN_HOME")]
    xdg_bin_home: Option<String>,
    #[envconfig(from = "VSCODE_USER_DATA_DIR")]
    vscode_user_data_dir: Option<String>,
    #[envconfig(from = "VSCODE_USER_DIR")]
    vscode_user_dir: Option<String>,
    #[envconfig(from = "VSCODE_VSIX_CACHE_DIR")]
    vsix_cache_dir: Option<String>,
    #[envconfig(from = "VSP_CODE_TIMEOUT_SECS")]
    code_timeout_secs: Option<String>,
    #[envconfig(from = "VSP_CODE_TIMEOUT_MS")]
    code_timeout_ms: Option<String>,
    #[envconfig(from = "VSP_LOCK_TIMEOUT_MS")]
    lock_timeout_ms: Option<String>,
    #[envconfig(from = "VSP_MARKETPLACE_API_URL")]
    marketplace_api_url: Option<String>,
    #[envconfig(from = "VSP_COMPAT_VSPCLI")]
    compat_vspcli: Option<String>,
    #[envconfig(from = "NO_COLOR")]
    no_color: Option<String>,
    #[envconfig(from = "ARTAGON_VSCODE_ALLOW_UNLOCKED")]
    allow_unlocked: Option<String>,
    #[envconfig(from = "ARTAGON_VSCODE_BYPASS_PINS")]
    bypass_pins: Option<String>,
    #[envconfig(from = "ARTAGON_VSCODE_ALLOW_TEST_PIN_URL")]
    allow_test_pin_urls: Option<String>,
    #[envconfig(from = "ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER")]
    trust_unknown_publisher: Option<String>,
    #[envconfig(from = "ARTAGON_VSCODE_TEST_RUNNING")]
    test_vscode_running_hook: Option<String>,
}

/// Consolidated, validated snapshot of all 21 runtime environment variables used by `vsp`.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeSettings {
    /// Non-empty trimmed `VSPCLI_ROOT` catalog override directory.
    pub catalog_root_override: Option<PathBuf>,
    /// Non-empty trimmed `ARTAGON_VSCODE_PINS_FILE` override manifest path.
    pub pins_file_override: Option<PathBuf>,
    /// Raw non-empty `HOME` directory (may be relative; use [`Self::trusted_xdg_config_home`]
    /// when a working-directory-independent absolute path is required).
    pub home_dir: Option<PathBuf>,
    /// Validated absolute `XDG_CONFIG_HOME` directory (trailing slashes stripped; relative values ignored).
    pub xdg_config_home: Option<PathBuf>,
    /// Validated absolute `XDG_STATE_HOME` directory (trailing slashes stripped; relative values ignored).
    pub xdg_state_home: Option<PathBuf>,
    /// Validated absolute `XDG_CACHE_HOME` directory (trailing slashes stripped; relative values ignored).
    pub xdg_cache_home: Option<PathBuf>,
    /// Validated absolute `XDG_BIN_HOME` directory (trailing slashes stripped; relative values ignored).
    pub xdg_bin_home: Option<PathBuf>,
    /// Non-empty `VSCODE_USER_DATA_DIR` with trailing slashes stripped.
    pub vscode_user_data_dir: Option<PathBuf>,
    /// Non-empty `VSCODE_USER_DIR` with trailing slashes stripped.
    pub vscode_user_dir: Option<PathBuf>,
    /// Non-empty trimmed `VSCODE_VSIX_CACHE_DIR` override path.
    pub vsix_cache_dir: Option<PathBuf>,
    /// Effective `code` subprocess timeout (`VSP_CODE_TIMEOUT_SECS` > `VSP_CODE_TIMEOUT_MS` > `120s`).
    pub code_timeout: Duration,
    /// Effective advisory lock timeout (`VSP_LOCK_TIMEOUT_MS` > `10s`; `0` is accepted).
    pub lock_timeout: Duration,
    /// Optional non-empty `VSP_MARKETPLACE_API_URL` override endpoint.
    pub marketplace_api_url: Option<String>,
    /// `true` strictly when `VSP_COMPAT_VSPCLI == "1"`.
    pub compat_vspcli: bool,
    /// `true` whenever `NO_COLOR` is present in the environment (including empty `NO_COLOR=""`).
    pub no_color: bool,
    /// `true` strictly when `ARTAGON_VSCODE_ALLOW_UNLOCKED == "1"`.
    pub allow_unlocked: bool,
    /// `true` strictly when `ARTAGON_VSCODE_BYPASS_PINS == "1"`.
    pub bypass_pins: bool,
    /// `true` strictly when `ARTAGON_VSCODE_ALLOW_TEST_PIN_URL == "1"`.
    pub allow_test_pin_urls: bool,
    /// `true` strictly when `ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER == "1"`.
    pub trust_unknown_publisher: bool,
    /// Explicit test hook from `ARTAGON_VSCODE_TEST_RUNNING` (`"1"` -> `Some(true)`,
    /// `"0"` -> `Some(false)`, anything else or unset -> `None`).
    pub test_vscode_running_hook: Option<bool>,
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self {
            catalog_root_override: None,
            pins_file_override: None,
            home_dir: None,
            xdg_config_home: None,
            xdg_state_home: None,
            xdg_cache_home: None,
            xdg_bin_home: None,
            vscode_user_data_dir: None,
            vscode_user_dir: None,
            vsix_cache_dir: None,
            code_timeout: Duration::from_secs(DEFAULT_CODE_TIMEOUT_SECS),
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            marketplace_api_url: None,
            compat_vspcli: false,
            no_color: false,
            allow_unlocked: false,
            bypass_pins: false,
            allow_test_pin_urls: false,
            trust_unknown_publisher: false,
            test_vscode_running_hook: None,
        }
    }
}

impl fmt::Debug for RuntimeSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_api = self.marketplace_api_url.as_deref().map(redact_url_userinfo);
        f.debug_struct("RuntimeSettings")
            .field("catalog_root_override", &self.catalog_root_override)
            .field("pins_file_override", &self.pins_file_override)
            .field("home_dir", &self.home_dir)
            .field("xdg_config_home", &self.xdg_config_home)
            .field("xdg_state_home", &self.xdg_state_home)
            .field("xdg_cache_home", &self.xdg_cache_home)
            .field("xdg_bin_home", &self.xdg_bin_home)
            .field("vscode_user_data_dir", &self.vscode_user_data_dir)
            .field("vscode_user_dir", &self.vscode_user_dir)
            .field("vsix_cache_dir", &self.vsix_cache_dir)
            .field("code_timeout", &self.code_timeout)
            .field("lock_timeout", &self.lock_timeout)
            .field("marketplace_api_url", &redacted_api)
            .field("compat_vspcli", &self.compat_vspcli)
            .field("no_color", &self.no_color)
            .field("allow_unlocked", &self.allow_unlocked)
            .field("bypass_pins", &self.bypass_pins)
            .field("allow_test_pin_urls", &self.allow_test_pin_urls)
            .field("trust_unknown_publisher", &self.trust_unknown_publisher)
            .field("test_vscode_running_hook", &self.test_vscode_running_hook)
            .finish()
    }
}

impl From<RawEnvSettings> for RuntimeSettings {
    fn from(raw: RawEnvSettings) -> Self {
        let code_timeout = parse_positive_u64(raw.code_timeout_secs.as_deref())
            .map(Duration::from_secs)
            .or_else(|| {
                parse_positive_u64(raw.code_timeout_ms.as_deref()).map(Duration::from_millis)
            })
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_CODE_TIMEOUT_SECS));

        let lock_timeout = raw
            .lock_timeout_ms
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map_or(DEFAULT_LOCK_TIMEOUT, Duration::from_millis);

        let test_vscode_running_hook = match raw.test_vscode_running_hook.as_deref() {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        };

        let marketplace_api_url = raw
            .marketplace_api_url
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string());

        Self {
            catalog_root_override: parse_trimmed_non_empty_path(raw.catalog_root_override),
            pins_file_override: parse_trimmed_non_empty_path(raw.pins_file_override),
            home_dir: raw.home_dir.filter(|s| !s.is_empty()).map(PathBuf::from),
            xdg_config_home: parse_xdg_abs_dir(raw.xdg_config_home),
            xdg_state_home: parse_xdg_abs_dir(raw.xdg_state_home),
            xdg_cache_home: parse_xdg_abs_dir(raw.xdg_cache_home),
            xdg_bin_home: parse_xdg_abs_dir(raw.xdg_bin_home),
            vscode_user_data_dir: parse_strip_trailing_slash_path(raw.vscode_user_data_dir),
            vscode_user_dir: parse_strip_trailing_slash_path(raw.vscode_user_dir),
            vsix_cache_dir: parse_trimmed_non_empty_path(raw.vsix_cache_dir),
            code_timeout,
            lock_timeout,
            marketplace_api_url,
            compat_vspcli: is_exact_one(raw.compat_vspcli.as_deref()),
            no_color: raw.no_color.is_some(),
            allow_unlocked: is_exact_one(raw.allow_unlocked.as_deref()),
            bypass_pins: is_exact_one(raw.bypass_pins.as_deref()),
            allow_test_pin_urls: is_exact_one(raw.allow_test_pin_urls.as_deref()),
            trust_unknown_publisher: is_exact_one(raw.trust_unknown_publisher.as_deref()),
            test_vscode_running_hook,
        }
    }
}

impl RuntimeSettings {
    /// Reads all 21 settings from the current process environment (never panics).
    ///
    /// Also checks `std::env::var_os("NO_COLOR").is_some()` and `std::env::var_os("HOME")` so
    /// presence-only `NO_COLOR` and non-UTF-8 `HOME` match existing `vscode.rs`/`cli.rs` behavior.
    #[must_use]
    pub fn from_env() -> Self {
        let mut settings = RawEnvSettings::init_from_env()
            .map(Self::from)
            .unwrap_or_default();
        if std::env::var_os("NO_COLOR").is_some() {
            settings.no_color = true;
        }
        if settings.home_dir.is_none() {
            settings.home_dir = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
        }
        settings
    }

    /// Pure deterministic constructor reading from an explicit key-value map (safe for parallel
    /// unit tests with zero global `std::env` mutation).
    #[must_use]
    pub fn from_map(env: &HashMap<String, String>) -> Self {
        RawEnvSettings::init_from_hashmap(env)
            .map(Self::from)
            .unwrap_or_default()
    }

    /// Resolves the effective home directory, falling back to `/` when `HOME` is unset or empty
    /// (matching [`crate::vscode::home_dir`]).
    #[must_use]
    pub fn effective_home_dir(&self) -> PathBuf {
        self.home_dir.clone().unwrap_or_else(|| PathBuf::from("/"))
    }

    /// Resolves `${XDG_CONFIG_HOME:-~/.config}` ignoring relative `XDG_CONFIG_HOME` values
    /// (matching [`crate::vscode::resolve_xdg_config_home`]).
    #[must_use]
    pub fn effective_xdg_config_home(&self) -> PathBuf {
        self.xdg_config_home
            .clone()
            .unwrap_or_else(|| self.effective_home_dir().join(".config"))
    }

    /// Resolves a working-directory-independent XDG config home: an absolute `XDG_CONFIG_HOME`,
    /// or `$HOME/.config` when `HOME` is absolute (matching [`crate::vscode::trusted_xdg_config_home`]).
    #[must_use]
    pub fn trusted_xdg_config_home(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.xdg_config_home {
            return Some(dir.clone());
        }
        self.home_dir
            .as_ref()
            .filter(|home| home.is_absolute())
            .map(|home| home.join(".config"))
    }

    /// Resolves `${XDG_STATE_HOME:-~/.local/state}` ignoring relative `XDG_STATE_HOME` values
    /// (matching [`crate::provenance::resolve_xdg_state_home`]).
    #[must_use]
    pub fn effective_xdg_state_home(&self) -> PathBuf {
        self.xdg_state_home
            .clone()
            .unwrap_or_else(|| self.effective_home_dir().join(".local/state"))
    }

    /// Resolves `${XDG_CACHE_HOME:-~/.cache}` ignoring relative `XDG_CACHE_HOME` values
    /// (matching [`crate::provenance::resolve_xdg_cache_home`]).
    #[must_use]
    pub fn effective_xdg_cache_home(&self) -> PathBuf {
        self.xdg_cache_home
            .clone()
            .unwrap_or_else(|| self.effective_home_dir().join(".cache"))
    }

    /// Resolves `${XDG_BIN_HOME:-~/.local/bin}` ignoring relative `XDG_BIN_HOME` values
    /// (matching [`crate::self_ops::default_bin_dir`]).
    #[must_use]
    pub fn effective_xdg_bin_home(&self) -> PathBuf {
        self.xdg_bin_home
            .clone()
            .unwrap_or_else(|| self.effective_home_dir().join(".local/bin"))
    }

    /// Resolves the VSIX cache directory honoring an explicit override, `VSCODE_VSIX_CACHE_DIR`,
    /// or `${XDG_CACHE_HOME:-~/.cache}/vsp/vsix` (matching [`crate::vsix::resolve_vsix_cache_dir`]).
    #[must_use]
    pub fn effective_vsix_cache_dir(&self, override_dir: Option<&Path>) -> PathBuf {
        if let Some(dir) = override_dir {
            return dir.to_path_buf();
        }
        if let Some(env_dir) = &self.vsix_cache_dir {
            return env_dir.clone();
        }
        self.effective_xdg_cache_home().join("vsp/vsix")
    }

    /// Returns the effective Marketplace extensionquery API URL, falling back to
    /// [`DEFAULT_MARKETPLACE_API_URL`].
    #[must_use]
    pub fn effective_marketplace_api_url(&self) -> &str {
        self.marketplace_api_url
            .as_deref()
            .unwrap_or(DEFAULT_MARKETPLACE_API_URL)
    }

    /// Returns `true` when unlocked pin bypass is active via CLI flag or either exact-`"1"` env
    /// variable (`ARTAGON_VSCODE_ALLOW_UNLOCKED=1` or `ARTAGON_VSCODE_BYPASS_PINS=1`).
    #[must_use]
    pub const fn unlocked_bypass_active(&self, cli_allow_unlocked: bool) -> bool {
        cli_allow_unlocked || self.allow_unlocked || self.bypass_pins
    }
}

fn is_exact_one(raw: Option<&str>) -> bool {
    raw == Some("1")
}

fn parse_positive_u64(raw: Option<&str>) -> Option<u64> {
    raw?.trim().parse::<u64>().ok().filter(|&n| n > 0)
}

fn parse_trimmed_non_empty_path(raw: Option<String>) -> Option<PathBuf> {
    let val = raw?;
    let trimmed = val.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn parse_strip_trailing_slash_path(raw: Option<String>) -> Option<PathBuf> {
    let val = raw?;
    let trimmed = val.trim_end_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn parse_xdg_abs_dir(raw: Option<String>) -> Option<PathBuf> {
    let val = raw?;
    let trimmed = val.trim_end_matches('/');
    if trimmed.starts_with('/') {
        Some(PathBuf::from(trimmed))
    } else {
        None
    }
}
