//! Personal user configuration (`${XDG_CONFIG_HOME:-~/.config}/vsp/config.jsonc`).
//!
//! The user configuration lets one person define personal defaults and custom profiles
//! without a fork of the catalog repository. It is JSONC with `version: 1`:
//!
//! ```jsonc
//! {
//!   "version": 1,
//!   "defaults": { "ux": "crisp", "ai": "copilot", "rtkTerminal": false },
//!   "profiles": {
//!     "my-rust": {
//!       "description": "Rust with my Git tools",
//!       "extends": "rust",
//!       "with": ["git-pro"],
//!       "without": [],
//!       "overrides": { "editor.fontSize": 14, "[rust]": { "editor.formatOnSave": true } },
//!       "extraExtensions": ["publisher.name"]
//!     }
//!   }
//! }
//! ```
//!
//! # Security invariants
//!
//! - **One source only.** [`load_user_config`] reads the explicit `--config <PATH>` file, or
//!   the XDG default file when it exists. It never reads `.vsp.toml`, `.vsp.jsonc`, or any
//!   other file from the current working directory.
//! - **No wildcard publisher trust.** `trust`, `publishers`, and `trustedPublishers` keys are
//!   rejected with exit `4`. Catalog-external extensions are allowed by exact ID only.
//! - **Dotted-key rule.** Each `overrides` key must be a literal VS Code setting ID (it
//!   contains `.`) or a `[language]` block. Bare keys such as `"chat"` are rejected with
//!   exit `4`, so a nested object cannot rebuild a denied setting path.
//! - **Autonomy deny-list.** [`check_autonomy_denylist`] runs on each override map. A hit is
//!   rejected with exit `5`, and no flag bypasses this check.
//! - **Exact-ID extra extensions.** `extraExtensions` entries must match `publisher.name`.
//!   Compromised and removed catalog IDs are rejected with exit `5`. Catalog-external IDs are
//!   accepted as Tier 3 [`ExtensionTrustTier::UserUnlocked`] and `vsp doctor` reports them.
//!
//! Personal `defaults` and `overrides` apply to personal targets only (named profiles and
//! the Default user profile). Team-shareable workspace files are never changed by them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use garde::Validate;
use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::{serde_as, DefaultOnNull};

use crate::exit_codes::{VspError, VspResult};
use crate::jsonc::parse_jsonc_value;
use crate::model::{
    AiMode, ExtensionStatus, ProfileRecipe, ScopedOverrides, UxPreset, WorkspaceCatalog,
};
use crate::policy::{
    check_autonomy_denylist, check_autonomy_denylist_detailed_with_policy,
    check_deprecated_keys_at_date, flatten_setting_paths,
};
use crate::provenance::{ensure_no_symlink_components, write_file_atomic};
use crate::resolver::{
    merge_json_object_into, recursive_object_multiply, resolve_profile_recipe, BundleAdditions,
};
use crate::types::{ExactExtensionId, PackId, SettingOverrideKey, UserProfileId};
use crate::validation::{
    deserialize_with_path, ErrorClass, FieldPath, PathSegment, ValidationAccumulator,
    ValidationCode, ValidationError, ValidationIssue,
};
use crate::vscode::{resolve_xdg_config_home, trusted_xdg_config_home};

/// Supported user configuration schema version (`"version": 1`).
pub const USER_CONFIG_VERSION: u64 = 1;

/// Stable label for catalog-external extensions that a user enabled by exact ID.
pub const USER_UNLOCKED_LABEL: &str = "user-unlocked";

/// Upper size limit for a user configuration file (1 MiB).
const MAX_USER_CONFIG_BYTES: u64 = 1024 * 1024;

/// Key names that would grant publisher-wide trust (compared after normalization).
const TRUST_KEYS: &[&str] = &["trust", "publishers", "trustedpublishers"];

/// Allowed keys on the root user configuration object (`$schema` is explicitly allowed).
const ROOT_ALLOWED_KEYS: &[&str] = &["$schema", "version", "defaults", "profiles"];

/// Allowed keys on the `defaults` object.
const DEFAULTS_ALLOWED_KEYS: &[&str] = &["ux", "ai", "rtkTerminal"];

/// Allowed keys on each `profiles.<name>` object.
const PROFILE_ALLOWED_KEYS: &[&str] = &[
    "description",
    "extends",
    "with",
    "without",
    "overrides",
    "extraExtensions",
];

/// Canonical rejection message for wildcard or publisher-wide trust keys.
const TRUST_KEY_REJECT_MSG: &str = "publisher trust is not configurable; wildcard or \
    publisher-wide trust is rejected and catalog-external extensions are allowed by exact ID \
    only (use profiles.<name>.extraExtensions)";

/// Personal defaults from the `defaults` object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserDefaults {
    /// Default UX preset for personal targets (`defaults.ux`).
    pub ux: Option<UxPreset>,
    /// Default AI mode for personal targets (`defaults.ai`).
    pub ai: Option<AiMode>,
    /// `true` adds the `rtk-terminal` pack; `false` skips RTK wrapper installation.
    pub rtk_terminal: Option<bool>,
}

/// One custom profile from the `profiles` object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserProfile {
    /// Profile name (the key in `profiles`).
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// Catalog preset or pack that this profile extends.
    pub extends: Option<String>,
    /// Pack IDs to add.
    pub with: Vec<String>,
    /// Pack IDs to exclude.
    pub without: Vec<String>,
    /// Profile-scope setting overrides (literal setting IDs and `[language]` blocks).
    pub overrides: Map<String, Value>,
    /// Exact extension IDs to install in addition to the resolved packs.
    pub extra_extensions: Vec<String>,
}

/// Parsed and schema-validated user configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserConfig {
    /// File that the configuration was read from.
    pub path: PathBuf,
    /// Personal defaults.
    pub defaults: UserDefaults,
    /// Custom profiles indexed by name.
    pub profiles: BTreeMap<String, UserProfile>,
}

/// Supply-chain trust tier of one `extraExtensions` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ExtensionTrustTier {
    /// The catalog knows the extension. Publisher allowlist and VSIX pin checks apply.
    #[serde(rename = "catalog")]
    Catalog,
    /// Tier 3: catalog-external extension that the user enabled by exact ID.
    #[serde(rename = "user-unlocked")]
    UserUnlocked,
}

impl ExtensionTrustTier {
    /// Returns the stable label (`"catalog"` or `"user-unlocked"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::UserUnlocked => USER_UNLOCKED_LABEL,
        }
    }
}

/// One resolved `extraExtensions` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtraExtension {
    /// Lowercase extension ID (`publisher.name`).
    pub id: String,
    /// Trust tier of the extension.
    pub tier: ExtensionTrustTier,
}

/// Resolved data of one user profile after [`apply_user_config`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserProfileOverlay {
    /// Catalog preset or pack that the profile extends.
    pub extends: Option<String>,
    /// Validated profile-scope overrides (dotted-key rule and deny-list already applied).
    pub overrides: Map<String, Value>,
    /// Resolved extra extensions in declaration order.
    pub extra_extensions: Vec<ExtraExtension>,
}

/// Side data for user profiles that [`apply_user_config`] added to a catalog.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserOverlay {
    /// Resolved user profiles indexed by profile name.
    pub profiles: BTreeMap<String, UserProfileOverlay>,
    /// Advisory policy warnings produced while validating user overrides (for example
    /// deprecated keys used before their `removeAfter` date or `warnValues` migration notices).
    pub warnings: Vec<String>,
}

impl UserOverlay {
    /// Returns `true` when `name` is a custom user profile.
    #[must_use]
    pub fn is_user_profile(&self, name: &str) -> bool {
        self.profiles.contains_key(name)
    }

    /// Applies the overrides of user profile `name` as the last settings layer.
    ///
    /// The catalog compiler removes the managed UX keys (font, theme, and similar) and then
    /// applies the selected UX preset. A personal override of such a key must still win, so
    /// callers invoke this function after the UX step. Overridden keys are also removed
    /// from `delete_keys`. Unknown profile names change nothing.
    pub fn apply_final_overrides(
        &self,
        name: &str,
        desired_settings: &mut Map<String, Value>,
        delete_keys: &mut Vec<String>,
    ) {
        let Some(profile) = self.profiles.get(name) else {
            return;
        };
        if profile.overrides.is_empty() {
            return;
        }
        merge_json_object_into(desired_settings, profile.overrides.clone());
        delete_keys.retain(|key| !profile.overrides.contains_key(key));
    }

    /// Returns the bundle additions (overrides and extra extension IDs) of each user profile.
    #[must_use]
    pub fn bundle_additions(&self) -> BTreeMap<String, BundleAdditions> {
        self.profiles
            .iter()
            .map(|(name, p)| {
                (
                    name.clone(),
                    BundleAdditions {
                        settings: p.overrides.clone(),
                        extensions: p.extra_extensions.iter().map(|e| e.id.clone()).collect(),
                    },
                )
            })
            .collect()
    }

    /// Returns the resolved extra extensions of user profile `name` (empty when unknown).
    #[must_use]
    pub fn extras_for(&self, name: &str) -> &[ExtraExtension] {
        self.profiles
            .get(name)
            .map_or(&[], |p| p.extra_extensions.as_slice())
    }

    /// Returns the extra extensions of user profile `name` that apply under `ai`, after a
    /// fail-closed re-check of each entry against `catalog`.
    ///
    /// The planner and the sync engine call this immediately before they use the extras, so
    /// the checks do not depend on the config-load step alone.
    ///
    /// Re-check (each failure is exit `5`): the ID syntax is valid, the publisher is not in
    /// [`WorkspaceCatalog::blocked_publishers`], a `user-unlocked` entry is still unknown to
    /// the catalog, and a `catalog` entry is still `active`.
    ///
    /// AI mode: with [`AiMode::Off`], catalog `AI`-group extensions are dropped. With
    /// [`AiMode::Copilot`], only `github.copilot-chat` stays from that group. This is the
    /// same rule as bundle import, so an extra can never override `--ai` or `defaults.ai`.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::SafetyRefusal`] (exit `5`) when the re-check fails.
    pub fn effective_extras(
        &self,
        catalog: &WorkspaceCatalog,
        name: &str,
        ai: Option<AiMode>,
    ) -> VspResult<Vec<ExtraExtension>> {
        let mut out = Vec::new();
        for extra in self.extras_for(name) {
            let context = format!("user profile '{name}'");
            let exact = ExactExtensionId::try_new(&extra.id)
                .map_err(|err| VspError::SafetyRefusal(format!("{context}: {err}")))?;
            if catalog.is_blocked_publisher(exact.as_str()) {
                return Err(blocked_publisher_error(exact.as_str(), &context));
            }
            let record = catalog.extension_record(exact.as_str());
            let tier_still_valid = match extra.tier {
                ExtensionTrustTier::UserUnlocked => record.is_none(),
                ExtensionTrustTier::Catalog => {
                    record.is_some_and(|rec| rec.status == ExtensionStatus::Active)
                }
            };
            if !tier_still_valid {
                return Err(VspError::SafetyRefusal(format!(
                    "{context}: extension '{}' no longer matches its '{}' trust tier in the catalog",
                    extra.id,
                    extra.tier.as_str()
                )));
            }

            let is_ai_group = record.is_some_and(|rec| rec.group.eq_ignore_ascii_case("AI"));
            let dropped_by_ai_mode = is_ai_group
                && match ai {
                    Some(AiMode::Off) => true,
                    Some(AiMode::Copilot) => !extra.id.eq_ignore_ascii_case("github.copilot-chat"),
                    Some(AiMode::Full) | None => false,
                };
            if !dropped_by_ai_mode {
                out.push(extra.clone());
            }
        }
        Ok(out)
    }
}

/// Values that [`render_starter_config`] writes as active (uncommented) entries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StarterSeed {
    /// Active `defaults.ux` value.
    pub ux: Option<UxPreset>,
    /// Active `defaults.ai` value.
    pub ai: Option<AiMode>,
    /// Active `defaults.rtkTerminal` value.
    pub rtk_terminal: Option<bool>,
    /// Active custom profile entry.
    pub profile: Option<UserProfile>,
}

/// Returns the default user configuration path
/// (`${XDG_CONFIG_HOME:-~/.config}/vsp/config.jsonc`).
///
/// This function always gives a path, for use in messages. To read or write the default
/// file, use [`trusted_default_user_config_path`].
#[must_use]
pub fn default_user_config_path() -> PathBuf {
    resolve_xdg_config_home().join("vsp/config.jsonc")
}

/// Returns the default user configuration path only when it does not depend on the
/// working directory.
///
/// `None` means that `XDG_CONFIG_HOME` is absent or relative and `HOME` is absent, empty,
/// or relative. In that case there is no default user configuration: `vsp` never resolves
/// it against the working directory or the filesystem root.
#[must_use]
pub fn trusted_default_user_config_path() -> Option<PathBuf> {
    trusted_xdg_config_home().map(|dir| dir.join("vsp/config.jsonc"))
}

/// Returns the explicit `--config <PATH>` value, or the default path when it is absent.
#[must_use]
pub fn resolve_user_config_path(cli_config: Option<&Path>) -> PathBuf {
    cli_config.map_or_else(default_user_config_path, Path::to_path_buf)
}

/// Loads the user configuration from exactly one location.
///
/// - With `cli_config`, only that file is read. A missing file is an error.
/// - Without `cli_config`, the XDG default file is read when it exists. `Ok(None)` is
///   returned when it does not exist, and when the default path cannot be trusted
///   (see [`trusted_default_user_config_path`]).
///
/// Files in the current working directory (`.vsp.toml`, `.vsp.jsonc`) are never read.
///
/// On Unix, the file must be owned by the effective user and must not be writable by its
/// group or by others. The file can add unpinned extensions and settings overrides, so a
/// file that another account can change is not trusted.
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`): the explicit `--config` file does not exist.
/// - [`VspError::UsageOrConfig`] (exit `4`): unreadable, oversized, malformed, or
///   schema-invalid configuration, including wildcard trust keys and bare override keys.
/// - [`VspError::SafetyRefusal`] (exit `5`): an override matches the autonomy deny-list, or
///   (Unix) the file has a different owner or is writable by group or others.
pub fn load_user_config(cli_config: Option<&Path>) -> VspResult<Option<UserConfig>> {
    let path = match cli_config {
        Some(explicit) => {
            if !explicit.is_file() {
                return Err(VspError::TargetMissing(format!(
                    "user config file not found: {} (from --config)",
                    explicit.display()
                )));
            }
            explicit.to_path_buf()
        }
        None => match trusted_default_user_config_path() {
            Some(default_path) if default_path.is_file() => default_path,
            _ => return Ok(None),
        },
    };

    let unreadable = |err: std::io::Error| {
        VspError::UsageOrConfig(format!("cannot read user config {}: {err}", path.display()))
    };
    // One open handle for the checks and the read: the checked file is the file that is read.
    let file = fs::File::open(&path).map_err(unreadable)?;
    let meta = file.metadata().map_err(unreadable)?;
    check_user_config_permissions(&path, &meta)?;
    if meta.len() > MAX_USER_CONFIG_BYTES {
        return Err(VspError::UsageOrConfig(format!(
            "user config {} is larger than {MAX_USER_CONFIG_BYTES} bytes",
            path.display()
        )));
    }
    let mut text = String::new();
    file.take(MAX_USER_CONFIG_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(unreadable)?;
    if text.len() as u64 > MAX_USER_CONFIG_BYTES {
        return Err(VspError::UsageOrConfig(format!(
            "user config {} is larger than {MAX_USER_CONFIG_BYTES} bytes",
            path.display()
        )));
    }
    parse_user_config(&text, &path).map(Some)
}

/// Loading policy for the XDG default user configuration (`~/.config/vsp/config.jsonc`).
///
/// An explicit `--config <PATH>` always loads and fails closed (`exit 2`/`4`/`5`)
/// regardless of the selected scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserConfigScope {
    /// Skip reading the XDG default user configuration (for workspace-scoped,
    /// catalog-only, or maintainer commands that do not apply personal defaults).
    /// An explicit `--config <PATH>` still loads and fails closed.
    SkipDefault,
    /// Load the XDG default user configuration when present and fail closed on any
    /// syntax, schema, or permission error (matches [`load_user_config`]).
    Required,
    /// Attempt to load the XDG default user configuration when present; if loading or
    /// parsing fails, record a non-fatal warning in [`LoadedUserConfig::warnings`] and
    /// return `config: None`. An explicit `--config <PATH>` still fails closed.
    FallbackOnDefaultError,
}

/// Result returned by [`load_user_config_scoped`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedUserConfig {
    /// Loaded and validated user configuration, or `None` when absent, skipped, or fell back.
    pub config: Option<UserConfig>,
    /// Non-fatal warnings recorded when [`UserConfigScope::FallbackOnDefaultError`] ignored
    /// a malformed or unusable default user configuration.
    pub warnings: Vec<String>,
}

/// Loads user configuration according to `scope`, while always failing closed on an explicit
/// `--config <PATH>`.
///
/// - When `explicit_path` is `Some(path)`, that file is always read and validated via
///   [`load_user_config`]; any missing-file (`exit 2`), syntax/schema (`exit 4`), or
///   permission/deny-list (`exit 5`) failure is returned regardless of `scope`.
/// - When `explicit_path` is `None`:
///   - [`UserConfigScope::SkipDefault`] never reads the XDG default file and returns
///     `Ok(LoadedUserConfig::default())`.
///   - [`UserConfigScope::Required`] loads the XDG default file if present and fails closed.
///   - [`UserConfigScope::FallbackOnDefaultError`] loads the XDG default file if present
///     and converts any load/validation error into a warning with `config: None`.
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`): the explicit `--config` file does not exist.
/// - [`VspError::UsageOrConfig`] (exit `4`): unreadable, oversized, malformed, or
///   schema-invalid configuration (explicit `--config`, or default under
///   [`UserConfigScope::Required`]).
/// - [`VspError::SafetyRefusal`] (exit `5`): autonomy deny-list violation or unsafe Unix
///   ownership/permissions (explicit `--config`, or default under
///   [`UserConfigScope::Required`]).
pub fn load_user_config_scoped(
    explicit_path: Option<&Path>,
    scope: UserConfigScope,
) -> VspResult<LoadedUserConfig> {
    if let Some(path) = explicit_path {
        let config = load_user_config(Some(path))?;
        return Ok(LoadedUserConfig {
            config,
            warnings: Vec::new(),
        });
    }

    match scope {
        UserConfigScope::SkipDefault => Ok(LoadedUserConfig::default()),
        UserConfigScope::Required => Ok(LoadedUserConfig {
            config: load_user_config(None)?,
            warnings: Vec::new(),
        }),
        UserConfigScope::FallbackOnDefaultError => match load_user_config(None) {
            Ok(config) => Ok(LoadedUserConfig {
                config,
                warnings: Vec::new(),
            }),
            Err(err) => Ok(LoadedUserConfig {
                config: None,
                warnings: vec![format!("ignoring unusable default user config: {err}")],
            }),
        },
    }
}

/// Refuses a user configuration file that another account can change (Unix).
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) when the file owner is not the effective
/// user, or when the mode has a group-write or other-write bit (`mode & 0o022 != 0`).
#[cfg(unix)]
fn check_user_config_permissions(path: &Path, meta: &fs::Metadata) -> VspResult<()> {
    use std::os::unix::fs::MetadataExt;

    let euid = rustix::process::geteuid().as_raw();
    if meta.uid() != euid {
        return Err(VspError::SafetyRefusal(format!(
            "refusing user config {}: it is owned by uid {}, not by the current user (uid {euid})",
            path.display(),
            meta.uid()
        )));
    }
    let mode = meta.mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(VspError::SafetyRefusal(format!(
            "refusing user config {}: mode {mode:04o} lets group or others write it (run: chmod 600 {})",
            path.display(),
            path.display()
        )));
    }
    Ok(())
}

/// Platforms without Unix permissions have no owner or mode check.
#[cfg(not(unix))]
fn check_user_config_permissions(_path: &Path, _meta: &fs::Metadata) -> VspResult<()> {
    Ok(())
}

/// Raw wire DTO for the `defaults` object in personal user configuration (`config.jsonc`).
///
/// Captures unrecognized keys in [`Self::unknown`] (never bare `deny_unknown_fields`) so
/// Stage 1 validation rejects publisher-trust keys (`trust`, `publishers`, `trustedPublishers`)
/// with the canonical `"exact ID only"` diagnostic.
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(deny_unknown_fields)]
pub struct RawUserDefaultsDto {
    /// Optional default UX preset (`"crisp"`, `"retina"`, or `"default"`).
    #[serde(default)]
    #[garde(custom(validate_optional_ux))]
    #[schemars(schema_with = "ux_preset_option_schema")]
    pub ux: Option<String>,

    /// Optional default AI mode (`"full"`, `"copilot"`, or `"off"`).
    #[serde(default)]
    #[garde(custom(validate_optional_ai))]
    #[schemars(schema_with = "ai_mode_option_schema")]
    pub ai: Option<String>,

    /// Optional RTK terminal toggle (`rtkTerminal`).
    #[serde(default)]
    #[garde(skip)]
    pub rtk_terminal: Option<bool>,

    /// Unrecognized keys captured for Stage 1 trust-key and unknown-key validation.
    #[serde(flatten)]
    #[garde(custom(validate_defaults_unknown_keys))]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, Value>,
}

/// Raw wire DTO for one custom profile entry under `profiles.<name>` in `config.jsonc`.
///
/// Every nullable optional collection and string field pairs `#[serde(default)]` with
/// `#[serde_as(as = "DefaultOnNull")]` so both omitted keys and explicit JSON `null` normalize
/// cleanly to empty defaults.
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(deny_unknown_fields)]
pub struct RawUserProfileDto {
    /// Optional human-readable description (`description`), treating omitted or `null` as empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub description: String,

    /// Optional catalog preset or pack ID to extend (`extends`).
    #[serde(default)]
    #[garde(custom(validate_optional_pack_id))]
    #[schemars(schema_with = "pack_id_option_schema")]
    pub extends: Option<String>,

    /// Optional pack IDs to add (`with`), treating omitted or `null` as empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(inner(custom(validate_pack_id_elem)))]
    pub with: Vec<String>,

    /// Optional pack IDs to exclude (`without`), treating omitted or `null` as empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(inner(custom(validate_pack_id_elem)))]
    pub without: Vec<String>,

    /// Optional profile-scope setting overrides (`overrides`), treating omitted or `null` as empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(custom(validate_overrides_keys))]
    pub overrides: Map<String, Value>,

    /// Optional exact `publisher.name` extension IDs (`extraExtensions`), treating omitted or
    /// `null` as empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(
        rename("extraExtensions"),
        inner(custom(validate_exact_extension_id_elem))
    )]
    pub extra_extensions: Vec<String>,

    /// Unrecognized keys captured for Stage 1 trust-key and unknown-key validation.
    #[serde(flatten)]
    #[garde(custom(validate_profile_unknown_keys))]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, Value>,
}

/// Raw wire DTO for the root personal user configuration document (`config.jsonc`).
///
/// Accepts optional root `"$schema"` and captures unrecognized keys in [`Self::unknown`]
/// instead of using bare `deny_unknown_fields` so publisher-trust keys (`trust`, `publishers`,
/// `trustedPublishers`) emit the canonical `"exact ID only"` diagnostic.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(deny_unknown_fields)]
pub struct RawUserConfigDto {
    /// Optional JSON Schema URI (`"$schema"`), accepted and ignored at runtime.
    #[serde(rename = "$schema", default)]
    #[garde(skip)]
    pub schema: Option<String>,

    /// Required user configuration schema version (must equal [`USER_CONFIG_VERSION`], `1`).
    #[garde(custom(validate_config_version))]
    #[schemars(range(min = 1, max = 1))]
    pub version: u64,

    /// Optional personal defaults (`defaults`), treating omitted or explicit `null` as empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub defaults: RawUserDefaultsDto,

    /// Optional custom profile definitions (`profiles`), treating omitted or explicit `null` as
    /// empty.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive, custom(validate_profile_keys))]
    pub profiles: BTreeMap<String, RawUserProfileDto>,

    /// Unrecognized root keys captured for Stage 1 trust-key and unknown-key validation.
    #[serde(flatten)]
    #[garde(custom(validate_root_unknown_keys))]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, Value>,
}

/// Mirror of [`RawUserConfigDto`] without `#[serde(flatten)]` used only when Phase 1
/// deserialization fails so `serde_path_to_error` streams without `Content` buffering and
/// reports the exact nested [`FieldPath`] of any schema or type mismatch.
#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserConfigPathProbe {
    #[serde(rename = "$schema", default)]
    _schema: Option<String>,
    #[serde(rename = "version")]
    _version: u64,
    #[serde(default, rename = "defaults")]
    #[serde_as(as = "DefaultOnNull")]
    _defaults: UserDefaultsPathProbe,
    #[serde(default, rename = "profiles")]
    #[serde_as(as = "DefaultOnNull")]
    _profiles: BTreeMap<String, UserProfilePathProbe>,
}

/// Mirror of [`RawUserDefaultsDto`] without `#[serde(flatten)]` for exact Phase 1 field paths.
#[serde_as]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserDefaultsPathProbe {
    #[serde(default, rename = "ux")]
    _ux: Option<String>,
    #[serde(default, rename = "ai")]
    _ai: Option<String>,
    #[serde(default, rename = "rtkTerminal")]
    _rtk_terminal: Option<bool>,
}

/// Mirror of [`RawUserProfileDto`] without `#[serde(flatten)]` for exact Phase 1 field paths.
#[serde_as]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserProfilePathProbe {
    #[serde(default, rename = "description")]
    #[serde_as(as = "DefaultOnNull")]
    _description: String,
    #[serde(default, rename = "extends")]
    _extends: Option<String>,
    #[serde(default, rename = "with")]
    #[serde_as(as = "DefaultOnNull")]
    _with: Vec<String>,
    #[serde(default, rename = "without")]
    #[serde_as(as = "DefaultOnNull")]
    _without: Vec<String>,
    #[serde(default, rename = "overrides")]
    #[serde_as(as = "DefaultOnNull")]
    _overrides: Map<String, Value>,
    #[serde(default, rename = "extraExtensions")]
    #[serde_as(as = "DefaultOnNull")]
    _extra_extensions: Vec<String>,
}

fn ux_preset_option_schema(_gen: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["string", "null"],
        "enum": ["crisp", "retina", "default", null]
    })
}

fn ai_mode_option_schema(_gen: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["string", "null"],
        "enum": ["full", "copilot", "off", null]
    })
}

fn pack_id_option_schema(_gen: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["string", "null"],
        "pattern": "^[a-z0-9][a-z0-9-]*$"
    })
}

impl TryFrom<(RawUserConfigDto, PathBuf)> for UserConfig {
    type Error = ValidationError;

    fn try_from((raw, path): (RawUserConfigDto, PathBuf)) -> Result<Self, Self::Error> {
        let label = path.display().to_string();
        let source = format!("invalid user config {label}");
        let mut acc = ValidationAccumulator::new(source);

        // Stage 1: unknown/trust keys, schema version, defaults enums, and newtype syntax
        // (all exit 4). Must finish/checkpoint cleanly BEFORE Stage 2 deny-list checks (exit 5).
        collect_unknown_key_issues(
            &raw.unknown,
            ROOT_ALLOWED_KEYS,
            &FieldPath::root(),
            &mut acc,
        );

        if let Err(err) = validate_config_version(&raw.version, &()) {
            acc.push(
                FieldPath::from_key("version"),
                ValidationCode::UnsupportedVersion,
                ErrorClass::Config,
                err.message().to_string(),
            );
        }

        let defaults_path = FieldPath::from_key("defaults");
        collect_unknown_key_issues(
            &raw.defaults.unknown,
            DEFAULTS_ALLOWED_KEYS,
            &defaults_path,
            &mut acc,
        );
        if let Err(report) = raw.defaults.validate() {
            absorb_defaults_garde_report(&defaults_path, report, &mut acc);
        }

        let defaults = UserDefaults {
            ux: raw.defaults.ux.as_deref().and_then(parse_ux_preset),
            ai: raw.defaults.ai.as_deref().and_then(parse_ai_mode),
            rtk_terminal: raw.defaults.rtk_terminal,
        };

        let mut profiles = BTreeMap::new();
        for (name, raw_profile) in raw.profiles {
            let profile_path = FieldPath::from_key("profiles").with_key(&name);

            let valid_name = match UserProfileId::try_new(name.clone()) {
                Ok(id) => Some(id),
                Err(err) => {
                    acc.push_type_error(profile_path.clone(), err);
                    None
                }
            };

            collect_unknown_key_issues(
                &raw_profile.unknown,
                PROFILE_ALLOWED_KEYS,
                &profile_path,
                &mut acc,
            );

            if let Err(report) = raw_profile.validate() {
                absorb_profile_garde_report(&profile_path, report, &mut acc);
            }

            let extends = raw_profile
                .extends
                .as_deref()
                .and_then(|s| PackId::try_new(s).ok())
                .map(PackId::into_inner);
            let with = dedup_valid_pack_ids(&raw_profile.with);
            let without = dedup_valid_pack_ids(&raw_profile.without);
            for both in with.iter().filter(|id| without.contains(id)) {
                acc.push(
                    profile_path.clone(),
                    ValidationCode::CrossFieldConflict,
                    ErrorClass::Config,
                    format!("'{both}' is in both \"with\" and \"without\""),
                );
            }

            let overrides_path = profile_path.with_key("overrides");
            validate_override_map_into(&raw_profile.overrides, &overrides_path, true, &mut acc);

            let extra_extensions = dedup_valid_exact_extensions(&raw_profile.extra_extensions);

            if let Some(id) = valid_name {
                let key = id.into_inner();
                profiles.insert(
                    key.clone(),
                    UserProfile {
                        name: key,
                        description: raw_profile.description,
                        extends,
                        with,
                        without,
                        overrides: raw_profile.overrides,
                        extra_extensions,
                    },
                );
            }
        }

        // Stage 1 checkpoint: return all Stage 1 errors (exit 4) BEFORE running Stage 2
        // autonomy deny-list checks (exit 5).
        acc.checkpoint()?;

        // Stage 2: policy / autonomy deny-list checks (exit 5). Runs ONLY when Stage 1 is empty.
        for profile in profiles.values() {
            let where_ = format!("{label}: profiles.{}.overrides", profile.name);
            let hits = check_autonomy_denylist(&Value::Object(profile.overrides.clone()), &where_);
            if !hits.is_empty() {
                let summary: Vec<String> = hits.into_iter().map(|v| v.message).collect();
                acc.push(
                    FieldPath::from_key("profiles")
                        .with_key(&profile.name)
                        .with_key("overrides"),
                    ValidationCode::AutonomyPolicy,
                    ErrorClass::Safety,
                    format!(
                        "autonomy/exec-override deny-list violation: {}",
                        summary.join("; ")
                    ),
                );
            }
        }
        acc.finish()?;

        Ok(UserConfig {
            path,
            defaults,
            profiles,
        })
    }
}

/// Parses and schema-validates user configuration text, returning structured multi-issue
/// [`ValidationError`] diagnostics on failure.
///
/// `path` is recorded in [`UserConfig::path`] and used as the source label in diagnostics.
///
/// # Errors
///
/// Returns [`ValidationError`] carrying exact [`FieldPath`]s, [`ValidationCode`]s, and
/// [`ErrorClass`] severity (`Config` exit `4` for Phase 0/1/Stage 1 failures; `Safety` exit
/// `5` for Stage 2 autonomy deny-list violations).
pub fn parse_user_config_validated(text: &str, path: &Path) -> Result<UserConfig, ValidationError> {
    let label = path.display().to_string();
    let value = parse_jsonc_value(text, &label).map_err(|err| {
        ValidationError::single(ValidationIssue {
            source: "invalid user config".to_string(),
            path: FieldPath::root(),
            code: ValidationCode::SyntaxError,
            class: ErrorClass::Config,
            message: err.to_string(),
        })
    })?;

    let source = format!("invalid user config {label}");
    let raw =
        match deserialize_with_path::<RawUserConfigDto, _>(&value, &source, ErrorClass::Config) {
            Ok(dto) => dto,
            Err(err) => {
                if err.issues().first().is_some_and(|i| i.path.is_empty()) {
                    let _ = deserialize_with_path::<UserConfigPathProbe, _>(
                        &value,
                        &source,
                        ErrorClass::Config,
                    )?;
                }
                return Err(err);
            }
        };

    UserConfig::try_from((raw, path.to_path_buf()))
}

/// Parses and schema-validates user configuration text.
///
/// `path` is recorded in [`UserConfig::path`] and used as the label in error messages. This
/// function does not read the filesystem.
///
/// # Errors
///
/// - [`VspError::UsageOrConfig`] (exit `4`): JSONC syntax error, wrong `version`, unknown
///   key, wildcard trust key, invalid name or ID syntax, or a bare `overrides` key.
/// - [`VspError::SafetyRefusal`] (exit `5`): an override matches the autonomy deny-list.
pub fn parse_user_config(text: &str, path: &Path) -> VspResult<UserConfig> {
    parse_user_config_validated(text, path).map_err(ValidationError::into_vsp_error)
}

/// Adds each user profile to `catalog.profiles` as a [`ProfileRecipe`] and resolves its
/// extra extensions and override policy checks against the catalog.
///
/// After this call, `vsp list`, `show`, `diff`, `sync`, `export`, and `open` resolve user
/// profiles with the same code paths as catalog presets. Do not pass the changed catalog to
/// repository validation (`vsp dev validate`); use an unchanged catalog there.
///
/// # Errors
///
/// - [`VspError::UsageOrConfig`] (exit `4`): a profile name collides with a catalog preset,
///   pack, legacy alias, or `default`; `extends`, `with`, or `without` names an unknown
///   module; the module selection does not resolve; or an extra extension is superseded
///   or retired.
/// - [`VspError::SafetyRefusal`] (exit `5`): an override sets a forbidden key, an expired
///   deprecated key, or a catalog-denied autonomy rule; or an extra extension is compromised,
///   removed, has an unrecognized catalog status, or its publisher is blocked.
pub fn apply_user_config(
    catalog: &mut WorkspaceCatalog,
    config: &UserConfig,
) -> VspResult<UserOverlay> {
    let today = current_utc_iso_date();
    apply_user_config_at_date(catalog, config, &today)
}

/// Same as [`apply_user_config`], evaluating deprecated-key removal dates against an explicit
/// ISO-8601 calendar date (`YYYY-MM-DD`) for deterministic testing.
///
/// # Errors
///
/// Same as [`apply_user_config`].
pub fn apply_user_config_at_date(
    catalog: &mut WorkspaceCatalog,
    config: &UserConfig,
    today_iso: &str,
) -> VspResult<UserOverlay> {
    let label = config.path.display().to_string();
    let mut acc = ValidationAccumulator::new(format!("invalid user config {label}"));
    let mut overlay = UserOverlay::default();
    let mut recipes: Vec<ProfileRecipe> = Vec::new();

    let baseline_version = catalog
        .policy
        .as_ref()
        .map(|p| p.vscode_version.as_str())
        .or_else(|| {
            catalog
                .setting_scopes
                .as_ref()
                .map(|s| s.vscode_version.as_str())
        })
        .unwrap_or("baseline");
    let mut forbidden_keys: BTreeSet<&str> = BTreeSet::new();
    if let Some(pol) = &catalog.policy {
        forbidden_keys.extend(pol.forbidden_keys.iter().map(String::as_str));
    }
    if let Some(scopes) = &catalog.setting_scopes {
        forbidden_keys.extend(scopes.forbidden_keys.iter().map(String::as_str));
    }
    let autonomy_policy = catalog.policy.as_ref().map(|p| &p.autonomy_deny_list);

    for (name, profile) in &config.profiles {
        let profile_path = FieldPath::from_key("profiles").with_key(name);
        if name == "default"
            || catalog.profiles.contains_key(name)
            || catalog.modules.contains_key(name)
            || catalog.resolve_alias(name).is_some()
        {
            acc.push(
                profile_path.clone(),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                "name collides with a catalog preset, pack, legacy alias, or 'default'",
            );
            continue;
        }

        let overrides_path = profile_path.with_key("overrides");
        let where_ = format!("{label}: profiles.{name}.overrides");
        for flat in flatten_setting_paths(&profile.overrides) {
            if forbidden_keys.contains(flat.key.as_str()) {
                acc.push(
                    overrides_path.with_key(&flat.key),
                    ValidationCode::PolicyViolation,
                    ErrorClass::Safety,
                    format!(
                        "override key '{}' is forbidden for baseline VS Code {baseline_version}",
                        flat.key
                    ),
                );
            }
        }
        let autonomy_audit = check_autonomy_denylist_detailed_with_policy(
            &Value::Object(profile.overrides.clone()),
            &where_,
            autonomy_policy,
        );
        if !autonomy_audit.violations.is_empty() {
            let summary: Vec<String> = autonomy_audit
                .violations
                .into_iter()
                .map(|v| v.message)
                .collect();
            acc.push(
                overrides_path.clone(),
                ValidationCode::AutonomyPolicy,
                ErrorClass::Safety,
                format!(
                    "autonomy/exec-override deny-list violation: {}",
                    summary.join("; ")
                ),
            );
        }
        for warn in autonomy_audit.warnings {
            overlay.warnings.push(format!("{where_}: {}", warn.message));
        }
        let (dep_violations, dep_warnings) = check_deprecated_keys_at_date(
            &profile.overrides,
            catalog.policy.as_ref(),
            &where_,
            today_iso,
        );
        for v in dep_violations {
            let p = v
                .path
                .as_deref()
                .map_or_else(|| overrides_path.clone(), |k| overrides_path.with_key(k));
            acc.push(
                p,
                ValidationCode::PolicyViolation,
                ErrorClass::Safety,
                v.message,
            );
        }
        for w in dep_warnings {
            overlay.warnings.push(format!("{where_}: {}", w.message));
        }

        let recipe = build_recipe(catalog, profile, &profile_path, &mut acc);
        let extras = resolve_extra_extensions(catalog, profile, &profile_path, &label, &mut acc);
        if let Some(recipe) = recipe {
            overlay.profiles.insert(
                name.clone(),
                UserProfileOverlay {
                    extends: profile.extends.clone(),
                    overrides: profile.overrides.clone(),
                    extra_extensions: extras,
                },
            );
            recipes.push(recipe);
        }
    }

    acc.finish_vsp()?;

    for recipe in recipes {
        let name = recipe.name.clone();
        catalog.profiles.insert(name.clone(), recipe);
        // Resolve now so a DAG conflict is reported at load time, not during a later write.
        resolve_profile_recipe(catalog, &name, &[], &[], Some(UxPreset::Default), None).map_err(
            |err| {
                VspError::UsageOrConfig(format!(
                    "{label}: profiles.{name}: module selection does not resolve: {err}"
                ))
            },
        )?;
    }

    Ok(overlay)
}

fn current_utc_iso_date() -> String {
    let date = time::OffsetDateTime::now_utc().date();
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// Renders the commented starter configuration that `vsp init` writes.
///
/// Values in `seed` are written as active entries. All other entries are written as
/// comments so the result is valid and has no effect until the user edits it.
#[must_use]
pub fn render_starter_config(seed: &StarterSeed) -> String {
    let mut out = String::new();
    out.push_str(concat!(
        "// vsp personal configuration (schema version 1).\n",
        "//\n",
        "// Location: ${XDG_CONFIG_HOME:-~/.config}/vsp/config.jsonc (or --config <PATH>).\n",
        "// vsp reads only this file. It never reads .vsp.toml, .vsp.jsonc, or any other\n",
        "// configuration from a repository or the current directory.\n",
        "//\n",
        "// Security rules (vsp refuses a file that breaks them):\n",
        "//   - No publisher-wide trust. \"trust\", \"publishers\", and \"trustedPublishers\"\n",
        "//     keys are rejected. Add catalog-external extensions by exact ID only.\n",
        "//   - Each \"overrides\" key is a literal VS Code setting ID (it contains a dot)\n",
        "//     or a \"[language]\" block. Bare keys such as \"chat\" are rejected.\n",
        "//   - Overrides that match the autonomy deny-list are rejected.\n",
        "{\n",
        "  \"version\": 1,\n",
        "\n",
        "  // Personal defaults for named profiles and the Default user profile.\n",
        "  // Command-line flags (--ux, --ai, --no-ai, --no-rtk) take priority.\n",
        "  // Workspace targets are not changed by these defaults.\n",
        "  \"defaults\": {\n",
    ));

    let mut default_lines: Vec<(bool, String)> = Vec::new();
    match seed.ux {
        Some(ux) => default_lines.push((true, format!("\"ux\": \"{ux}\""))),
        None => default_lines.push((false, "\"ux\": \"crisp\"".to_string())),
    }
    match seed.ai {
        Some(ai) => default_lines.push((true, format!("\"ai\": \"{ai}\""))),
        None => default_lines.push((false, "\"ai\": \"full\"".to_string())),
    }
    match seed.rtk_terminal {
        Some(flag) => default_lines.push((true, format!("\"rtkTerminal\": {flag}"))),
        None => default_lines.push((false, "\"rtkTerminal\": false".to_string())),
    }
    let hints = [
        "\"crisp\" | \"retina\" | \"default\"",
        "\"full\" | \"copilot\" | \"off\"",
        "true adds the rtk-terminal pack; false skips RTK wrappers",
    ];
    let active_count = default_lines.iter().filter(|(active, _)| *active).count();
    let mut active_seen = 0usize;
    for ((active, text), hint) in default_lines.iter().zip(hints) {
        if *active {
            active_seen += 1;
            let comma = if active_seen < active_count { "," } else { "" };
            // A write to a `String` cannot fail.
            let _ = writeln!(out, "    {text}{comma} // {hint}");
        } else {
            let _ = writeln!(out, "    // {text}, // {hint}");
        }
    }
    out.push_str("  },\n\n");

    out.push_str(concat!(
        "  // Custom profiles. Use a name with `vsp sync -p <name>`, `vsp diff -p <name>`,\n",
        "  // `vsp show <name>`, or `vsp export <name>`.\n",
        "  //   extends          a catalog preset or pack (see `vsp list` and `vsp list packs`)\n",
        "  //   with / without   pack IDs to add or exclude\n",
        "  //   overrides        profile-scope settings (setting IDs and \"[language]\" blocks)\n",
        "  //   extraExtensions  exact \"publisher.name\" IDs; catalog-external IDs are\n",
        "  //                    installed as Tier 3 \"user-unlocked\" and shown by `vsp doctor`\n",
        "  \"profiles\": {\n",
    ));
    if let Some(profile) = &seed.profile {
        out.push_str(&render_profile_entry(profile));
    } else {
        out.push_str(concat!(
            "    // \"my-rust\": {\n",
            "    //   \"description\": \"Rust with my Git tools\",\n",
            "    //   \"extends\": \"rust\",\n",
            "    //   \"with\": [\"git-pro\"],\n",
            "    //   \"without\": [],\n",
            "    //   \"overrides\": {\n",
            "    //     \"editor.fontSize\": 14,\n",
            "    //     \"[rust]\": { \"editor.formatOnSave\": true }\n",
            "    //   },\n",
            "    //   \"extraExtensions\": [\"publisher.name\"]\n",
            "    // }\n",
        ));
    }
    out.push_str("  }\n}\n");
    out
}

/// Writes user configuration text to `path` with mode `0600`.
///
/// This is [`write_user_config_with_backup`] without the backup path in the result.
///
/// # Errors
///
/// See [`write_user_config_with_backup`].
pub fn write_user_config(path: &Path, content: &str, force: bool) -> VspResult<()> {
    write_user_config_with_backup(path, content, force).map(|_| ())
}

/// Writes user configuration text to `path` with mode `0600`, and returns the path of the
/// backup when an existing file was replaced.
///
/// - Without `force`, the file is created with an exclusive create (`O_CREAT | O_EXCL`).
///   The check and the creation are one operation, so a file that appears at the same
///   moment is never replaced.
/// - With `force`, an existing regular file is first copied to `<path>.bak` (mode `0600`),
///   then replaced atomically.
/// - A path beneath the XDG config home must not have a symbolic link component (for
///   example a linked `~/.config/vsp`). The final component is never a symbolic link.
///
/// # Errors
///
/// - [`VspError::SafetyRefusal`] (exit `5`): `path` exists and `force` is `false`, `path`
///   is a directory or a symbolic link, or a path component is a symbolic link.
/// - [`VspError::Operational`] (exit `1`): the file cannot be examined or written.
pub fn write_user_config_with_backup(
    path: &Path,
    content: &str,
    force: bool,
) -> VspResult<Option<PathBuf>> {
    let config_home = resolve_xdg_config_home();
    if path.starts_with(&config_home) {
        ensure_no_symlink_components(&config_home, path)?;
    }

    if force {
        check_user_config_target(path, true)?;
        let backup = backup_user_config(path)?;
        write_file_atomic(path, content.as_bytes(), 0o600, true)?;
        return Ok(backup);
    }

    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|err| {
            VspError::Operational(format!(
                "failed to create directory {}: {err}",
                dir.display()
            ))
        })?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // `create_new` never follows a symbolic link at `path`, and it fails when any entry
    // exists there.
    let mut file = options.open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            VspError::SafetyRefusal(format!(
                "refusing to overwrite existing user config {} (pass --force to replace it)",
                path.display()
            ))
        } else {
            VspError::Operational(format!(
                "failed to create user config {}: {err}",
                path.display()
            ))
        }
    })?;
    let written = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(err) = written {
        // This call created the file, so the incomplete file is removed.
        drop(file);
        let _ = fs::remove_file(path);
        return Err(VspError::Operational(format!(
            "failed to write user config {}: {err}",
            path.display()
        )));
    }
    Ok(None)
}

/// Copies an existing user configuration to `<path>.bak` (mode `0600`, atomic). Returns
/// `None` when `path` does not exist.
fn backup_user_config(path: &Path) -> VspResult<Option<PathBuf>> {
    let previous = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(VspError::Operational(format!(
                "failed to read {} for backup: {err}",
                path.display()
            )));
        }
    };
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .ok_or_else(|| {
            VspError::Operational(format!(
                "user config path has no filename: {}",
                path.display()
            ))
        })?;
    name.push(".bak");
    let backup = path.with_file_name(name);
    write_file_atomic(&backup, &previous, 0o600, true)?;
    Ok(Some(backup))
}

/// Checks that `vsp init` is allowed to write `path`. This function changes nothing.
///
/// # Errors
///
/// - [`VspError::SafetyRefusal`] (exit `5`): `path` exists and `force` is `false`, or
///   `path` is a directory or a symbolic link.
/// - [`VspError::Operational`] (exit `1`): the path cannot be examined.
pub fn check_user_config_target(path: &Path, force: bool) -> VspResult<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !force {
                return Err(VspError::SafetyRefusal(format!(
                    "refusing to overwrite existing user config {} (pass --force to replace it)",
                    path.display()
                )));
            }
            if !meta.is_file() {
                return Err(VspError::SafetyRefusal(format!(
                    "refusing to replace {}: it is not a regular file",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(VspError::Operational(format!(
            "cannot examine {}: {err}",
            path.display()
        ))),
    }
}

fn render_profile_entry(profile: &UserProfile) -> String {
    let mut fields: Vec<String> = Vec::new();
    if !profile.description.is_empty() {
        fields.push(format!(
            "\"description\": {}",
            Value::String(profile.description.clone())
        ));
    }
    if let Some(base) = &profile.extends {
        fields.push(format!("\"extends\": {}", Value::String(base.clone())));
    }
    fields.push(format!("\"with\": {}", string_array(&profile.with)));
    fields.push(format!("\"without\": {}", string_array(&profile.without)));
    fields.push(format!(
        "\"overrides\": {}",
        Value::Object(profile.overrides.clone())
    ));
    fields.push(format!(
        "\"extraExtensions\": {}",
        string_array(&profile.extra_extensions)
    ));

    let mut out = format!("    {}: {{\n", Value::String(profile.name.clone()));
    let last = fields.len().saturating_sub(1);
    for (idx, field) in fields.iter().enumerate() {
        let comma = if idx < last { "," } else { "" };
        let _ = writeln!(out, "      {field}{comma}");
    }
    out.push_str("    }\n");
    out
}

fn string_array(items: &[String]) -> String {
    Value::Array(items.iter().cloned().map(Value::String).collect()).to_string()
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_trust_key(key: &str) -> bool {
    TRUST_KEYS.contains(&normalize_key(key).as_str())
}

fn validate_config_version(version: &u64, _ctx: &()) -> garde::Result {
    if *version == USER_CONFIG_VERSION {
        Ok(())
    } else {
        Err(garde::Error::new(format!(
            "must be the integer {USER_CONFIG_VERSION}"
        )))
    }
}

fn validate_unknown_map(unknown: &BTreeMap<String, Value>, allowed: &[&str]) -> garde::Result {
    if unknown.is_empty() {
        return Ok(());
    }
    let mut messages = Vec::new();
    for key in unknown.keys().filter(|k| is_trust_key(k)) {
        messages.push(format!("{key}: {TRUST_KEY_REJECT_MSG}"));
    }
    for key in unknown.keys().filter(|k| !is_trust_key(k)) {
        messages.push(format!(
            "{key}: unknown key (allowed: {})",
            allowed.join(", ")
        ));
    }
    Err(garde::Error::new(messages.join("; ")))
}

fn validate_root_unknown_keys(unknown: &BTreeMap<String, Value>, _ctx: &()) -> garde::Result {
    validate_unknown_map(unknown, ROOT_ALLOWED_KEYS)
}

fn validate_defaults_unknown_keys(unknown: &BTreeMap<String, Value>, _ctx: &()) -> garde::Result {
    validate_unknown_map(unknown, DEFAULTS_ALLOWED_KEYS)
}

fn validate_profile_unknown_keys(unknown: &BTreeMap<String, Value>, _ctx: &()) -> garde::Result {
    validate_unknown_map(unknown, PROFILE_ALLOWED_KEYS)
}

fn collect_unknown_key_issues(
    unknown: &BTreeMap<String, Value>,
    allowed: &[&str],
    parent: &FieldPath,
    acc: &mut ValidationAccumulator,
) {
    // Check publisher-trust keys first so they always emit the canonical "exact ID only"
    // diagnostic ahead of any generic unknown-key entries.
    for key in unknown.keys().filter(|k| is_trust_key(k)) {
        acc.push(
            parent.with_key(key),
            ValidationCode::ForbiddenTrustKey,
            ErrorClass::Config,
            TRUST_KEY_REJECT_MSG,
        );
    }
    for key in unknown.keys().filter(|k| !is_trust_key(k)) {
        acc.push(
            parent.with_key(key),
            ValidationCode::UnknownField,
            ErrorClass::Config,
            format!("unknown key (allowed: {})", allowed.join(", ")),
        );
    }
}

fn parse_ux_preset(raw: &str) -> Option<UxPreset> {
    match raw {
        "crisp" => Some(UxPreset::Crisp),
        "retina" => Some(UxPreset::Retina),
        "default" => Some(UxPreset::Default),
        _ => None,
    }
}

fn parse_ai_mode(raw: &str) -> Option<AiMode> {
    match raw {
        "full" => Some(AiMode::Full),
        "copilot" => Some(AiMode::Copilot),
        "off" => Some(AiMode::Off),
        _ => None,
    }
}

fn validate_optional_ux(val: &Option<String>, _ctx: &()) -> garde::Result {
    match val.as_deref() {
        None => Ok(()),
        Some(s) if parse_ux_preset(s).is_some() => Ok(()),
        Some(_) => Err(garde::Error::new(
            "must be \"crisp\", \"retina\", or \"default\"",
        )),
    }
}

fn validate_optional_ai(val: &Option<String>, _ctx: &()) -> garde::Result {
    match val.as_deref() {
        None => Ok(()),
        Some(s) if parse_ai_mode(s).is_some() => Ok(()),
        Some(_) => Err(garde::Error::new(
            "must be \"full\", \"copilot\", or \"off\"",
        )),
    }
}

fn validate_profile_keys(
    profiles: &BTreeMap<String, RawUserProfileDto>,
    _ctx: &(),
) -> garde::Result {
    let mut errors = Vec::new();
    for name in profiles.keys() {
        if let Err(err) = UserProfileId::try_new(name) {
            errors.push(format!("{name}: {err}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(garde::Error::new(errors.join("; ")))
    }
}

fn validate_optional_pack_id(val: &Option<String>, _ctx: &()) -> garde::Result {
    match val.as_deref() {
        None => Ok(()),
        Some(s) if PackId::try_new(s).is_ok() => Ok(()),
        Some(_) => Err(garde::Error::new(
            "must be the ID of one catalog preset or pack",
        )),
    }
}

fn validate_pack_id_elem(val: &str, _ctx: &()) -> garde::Result {
    if PackId::try_new(val).is_ok() {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must contain pack IDs that match ^[a-z0-9][a-z0-9-]*$",
        ))
    }
}

fn validate_exact_extension_id_elem(val: &str, _ctx: &()) -> garde::Result {
    ExactExtensionId::try_new(val)
        .map(|_| ())
        .map_err(|err| garde::Error::new(err.message().to_string()))
}

fn validate_overrides_keys(map: &Map<String, Value>, _ctx: &()) -> garde::Result {
    let mut acc = ValidationAccumulator::new("");
    validate_override_map_into(map, &FieldPath::root(), true, &mut acc);
    match acc.finish() {
        Ok(()) => Ok(()),
        Err(err) => Err(garde::Error::new(err.to_string())),
    }
}

fn validate_override_map_into(
    map: &Map<String, Value>,
    parent: &FieldPath,
    allow_language_blocks: bool,
    acc: &mut ValidationAccumulator,
) {
    for (key, value) in map {
        let key_path = parent.with_key(key);
        let parsed = if allow_language_blocks {
            SettingOverrideKey::parse(key)
        } else {
            SettingOverrideKey::parse_dotted_only(key)
        };
        match parsed {
            Ok(SettingOverrideKey::LanguageBlock(_)) => {
                if let Value::Object(inner) = value {
                    validate_override_map_into(inner, &key_path, false, acc);
                } else {
                    acc.push(
                        key_path,
                        ValidationCode::SchemaType,
                        ErrorClass::Config,
                        "a [language] block must be an object",
                    );
                }
            }
            Ok(SettingOverrideKey::Dotted(_)) => {}
            Err(err) => acc.push_type_error(key_path, err),
        }
    }
}

fn absorb_defaults_garde_report(
    prefix: &FieldPath,
    report: garde::Report,
    acc: &mut ValidationAccumulator,
) {
    for (path, err) in report.iter() {
        let child = FieldPath::from_garde_path(path);
        if matches!(child.segments(), [PathSegment::Key(k)] if k == "unknown") {
            continue;
        }
        acc.push(
            prefix.join(&child),
            ValidationCode::ValueConstraint,
            ErrorClass::Config,
            err.message().to_string(),
        );
    }
}

fn absorb_profile_garde_report(
    prefix: &FieldPath,
    report: garde::Report,
    acc: &mut ValidationAccumulator,
) {
    for (path, err) in report.iter() {
        let raw_child = FieldPath::from_garde_path(path);
        if matches!(raw_child.segments(), [PathSegment::Key(k)] if k == "unknown" || k == "overrides")
        {
            continue;
        }
        // Normalize Rust `extra_extensions` field segment to wire key `extraExtensions` so
        // `garde` paths match `serde_path_to_error` paths identically.
        let child =
            FieldPath::from_segments(raw_child.segments().iter().cloned().map(|seg| match seg {
                PathSegment::Key(ref k) if k == "extra_extensions" => {
                    PathSegment::Key("extraExtensions".to_string())
                }
                other => other,
            }));
        let code = match child.segments().first() {
            Some(PathSegment::Key(k))
                if matches!(
                    k.as_str(),
                    "extends" | "with" | "without" | "extraExtensions"
                ) =>
            {
                ValidationCode::InvalidIdentifier
            }
            _ => ValidationCode::ValueConstraint,
        };
        acc.push(
            prefix.join(&child),
            code,
            ErrorClass::Config,
            err.message().to_string(),
        );
    }
}

fn dedup_valid_pack_ids(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if let Ok(pack) = PackId::try_new(item) {
            let s = pack.into_inner();
            if !out.iter().any(|existing| existing == &s) {
                out.push(s);
            }
        }
    }
    out
}

fn dedup_valid_exact_extensions(items: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if let Ok(exact) = ExactExtensionId::try_new(item) {
            let lc = exact.into_inner();
            if seen.insert(lc.clone()) {
                out.push(lc);
            }
        }
    }
    out
}

fn build_recipe(
    catalog: &WorkspaceCatalog,
    profile: &UserProfile,
    profile_path: &FieldPath,
    acc: &mut ValidationAccumulator,
) -> Option<ProfileRecipe> {
    let mut ok = true;
    for (list_name, ids) in [("with", &profile.with), ("without", &profile.without)] {
        for unknown in ids.iter().filter(|id| !catalog.modules.contains_key(*id)) {
            ok = false;
            acc.push(
                profile_path.with_key(list_name),
                ValidationCode::MissingRequired,
                ErrorClass::Config,
                format!("unknown pack '{unknown}' (run 'vsp list packs')"),
            );
        }
    }

    let (use_defaults, base_modules, base_excludes, base_ux, base_ws, base_prof) =
        match profile.extends.as_deref() {
            None => (
                true,
                Vec::new(),
                Vec::new(),
                UxPreset::Default,
                Map::new(),
                Map::new(),
            ),
            Some(base) => {
                if let Some(recipe) = catalog.profiles.get(base) {
                    let (ws, prof) = recipe.split_overrides();
                    (
                        recipe.use_defaults,
                        recipe.modules.clone(),
                        recipe.exclude_modules.clone(),
                        recipe.ux,
                        ws,
                        prof,
                    )
                } else if catalog.modules.contains_key(base) {
                    (
                        true,
                        vec![base.to_string()],
                        Vec::new(),
                        UxPreset::Default,
                        Map::new(),
                        Map::new(),
                    )
                } else {
                    let hint = if catalog.resolve_alias(base).is_some() {
                        " (legacy alias names are not accepted; extend the canonical preset and \
                         set defaults.ux)"
                    } else {
                        " (run 'vsp list' and 'vsp list packs')"
                    };
                    acc.push(
                        profile_path.with_key("extends"),
                        ValidationCode::MissingRequired,
                        ErrorClass::Config,
                        format!("unknown catalog preset or pack '{base}'{hint}"),
                    );
                    return None;
                }
            }
        };

    if !ok {
        return None;
    }

    let mut modules = base_modules;
    for id in &profile.with {
        if !modules.iter().any(|m| m == id) {
            modules.push(id.clone());
        }
    }
    // An explicit "with" entry has priority over an exclusion from the base preset.
    let mut exclude_modules: Vec<String> = base_excludes
        .into_iter()
        .filter(|id| !profile.with.contains(id))
        .collect();
    for id in &profile.without {
        if !exclude_modules.iter().any(|m| m == id) {
            exclude_modules.push(id.clone());
        }
    }

    let overrides = ScopedOverrides {
        workspace: base_ws,
        profile: recursive_object_multiply(&base_prof, &profile.overrides),
    };

    let description = if profile.description.is_empty() {
        match &profile.extends {
            Some(base) => format!("User profile that extends '{base}'"),
            None => "User profile".to_string(),
        }
    } else {
        profile.description.clone()
    };

    Some(ProfileRecipe {
        version: 1,
        name: profile.name.clone(),
        description,
        use_defaults,
        modules,
        exclude_modules,
        ux: base_ux,
        overrides,
    })
}

fn resolve_extra_extensions(
    catalog: &WorkspaceCatalog,
    profile: &UserProfile,
    profile_path: &FieldPath,
    label: &str,
    acc: &mut ValidationAccumulator,
) -> Vec<ExtraExtension> {
    let extra_path = profile_path.with_key("extraExtensions");
    let field = format!("profiles.{}.extraExtensions", profile.name);
    let mut out = Vec::with_capacity(profile.extra_extensions.len());
    for (idx, id) in profile.extra_extensions.iter().enumerate() {
        let item_path = extra_path.with_index(idx);
        let exact = match ExactExtensionId::try_new(id) {
            Ok(exact) => exact,
            Err(err) => {
                acc.push_type_error(item_path, err);
                continue;
            }
        };
        let normalized = exact.as_str();
        let entry = match catalog.extension_record(normalized) {
            None => ExtraExtension {
                id: normalized.to_string(),
                tier: ExtensionTrustTier::UserUnlocked,
            },
            Some(rec) => match &rec.status {
                ExtensionStatus::Active => ExtraExtension {
                    id: normalized.to_string(),
                    tier: ExtensionTrustTier::Catalog,
                },
                ExtensionStatus::Superseded | ExtensionStatus::Retired => {
                    let hint = rec
                        .replaced_by
                        .as_deref()
                        .map(|rep| format!(" (use '{rep}')"))
                        .unwrap_or_default();
                    acc.push(
                        item_path,
                        ValidationCode::PolicyViolation,
                        ErrorClass::Config,
                        format!(
                            "'{normalized}' is {} in the catalog and cannot be added{hint}",
                            rec.status.as_str()
                        ),
                    );
                    continue;
                }
                ExtensionStatus::Compromised | ExtensionStatus::Removed => {
                    acc.push(
                        item_path,
                        ValidationCode::BlockedPublisher,
                        ErrorClass::Safety,
                        format!(
                            "extension '{normalized}' has catalog status '{}' and cannot be installed",
                            rec.status.as_str()
                        ),
                    );
                    continue;
                }
            },
        };
        // A blocked publisher is never trusted, also for an ID that the catalog does not
        // list. "Allowed by exact ID" does not override the publisher block.
        if catalog.is_blocked_publisher(normalized) {
            let err = blocked_publisher_error(normalized, &format!("user config {label}: {field}"));
            acc.push(
                item_path,
                ValidationCode::BlockedPublisher,
                ErrorClass::Safety,
                err.to_string(),
            );
            continue;
        }
        out.push(entry);
    }
    out
}

/// Builds the exit `5` error for an extra extension from a blocked publisher.
fn blocked_publisher_error(ext_id: &str, context: &str) -> VspError {
    VspError::SafetyRefusal(format!(
        "{context}: extension '{ext_id}' is refused: publisher '{}' is blocked by the catalog \
         (blockedPublishers, or the publisher of a compromised or removed extension)",
        crate::model::extension_publisher(ext_id)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit_codes::ExitCode;
    use crate::schema_loader::load_embedded;

    fn parse(text: &str) -> VspResult<UserConfig> {
        parse_user_config(text, Path::new("config.jsonc"))
    }

    fn exit_of<T: std::fmt::Debug>(res: VspResult<T>) -> ExitCode {
        res.expect_err("expected an error").exit_code()
    }

    #[test]
    fn parses_defaults_and_profile() {
        let cfg = parse(
            r#"{
              // comment
              "version": 1,
              "defaults": { "ux": "retina", "ai": "off", "rtkTerminal": true },
              "profiles": { "my-rust": { "extends": "rust", "with": ["git-pro"],
                "overrides": { "editor.fontSize": 14, "[rust]": { "editor.formatOnSave": true } },
                "extraExtensions": ["Acme.Tool", "acme.tool"] } },
            }"#,
        )
        .expect("valid config");
        assert_eq!(cfg.defaults.ux, Some(UxPreset::Retina));
        assert_eq!(cfg.defaults.ai, Some(AiMode::Off));
        assert_eq!(cfg.defaults.rtk_terminal, Some(true));
        let profile = &cfg.profiles["my-rust"];
        assert_eq!(profile.extends.as_deref(), Some("rust"));
        assert_eq!(profile.extra_extensions, vec!["acme.tool".to_string()]);
    }

    #[test]
    fn rejects_version_unknown_keys_and_trust_with_exit_4() {
        assert_eq!(exit_of(parse("{}")), ExitCode::UsageOrConfig);
        assert_eq!(exit_of(parse(r#"{"version": 2}"#)), ExitCode::UsageOrConfig);
        assert_eq!(
            exit_of(parse(r#"{"version": 1, "extra": true}"#)),
            ExitCode::UsageOrConfig
        );
        for doc in [
            r#"{"version": 1, "trust": {"publishers": ["*"]}}"#,
            r#"{"version": 1, "publishers": ["acme"]}"#,
            r#"{"version": 1, "trustedPublishers": ["*"]}"#,
            r#"{"version": 1, "defaults": {"Trusted_Publishers": ["*"]}}"#,
            r#"{"version": 1, "profiles": {"p": {"trust": {"publishers": ["*"]}}}}"#,
        ] {
            let err = parse(doc).expect_err("trust key must be rejected");
            assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{doc}");
            assert!(err.to_string().contains("exact ID only"), "{err}");
        }
    }

    #[test]
    fn rejects_bare_override_keys_with_exit_4() {
        for overrides in [
            r#"{"chat": {"tools": {"autoApprove": true}}}"#,
            r#"{"claudeCode": {"claudeProcessWrapper": "/tmp/x"}}"#,
            r#"{"[rust]": {"chat": {"tools.autoApprove": true}}}"#,
            r#"{"editor.": 1}"#,
            r#"{"[rust]": 1}"#,
        ] {
            let doc =
                format!(r#"{{"version": 1, "profiles": {{"p": {{"overrides": {overrides}}}}}}}"#);
            assert_eq!(exit_of(parse(&doc)), ExitCode::UsageOrConfig, "{overrides}");
        }
    }

    #[test]
    fn rejects_denylisted_overrides_with_exit_5() {
        for overrides in [
            r#"{"chat.tools.autoApprove": true}"#,
            r#"{"chat.tools.terminal.autoApprove": true}"#,
            r#"{"chat.tools": {"autoApprove": true}}"#,
            r#"{"claudeCode.claudeProcessWrapper": "/tmp/x"}"#,
            r#"{"claudeCode.allowDangerouslySkipPermissions": "true"}"#,
            r#"{"[rust]": {"chat.tools.autoApprove": true}}"#,
            r#"{"editor.custom": {"chat": {"tools": {"autoApprove": true}}}}"#,
            r#"{"claudeCode.initialPermissionMode": "bypassPermissions"}"#,
        ] {
            let doc =
                format!(r#"{{"version": 1, "profiles": {{"p": {{"overrides": {overrides}}}}}}}"#);
            assert_eq!(exit_of(parse(&doc)), ExitCode::SafetyRefusal, "{overrides}");
        }
    }

    #[test]
    fn rejects_wildcard_and_malformed_extension_ids_with_exit_4() {
        for id in [
            "acme.*",
            "*",
            "acme",
            "acme.tool.extra",
            "acme.tool@1.0.0",
            ".tool",
        ] {
            let doc = format!(
                r#"{{"version": 1, "profiles": {{"p": {{"extraExtensions": ["{id}"]}}}}}}"#
            );
            assert_eq!(exit_of(parse(&doc)), ExitCode::UsageOrConfig, "{id}");
        }
    }

    #[test]
    fn overlay_resolves_profile_and_classifies_extensions() {
        let mut catalog = load_embedded().expect("embedded catalog");
        let cfg = parse(
            r#"{"version": 1, "profiles": {"my-rust": {"extends": "rust", "with": ["git-pro"],
                "overrides": {"editor.fontSize": 14},
                "extraExtensions": ["zz-external.sample-tool", "rust-lang.rust-analyzer"]}}}"#,
        )
        .expect("valid config");
        let overlay = apply_user_config(&mut catalog, &cfg).expect("overlay");
        assert!(overlay.is_user_profile("my-rust"));
        let extras = overlay.extras_for("my-rust");
        assert_eq!(extras[0].tier, ExtensionTrustTier::UserUnlocked);
        assert_eq!(extras[1].tier, ExtensionTrustTier::Catalog);
        let additions = overlay.bundle_additions();
        assert_eq!(
            additions["my-rust"].extensions,
            vec![
                "zz-external.sample-tool".to_string(),
                "rust-lang.rust-analyzer".to_string()
            ]
        );
        assert_eq!(
            additions["my-rust"].settings["editor.fontSize"],
            Value::from(14)
        );

        // The override is the last layer: it replaces a value and cancels a deletion.
        let mut desired = Map::new();
        desired.insert("editor.fontSize".to_string(), Value::from(11));
        let mut delete_keys = vec!["editor.fontSize".to_string(), "other.key".to_string()];
        overlay.apply_final_overrides("my-rust", &mut desired, &mut delete_keys);
        assert_eq!(desired["editor.fontSize"], Value::from(14));
        assert_eq!(delete_keys, vec!["other.key".to_string()]);
        overlay.apply_final_overrides("unknown", &mut desired, &mut delete_keys);
        assert_eq!(desired.len(), 1);

        let resolved =
            resolve_profile_recipe(&catalog, "my-rust", &[], &[], Some(UxPreset::Default), None)
                .expect("resolve user profile");
        assert!(resolved.iter().any(|m| m == "rust"));
        assert!(resolved.iter().any(|m| m == "git-pro"));
        let (_, prof) = catalog.profiles["my-rust"].split_overrides();
        assert_eq!(prof["editor.fontSize"], Value::from(14));
    }

    /// Opus R2-H1 and R2-M1: `effective_extras` checks each entry again and applies the AI
    /// mode.
    #[test]
    fn effective_extras_recheck_trust_and_apply_the_ai_mode() {
        let mut catalog = load_embedded().expect("embedded catalog");
        let cfg = parse(
            r#"{"version": 1, "profiles": {"p": {"extends": "rust", "extraExtensions": [
                "zz-external.sample-tool", "anthropic.claude-code", "github.copilot-chat",
                "rust-lang.rust-analyzer"]}}}"#,
        )
        .expect("valid config");
        let overlay = apply_user_config(&mut catalog, &cfg).expect("overlay");
        let ids = |ai: Option<AiMode>| -> Vec<String> {
            overlay
                .effective_extras(&catalog, "p", ai)
                .expect("extras")
                .into_iter()
                .map(|extra| extra.id)
                .collect()
        };

        let all = [
            "zz-external.sample-tool",
            "anthropic.claude-code",
            "github.copilot-chat",
            "rust-lang.rust-analyzer",
        ];
        assert_eq!(ids(None), all);
        assert_eq!(ids(Some(AiMode::Full)), all);
        assert_eq!(
            ids(Some(AiMode::Copilot)),
            [
                "zz-external.sample-tool",
                "github.copilot-chat",
                "rust-lang.rust-analyzer"
            ]
        );
        assert_eq!(
            ids(Some(AiMode::Off)),
            ["zz-external.sample-tool", "rust-lang.rust-analyzer"]
        );
        assert!(overlay
            .effective_extras(&catalog, "unknown", None)
            .expect("no extras")
            .is_empty());

        // A publisher that the catalog blocks after the overlay was built is refused.
        let mut blocked = catalog.clone();
        blocked.blocked_publishers.insert("zz-external".to_string());
        let err = overlay
            .effective_extras(&blocked, "p", None)
            .expect_err("blocked publisher");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
        assert!(err
            .to_string()
            .contains("publisher 'zz-external' is blocked"));

        // A trust tier that no longer matches the catalog is refused: a `catalog` extra
        // must still be active, and a `user-unlocked` extra must still be catalog-external.
        let mut retired = catalog.clone();
        retired
            .extensions
            .extensions
            .get_mut("rust-lang.rust-analyzer")
            .expect("record")
            .status = ExtensionStatus::Compromised;
        retired.blocked_publishers.clear();
        let err = overlay
            .effective_extras(&retired, "p", None)
            .expect_err("status changed");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);

        let mut now_known = catalog.clone();
        let record = now_known.extensions.extensions["rust-lang.rust-analyzer"].clone();
        now_known
            .extensions
            .extensions
            .insert("zz-external.sample-tool".to_string(), record);
        let err = overlay
            .effective_extras(&now_known, "p", None)
            .expect_err("tier changed");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal);
    }

    /// Opus R2-H1: the config-load check refuses an extra from a blocked publisher.
    #[test]
    fn overlay_rejects_extras_from_blocked_publishers() {
        let catalog = load_embedded().expect("embedded catalog");
        for (id, publisher) in [
            ("jscearcy.rust-doc-viewer-v2", "jscearcy"),
            ("JSCearcy.Other", "jscearcy"),
            ("pmd.some-other-tool", "pmd"),
        ] {
            let cfg = parse(&format!(
                r#"{{"version": 1, "profiles": {{"p": {{"extraExtensions": ["{id}"]}}}}}}"#
            ))
            .expect("the syntax is valid");
            let err = apply_user_config(&mut catalog.clone(), &cfg).expect_err("blocked");
            assert_eq!(err.exit_code(), ExitCode::SafetyRefusal, "{id}");
            assert!(
                err.to_string()
                    .contains(&format!("publisher '{publisher}' is blocked")),
                "{err}"
            );
        }
    }

    #[test]
    fn overlay_rejects_collisions_unknown_modules_and_bad_extension_status() {
        let catalog = load_embedded().expect("embedded catalog");

        // Reserved profile name `"default"` is rejected early in Stage 1 (`UserProfileId`)
        // AND still guarded in `apply_user_config` if a `UserConfig` is built directly.
        let default_parse_err =
            parse(r#"{"version": 1, "profiles": {"default": {}}}"#).expect_err("reserved default");
        assert_eq!(default_parse_err.exit_code(), ExitCode::UsageOrConfig);
        assert!(default_parse_err.to_string().contains("collides"));

        let mut direct_default = UserConfig {
            path: PathBuf::from("config.jsonc"),
            defaults: UserDefaults::default(),
            profiles: BTreeMap::new(),
        };
        direct_default.profiles.insert(
            "default".to_string(),
            UserProfile {
                name: "default".to_string(),
                ..Default::default()
            },
        );
        let direct_err =
            apply_user_config(&mut catalog.clone(), &direct_default).expect_err("direct default");
        assert_eq!(direct_err.exit_code(), ExitCode::UsageOrConfig);
        assert!(direct_err.to_string().contains("collides"));

        for (doc, expected) in [
            (
                r#"{"version": 1, "profiles": {"rust": {}}}"#,
                ExitCode::UsageOrConfig,
            ),
            (
                r#"{"version": 1, "profiles": {"p": {"extends": "no-such-preset"}}}"#,
                ExitCode::UsageOrConfig,
            ),
            (
                r#"{"version": 1, "profiles": {"p": {"with": ["no-such-pack"]}}}"#,
                ExitCode::UsageOrConfig,
            ),
            (
                r#"{"version": 1, "profiles": {"p": {"extends": "rust-profile-crisp"}}}"#,
                ExitCode::UsageOrConfig,
            ),
        ] {
            let cfg = parse(doc).expect("schema-valid config");
            let mut cat = catalog.clone();
            assert_eq!(
                exit_of(apply_user_config(&mut cat, &cfg)),
                expected,
                "{doc}"
            );
        }

        let blocked: Vec<String> = catalog
            .extensions
            .extensions
            .iter()
            .filter(|(id, rec)| {
                matches!(
                    rec.status,
                    ExtensionStatus::Compromised | ExtensionStatus::Removed
                ) && ExactExtensionId::try_new(id.as_str()).is_ok()
            })
            .map(|(id, _)| id.clone())
            .collect();
        assert!(
            !blocked.is_empty(),
            "catalog must list a compromised or removed extension"
        );
        for id in blocked {
            let doc = format!(
                r#"{{"version": 1, "profiles": {{"p": {{"extraExtensions": ["{id}"]}}}}}}"#
            );
            let cfg = parse(&doc).expect("schema-valid config");
            let mut cat = catalog.clone();
            assert_eq!(
                exit_of(apply_user_config(&mut cat, &cfg)),
                ExitCode::SafetyRefusal,
                "{id}"
            );
        }
    }

    #[test]
    fn starter_config_is_valid_with_and_without_seed() {
        let plain = render_starter_config(&StarterSeed::default());
        let cfg = parse(&plain).expect("plain starter parses");
        assert!(cfg.profiles.is_empty());
        assert_eq!(cfg.defaults, UserDefaults::default());

        let mut overrides = Map::new();
        overrides.insert("editor.fontSize".to_string(), Value::from(13));
        let seeded = render_starter_config(&StarterSeed {
            ux: Some(UxPreset::Retina),
            ai: Some(AiMode::Copilot),
            rtk_terminal: None,
            profile: Some(UserProfile {
                name: "my-rust".to_string(),
                description: "Mine \"quoted\"".to_string(),
                extends: Some("rust".to_string()),
                with: vec!["git-pro".to_string()],
                without: Vec::new(),
                overrides,
                extra_extensions: Vec::new(),
            }),
        });
        let cfg = parse(&seeded).expect("seeded starter parses");
        assert_eq!(cfg.defaults.ux, Some(UxPreset::Retina));
        assert_eq!(cfg.defaults.ai, Some(AiMode::Copilot));
        assert_eq!(cfg.profiles["my-rust"].with, vec!["git-pro".to_string()]);
        assert_eq!(cfg.profiles["my-rust"].description, "Mine \"quoted\"");
    }
}
