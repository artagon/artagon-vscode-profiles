//! Consolidated v2.2 schema loader supporting both build-time embedded snapshots
//! and explicit external catalog directories.
//!
//! Loads the consolidated layout through two-phase strict wire DTO parsing
//! (`serde_path_to_error` -> `Raw*Dto` with `#[serde(deny_unknown_fields)]` -> `garde::Validate`
//! + `TryFrom` via [`ValidationAccumulator`]):
//! - `catalog/extensions.jsonc` ([`RawExtensionsFile`])
//! - `catalog/policy.jsonc` ([`RawPolicyFile`])
//! - `vsp.lock.json` ([`RawLockfileDto`] -> discriminated [`LockEntry`])
//! - `presets.jsonc` ([`RawPresetsFile`])
//! - `packs/*.jsonc` and `packs/rtk-terminal/{rtk-terminal.jsonc,scripts/...}` ([`RawPackFile`])
//!
//! Both [`load_embedded`] and [`load_from_dir`] execute the exact same strict
//! parser and validator ([`load_from_snapshot`]) and map into the [`crate::model`] domain
//! structs while preserving exit-code precedence (`Safety(5) > Config(4) > Operational(1)`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::{serde_as, skip_serializing_none, DefaultOnNull};

use crate::exit_codes::{VspError, VspResult};
use crate::jsonc::{parse_jsonc_bytes, parse_strict_json_bytes_typed};
use crate::model::{
    DefaultsManifest, DetectSpec, ExtensionCatalog, ExtensionPin, ExtensionPinsManifest,
    ExtensionRecord, ExtensionStatus, JsonValueType, KeybindingEntry, ModuleDefinition,
    ModuleExtensions, ModuleKind, ModuleManifest, ModuleSettingsRefs, PinVsixUrl, PinsLoadState,
    ProfileRecipe, PublishersManifest, RawDetectSpecDto, ScopedOverrides, SettingScopeSpec,
    SettingScopesManifest, TypedJsonValue, UxPreset, WorkspaceCatalog,
};
use crate::resolver::{recursive_object_multiply, sha256_hex, to_canonical_json_string};
use crate::settings::RuntimeSettings;
use crate::types::{
    ExtensionId, HostPlatform, MarketplaceVsixUrl, PackId, PublisherId, Rfc3339Timestamp,
    SafeRelPath, SemverVersion, Sha256Hex, TargetPlatform,
};
use crate::validation::{ErrorClass, FieldPath, ValidationAccumulator, ValidationCode};
use crate::vsix::{ManifestFacts, SignatureStatus};

mod embedded_snapshot {
    include!(concat!(env!("OUT_DIR"), "/embedded_snapshot.rs"));
}

/// Supported consolidated schema format version (`v2.2.0` layout).
pub const SCHEMA_VERSION: u32 = 2;

/// Virtual root label stored on [`WorkspaceCatalog::root`] when loaded from the
/// embedded compile-time snapshot.
pub const EMBEDDED_ROOT_LABEL: &str = "<embedded>";

/// Required top-level manifest paths inside every v2.2 snapshot.
const REQUIRED_SNAPSHOT_FILES: &[&str] = &[
    "catalog/extensions.jsonc",
    "catalog/policy.jsonc",
    "presets.jsonc",
    "vsp.lock.json",
];

/// Repository-relative path to the checked-in VS Code + locked extension settings inventory.
pub const SETTINGS_INVENTORY_REL_PATH: &str = "catalog/settings-inventory.json";

/// Supported schema format version for `catalog/settings-inventory.json`.
pub const SETTINGS_INVENTORY_SCHEMA_VERSION: u32 = 1;

fn deserialize_optional_json_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// Compact schema metadata for a single VS Code core or extension setting key captured into
/// `catalog/settings-inventory.json`.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct InventorySettingEntry {
    /// Declared default JSON value, when statically extractable from the manifest or bundle.
    #[serde(default, deserialize_with = "deserialize_optional_json_value")]
    pub default: Option<Value>,
    /// Declared allowed literal enum values, when specified by the schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#enum: Option<Vec<Value>>,
    /// Declared VS Code configuration scope (`application`, `machine`, `application-machine`,
    /// `window`, `resource`, `language-overridable`, or `machine-overridable`).
    pub scope: Option<String>,
    /// Provenance label (`"core"`, `"builtin:<ext>"`, or `"extension:<id>"`).
    pub source: Option<String>,
    /// Declared JSON Schema type (`"boolean"`, `"string"`, `"number"`, `"integer"`, `"array"`,
    /// `"object"`, or comma-joined multi-type).
    pub r#type: Option<String>,
}

/// Strict wire DTO for a covered extension manifest entry in `catalog/settings-inventory.json`.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawInventoryExtensionDto {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keybinding_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keybindings: Vec<InventoryKeybindingEntry>,
    manifest_sha256: String,
    settings: BTreeMap<String, InventorySettingEntry>,
    source: String,
    tier: u8,
    version: String,
}

/// Covered extension manifest entry inside [`SettingsInventoryManifest::extensions`].
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct InventoryExtensionRecord {
    /// Command identifiers bound in `contributes.keybindings` for Group 8 conflict analysis.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keybinding_commands: Vec<String>,
    /// Full keybinding entries declared in `contributes.keybindings` (key, mac, linux, win, when)
    /// for Group 8 keybinding conflict detection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keybindings: Vec<InventoryKeybindingEntry>,
    /// Lowercase 64-hex SHA-256 digest of the raw `package.json` manifest bytes.
    pub manifest_sha256: Sha256Hex,
    /// Setting keys declared by `contributes.configuration` in the manifest.
    pub settings: BTreeMap<String, InventorySettingEntry>,
    /// Acquisition provenance (`"vsix-cache"`, `"installed-extension"`, or `"marketplace-manifest"`).
    pub source: String,
    /// Lock tier recorded in `vsp.lock.json` (`1`, `2`, or `3`).
    pub tier: u8,
    /// Exact extension version from `package.json` (must match `vsp.lock.json` for Tiers 1–2).
    pub version: String,
}

/// Explicit coverage gap record for a locked extension whose manifest was not captured into
/// `catalog/settings-inventory.json`.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UncoveredExtensionRecord {
    /// Exact locked version from `vsp.lock.json`, when pinned (Tiers 1–2).
    pub locked_version: Option<String>,
    /// Machine-readable reason the manifest could not be captured locally.
    pub reason: String,
    /// Lock tier recorded in `vsp.lock.json` (`1`, `2`, or `3`).
    pub tier: u8,
}

/// Baseline default keybinding record captured from the VS Code app bundle for Group 8
/// keybinding conflict analysis.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct InventoryKeybindingEntry {
    /// Command identifier (for example `"editor.action.revealDefinition"`).
    pub command: String,
    /// Default keybinding chord, when declared.
    pub key: Option<String>,
    /// Linux keybinding chord, when declared.
    #[serde(default)]
    pub linux: Option<String>,
    /// macOS keybinding chord, when declared.
    pub mac: Option<String>,
    /// Provenance label (`"core"`, `"builtin:<ext>"`, or `"extension:<id>"`).
    pub source: String,
    /// Optional VS Code `when` context expression.
    pub when: Option<String>,
    /// Windows keybinding chord, when declared.
    #[serde(default)]
    pub win: Option<String>,
}

/// Strict wire DTO parsed from `catalog/settings-inventory.json` prior to validating domain
/// newtypes (`SemverVersion`, `Sha256Hex`) and recomputing `contentSha256`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawSettingsInventoryDto {
    version: u32,
    baseline_version: String,
    #[serde(default)]
    baseline_commit: Option<String>,
    platform: String,
    source: String,
    content_sha256: String,
    #[serde(default)]
    builtin_languages: Vec<String>,
    #[serde(default)]
    default_keybindings: Vec<InventoryKeybindingEntry>,
    core_settings: BTreeMap<String, InventorySettingEntry>,
    extensions: BTreeMap<String, RawInventoryExtensionDto>,
    #[serde(default)]
    uncovered_extensions: BTreeMap<String, UncoveredExtensionRecord>,
}

/// Checked-in primary-source settings inventory (`catalog/settings-inventory.json`) built
/// from the baseline VS Code app bundle and locked extension manifests.
///
/// Self-verifies offline via [`Self::content_sha256`] in both embedded and `--catalog` loaders
/// so tampered inventory payloads fail closed immediately.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SettingsInventoryManifest {
    /// Inventory schema format version (always [`SETTINGS_INVENTORY_SCHEMA_VERSION`] = `1`).
    pub version: u32,
    /// Target VS Code baseline semantic version this inventory was built from (e.g. `"1.151.0"`).
    pub baseline_version: SemverVersion,
    /// Optional VS Code commit SHA recorded from the app bundle `product.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_commit: Option<String>,
    /// Host platform on which the inventory was captured (for example `"darwin-arm64"`).
    pub platform: String,
    /// Provenance summary of the primary sources used to construct this inventory.
    pub source: String,
    /// Lowercase 64-hex SHA-256 digest of the canonical payload (all fields except `contentSha256`).
    pub content_sha256: Sha256Hex,
    /// Sorted built-in language identifiers declared by the baseline VS Code app bundle.
    #[serde(default)]
    pub builtin_languages: Vec<String>,
    /// Baseline default keybindings captured from VS Code core and built-in extensions.
    #[serde(default)]
    pub default_keybindings: Vec<InventoryKeybindingEntry>,
    /// Setting keys declared by VS Code core workbench and built-in extensions.
    pub core_settings: BTreeMap<String, InventorySettingEntry>,
    /// Covered extension manifests keyed by lowercase extension ID (`publisher.name`).
    pub extensions: BTreeMap<String, InventoryExtensionRecord>,
    /// Locked/catalog extensions not captured into [`Self::extensions`] (explicit disclosure).
    #[serde(default)]
    pub uncovered_extensions: BTreeMap<String, UncoveredExtensionRecord>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsInventoryDigestPayload<'a> {
    version: u32,
    baseline_version: &'a SemverVersion,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_commit: Option<&'a str>,
    platform: &'a str,
    source: &'a str,
    builtin_languages: &'a [String],
    default_keybindings: &'a [InventoryKeybindingEntry],
    core_settings: &'a BTreeMap<String, InventorySettingEntry>,
    extensions: &'a BTreeMap<String, InventoryExtensionRecord>,
    uncovered_extensions: &'a BTreeMap<String, UncoveredExtensionRecord>,
}

impl SettingsInventoryManifest {
    /// Computes the canonical lowercase 64-hex SHA-256 integrity digest over all fields except
    /// [`Self::content_sha256`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError::Operational`] if canonical JSON serialization fails.
    pub fn compute_content_sha256(&self) -> VspResult<Sha256Hex> {
        let payload = SettingsInventoryDigestPayload {
            version: self.version,
            baseline_version: &self.baseline_version,
            baseline_commit: self.baseline_commit.as_deref(),
            platform: &self.platform,
            source: &self.source,
            builtin_languages: &self.builtin_languages,
            default_keybindings: &self.default_keybindings,
            core_settings: &self.core_settings,
            extensions: &self.extensions,
            uncovered_extensions: &self.uncovered_extensions,
        };
        let json = to_canonical_json_string(&payload)?;
        let digest = sha256_hex(json.as_bytes());
        Sha256Hex::try_new(digest).map_err(Into::into)
    }

    /// Recomputes and updates [`Self::content_sha256`] in place.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::Operational`] if canonical JSON serialization fails.
    pub fn seal_content_sha256(&mut self) -> VspResult<()> {
        self.content_sha256 = self.compute_content_sha256()?;
        Ok(())
    }

    /// Returns `true` when [`Self::content_sha256`] matches the recomputed canonical payload digest.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::Operational`] if canonical JSON serialization fails.
    pub fn verify_digest(&self) -> VspResult<bool> {
        Ok(self.compute_content_sha256()? == self.content_sha256)
    }

    /// Returns `true` if `key` is declared by either baseline VS Code ([`Self::core_settings`])
    /// or any covered extension manifest in [`Self::extensions`].
    #[must_use]
    pub fn declares_setting(&self, key: &str) -> bool {
        self.core_settings.contains_key(key)
            || self
                .extensions
                .values()
                .any(|ext| ext.settings.contains_key(key))
    }

    /// Looks up the [`InventorySettingEntry`] for `key` across baseline VS Code and covered
    /// extension manifests.
    #[must_use]
    pub fn lookup_setting(&self, key: &str) -> Option<&InventorySettingEntry> {
        if let Some(entry) = self.core_settings.get(key) {
            return Some(entry);
        }
        self.extensions
            .values()
            .find_map(|ext| ext.settings.get(key))
    }

    /// Returns `true` when every lowercase extension ID in `pack_extension_ids` has a covered
    /// manifest in [`Self::extensions`].
    #[must_use]
    pub fn is_pack_coverage_complete(&self, pack_extension_ids: &BTreeSet<String>) -> bool {
        pack_extension_ids
            .iter()
            .all(|id| self.extensions.contains_key(id))
    }
}

/// Strictly parses and verifies a `catalog/settings-inventory.json` payload offline.
///
/// Rejects malformed JSON, unknown fields, unsupported schema versions, empty platform/source
/// bindings, and tampered `contentSha256` digests.
///
/// # Errors
///
/// Returns [`VspError::Operational`] (exit `1`) if JSON parsing fails or `contentSha256`
/// does not match the recomputed payload digest, or [`VspError::UsageOrConfig`] (exit `4`)
/// on schema version or metadata validation errors.
pub fn parse_settings_inventory_bytes(
    bytes: &[u8],
    source_label: &str,
) -> VspResult<SettingsInventoryManifest> {
    let raw: RawSettingsInventoryDto =
        parse_strict_json_bytes_typed(bytes, source_label, ErrorClass::Config)?;
    if raw.version != SETTINGS_INVENTORY_SCHEMA_VERSION {
        return Err(VspError::UsageOrConfig(format!(
            "{source_label}: unsupported settings inventory schema version {} (expected {SETTINGS_INVENTORY_SCHEMA_VERSION})",
            raw.version
        )));
    }
    if raw.platform.trim().is_empty() {
        return Err(VspError::UsageOrConfig(format!(
            "{source_label}: platform must not be empty"
        )));
    }
    if raw.source.trim().is_empty() {
        return Err(VspError::UsageOrConfig(format!(
            "{source_label}: source must not be empty"
        )));
    }
    let baseline_version = SemverVersion::parse(&raw.baseline_version).map_err(|err| {
        VspError::UsageOrConfig(format!(
            "{source_label}: invalid baselineVersion '{}': {err}",
            raw.baseline_version
        ))
    })?;
    let content_sha256 = Sha256Hex::try_new(raw.content_sha256).map_err(|err| {
        VspError::Operational(format!("{source_label}: invalid contentSha256: {err}"))
    })?;

    let mut extensions = BTreeMap::new();
    for (ext_id, ext_dto) in raw.extensions {
        let manifest_sha256 = Sha256Hex::try_new(ext_dto.manifest_sha256).map_err(|err| {
            VspError::Operational(format!(
                "{source_label}: invalid manifestSha256 for '{ext_id}': {err}"
            ))
        })?;
        extensions.insert(
            ext_id,
            InventoryExtensionRecord {
                keybinding_commands: ext_dto.keybinding_commands,
                keybindings: ext_dto.keybindings,
                manifest_sha256,
                settings: ext_dto.settings,
                source: ext_dto.source,
                tier: ext_dto.tier,
                version: ext_dto.version,
            },
        );
    }

    let manifest = SettingsInventoryManifest {
        version: raw.version,
        baseline_version,
        baseline_commit: raw.baseline_commit,
        platform: raw.platform,
        source: raw.source,
        content_sha256,
        builtin_languages: raw.builtin_languages,
        default_keybindings: raw.default_keybindings,
        core_settings: raw.core_settings,
        extensions,
        uncovered_extensions: raw.uncovered_extensions,
    };

    let expected = manifest.compute_content_sha256()?;
    if expected != manifest.content_sha256 {
        return Err(VspError::Operational(format!(
            "{source_label}: contentSha256 integrity check failed (recorded={}, computed={expected}); file appears tampered or hand-edited — regenerate with `vsp --catalog . dev inventory --write`",
            manifest.content_sha256
        )));
    }
    Ok(manifest)
}

/// Declarative settings and extension keys retired when switching to a mutually exclusive pack.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PackRetireOnSwitch {
    /// Setting keys owned by rival pack(s) to retire when this pack is activated.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub settings: Vec<String>,
    /// Extension IDs owned by rival pack(s) to retire when this pack is activated.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub extensions: Vec<String>,
}

impl PackRetireOnSwitch {
    /// Returns `true` when neither settings nor extensions are declared for retirement.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.extensions.is_empty()
    }
}

/// Metadata for a deprecated VS Code setting key declared in `catalog/policy.jsonc`.
///
/// Shipped packs and presets may never set a deprecated key at any time. User overrides
/// emit a deprecation warning on or before `remove_after` and fail validation after it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DeprecatedKeySpec {
    /// ISO-8601 calendar date (`YYYY-MM-DD`) after which the deprecated key has no effect.
    #[garde(length(min = 10, max = 10))]
    pub remove_after: String,
    /// Human-readable deprecation rationale shown in diagnostics.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub reason: String,
}

/// Nested-safe autonomy and execution-override deny-list configuration from `catalog/policy.jsonc`.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AutonomyDenyListPolicy {
    /// Regex-subset patterns matched against flat keys and joined nested dot-paths.
    ///
    /// Supports `^`, `$`, `.`, `*`, `+`, `?`, and backslash-escaped literals; unsupported
    /// metacharacters (`|`, `[...]`, `(...)`, `{...}`) fail closed during schema and policy
    /// validation.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub patterns: Vec<String>,
    /// Execution-override keys denied anywhere regardless of value or nesting.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub presence_keys: Vec<String>,
    /// Execution-override key prefixes denied anywhere regardless of value or nesting.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub presence_key_prefixes: Vec<String>,
    /// Boolean keys denied when evaluated to `true` (typed or string `"true"`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_true_keys: Vec<String>,
    /// Boolean keys denied when evaluated to `false` (typed or string `"false"`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_false_keys: Vec<String>,
    /// Key-to-forbidden-string-values mappings checked case-insensitively.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_values: BTreeMap<String, Vec<String>>,
    /// Keys that must equal one of the declared allowed string values (case-insensitive)
    /// whenever present.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub require_values: BTreeMap<String, Vec<String>>,
    /// Keys denied whenever set to a non-empty array, non-empty object, or non-empty string.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_non_empty_keys: Vec<String>,
    /// Numeric keys denied whenever set to a value strictly greater than `0`.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_positive_number_keys: Vec<String>,
    /// Object keys whose named fields are denied when set to specified string values
    /// (case-insensitive, covering both nested objects and flattened dot-paths).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_object_fields: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    /// Substrings forbidden anywhere inside string setting values (case-insensitive).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub deny_value_substrings: Vec<String>,
    /// Advisory key-to-string-value rules emitted as warnings during migration releases
    /// without failing non-strict validation (for example `blockDetectedFileWrites: "never"`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub warn_values: BTreeMap<String, Vec<String>>,
    /// Audit-only keys reported as advisory notices when present without failing policy
    /// (for example `chat.useHooks`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub audit_keys: Vec<String>,
}

/// Strict Phase 1 wire DTO for an entry inside `catalog/policy.jsonc`'s
/// `defaultProfileExpectations`.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawDefaultProfileExpectationDto {
    /// Raw expected JSON value validated against `value_type` into [`TypedJsonValue`].
    #[garde(skip)]
    pub expected: Value,
    /// Declared JSON value type (`string`, `boolean`, `integer`, `number`, `object`, `array`).
    #[serde(rename = "type")]
    #[garde(skip)]
    pub value_type: JsonValueType,
    /// Optional security rationale shown in audit diagnostics.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub reason: String,
}

/// Expected APPLICATION-scoped security setting audited in VS Code's Default profile.
///
/// Pairs the expected value directly with its [`JsonValueType`] via [`TypedJsonValue`] so
/// type/value mismatches are unrepresentable by construction.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultProfileExpectation {
    /// Strictly typed expected JSON value (type and value match by construction).
    pub expected: TypedJsonValue,
    /// Security rationale shown in audit diagnostics.
    pub reason: String,
}

impl DefaultProfileExpectation {
    /// Returns the [`JsonValueType`] implied by [`Self::expected`].
    #[must_use]
    pub const fn value_type(&self) -> JsonValueType {
        self.expected.value_type()
    }
}

/// UX symmetry policy block inside `catalog/policy.jsonc`.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UxPolicy {
    /// Exact symmetric managed UX setting keys shared by `crisp` and `retina`.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(length(min = 1))]
    pub managed_keys: Vec<String>,
}

/// Evidence strength backing an experimental or preview setting in `catalog/policy.jsonc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ExperimentalEvidence {
    /// Performance or behavioral benefit published by the upstream vendor (for example Microsoft).
    MeasuredByVendor,
    /// Benefit and fallback behavior empirically measured locally against the declared baseline.
    MeasuredLocally,
    /// Anecdotal or qualitative benefit without reproducible benchmark measurements.
    Anecdotal,
}

impl ExperimentalEvidence {
    /// Returns the canonical camelCase string label for this evidence grade.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MeasuredByVendor => "measuredByVendor",
            Self::MeasuredLocally => "measuredLocally",
            Self::Anecdotal => "anecdotal",
        }
    }
}

/// Experimental or preview setting registered in `catalog/policy.jsonc`'s `experimentalSettings`.
///
/// Every register entry MUST be re-verified whenever `catalog/policy.jsonc`'s `vscodeVersion`
/// baseline advances; `vsp dev validate` fails closed on stale entries.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExperimentalSettingEntry {
    /// Pack identifiers that carry this experimental or preview setting.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(length(min = 1))]
    pub packs: Vec<String>,
    /// Upstream stability status (`"experimental"` or `"preview"`).
    #[garde(length(min = 1))]
    pub status: String,
    /// Evidence grade supporting retention of this experimental setting.
    #[garde(skip)]
    pub evidence: ExperimentalEvidence,
    /// VS Code baseline version (`MAJOR.MINOR.PATCH`) on which this entry was last re-checked.
    #[garde(length(min = 1))]
    pub baseline_checked: String,
    /// Concise rationale explaining why the setting is carried and how it behaves.
    #[garde(length(min = 1))]
    pub rationale: String,
}

/// Strict Phase 1 wire DTO for `catalog/policy.jsonc` (Draft 2020-12 JSON Schema enabled).
#[serde_as]
#[derive(Debug, Clone, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawPolicyFile {
    /// Schema format version (must be `2`).
    #[garde(custom(validate_schema_version))]
    pub version: u32,
    /// Target VS Code baseline version string (validated into [`SemverVersion`] in Phase 2).
    #[garde(length(min = 1))]
    pub vscode_version: String,
    /// Deprecated or removed VS Code setting keys forbidden across all packs and profiles.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub forbidden_keys: Vec<String>,
    /// Deprecated VS Code setting keys carrying an explicit removal date (`YYYY-MM-DD`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub deprecated_keys: BTreeMap<String, DeprecatedKeySpec>,
    /// Nested-safe autonomy and execution-override deny-list rules.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub autonomy_deny_list: AutonomyDenyListPolicy,
    /// Raw Default-profile expectations validated into [`DefaultProfileExpectation`].
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub default_profile_expectations: BTreeMap<String, RawDefaultProfileExpectationDto>,
    /// UX managed key policy.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub ux: UxPolicy,
    /// Privileged extension IDs guaranteed Tier 1 hash-locking.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub tier1_privileged: Vec<String>,
    /// Register of experimental and preview settings carried by packs, checked against
    /// [`Self::vscode_version`] during `vsp dev validate`.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub experimental_settings: BTreeMap<String, ExperimentalSettingEntry>,
    /// Authoritative VS Code setting scope and schema rules.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub scopes: BTreeMap<String, SettingScopeSpec>,
}

/// Validated `catalog/policy.jsonc` manifest.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyManifest {
    /// Schema format version (always [`SCHEMA_VERSION`]).
    pub version: u32,
    /// Validated non-empty target VS Code baseline semantic version.
    pub vscode_version: SemverVersion,
    /// Deprecated or removed VS Code setting keys forbidden across all packs and profiles.
    pub forbidden_keys: Vec<String>,
    /// Deprecated VS Code setting keys carrying an explicit removal date (`YYYY-MM-DD`).
    pub deprecated_keys: BTreeMap<String, DeprecatedKeySpec>,
    /// Nested-safe autonomy and execution-override deny-list rules.
    pub autonomy_deny_list: AutonomyDenyListPolicy,
    /// Expected Default-profile security settings (`telemetry.telemetryLevel`, etc.).
    pub default_profile_expectations: BTreeMap<String, DefaultProfileExpectation>,
    /// UX managed key policy.
    pub ux: UxPolicy,
    /// Privileged extension IDs guaranteed Tier 1 hash-locking.
    pub tier1_privileged: Vec<String>,
    /// Register of experimental and preview settings carried by packs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub experimental_settings: BTreeMap<String, ExperimentalSettingEntry>,
    /// Authoritative VS Code setting scope and schema rules.
    pub scopes: BTreeMap<String, SettingScopeSpec>,
}

/// Verification state of an individual [`LockEntry`] inside `vsp.lock.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LockEntryStatus {
    /// SHA-256 VSIX digest and Marketplace URL have been verified and recorded.
    Verified,
    /// Entry is structurally locked to its tier and awaiting online `vsp dev pins --refresh`.
    PendingRefresh,
}

/// Strict Phase 1 wire DTO for a per-platform VSIX digest object inside `vsp.lock.json`.
///
/// Field declaration order (`sha256`, `vsixUrl`) matches canonical `vsp.lock.json` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawLockTargetDigestDto {
    /// Expected lowercase 64-hex SHA-256 digest of the VSIX package.
    #[garde(skip)]
    pub sha256: String,
    /// Official Visual Studio Marketplace HTTPS VSIX download URL (validated in Phase 2 as exit `5`).
    #[garde(skip)]
    pub vsix_url: String,
}

/// Validated per-platform or universal VSIX digest entry inside a verified Tier 1 [`LockEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockTargetDigest {
    /// Validated lowercase 64-hex SHA-256 digest of the VSIX package.
    pub sha256: Sha256Hex,
    /// Validated official Visual Studio Marketplace HTTPS VSIX download URL.
    pub vsix_url: MarketplaceVsixUrl,
}

impl From<&LockTargetDigest> for RawLockTargetDigestDto {
    fn from(digest: &LockTargetDigest) -> Self {
        Self {
            sha256: digest.sha256.as_str().to_string(),
            vsix_url: digest.vsix_url.as_str().to_string(),
        }
    }
}

/// Strict Phase 1 wire DTO for a single extension lock record in `vsp.lock.json`.
///
/// Field declaration order (`manifestFacts`, `sha256`, `signatureStatus`, `status`, `targets`,
/// `tier`, `universal`, `verifiedAt`, `version`, `vsixUrl`) is strictly alphabetical to guarantee
/// byte-for-byte canonical `vsp.lock.json` round-trips via [`From<&LockEntry>`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawLockEntryDto {
    /// Recorded security-relevant VSIX manifest facts for bump-time admission comparison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub manifest_facts: Option<ManifestFacts>,
    /// Universal VSIX lowercase 64-hex SHA-256 digest (Tier 1 verified universal entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub sha256: Option<String>,
    /// Recorded registry VSIX signature verification outcome (`verified`, `failed`, `unverified`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub signature_status: Option<SignatureStatus>,
    /// Verification state (`verified` vs `pending_refresh`) for Tiers 1 and 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub status: Option<LockEntryStatus>,
    /// Per-platform VSIX digests keyed by platform target (`universal`, `darwin-arm64`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub targets: Option<BTreeMap<String, RawLockTargetDigestDto>>,
    /// Security lock tier (`1` = hash-locked, `2` = version-locked, `3` = unlocked declarative).
    #[garde(range(min = 1, max = 3))]
    pub tier: u8,
    /// Whether the extension distributes a platform-independent universal VSIX.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub universal: Option<bool>,
    /// RFC 3339 verification timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub verified_at: Option<String>,
    /// Locked extension version string (strict semver when verified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub version: Option<String>,
    /// Official Marketplace HTTPS VSIX download URL (Tier 1 verified universal entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub vsix_url: Option<String>,
}

/// Strict Phase 1 wire DTO for `vsp.lock.json` (Draft 2020-12 JSON Schema enabled).
///
/// Field declaration order (`extensions`, `note`, `pinRequired`, `platforms`, `version`) matches
/// the canonical sorted-key layout of `vsp.lock.json` byte-for-byte.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawLockfileDto {
    /// Explicit tier entries covering all active extensions in `catalog/extensions.jsonc`.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub extensions: BTreeMap<String, RawLockEntryDto>,
    /// Optional human-readable documentation note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub note: Option<String>,
    /// Whether unpinned installs must fail closed.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub pin_required: bool,
    /// Supported target platform labels.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub platforms: Vec<String>,
    /// Schema format version (must be [`SCHEMA_VERSION`]).
    #[garde(custom(validate_schema_version))]
    pub version: u32,
}

/// Validated Tier 1 hash-locked extension state inside [`LockEntry::Tier1`].
///
/// Enforces Astra A16 by construction:
/// - [`Self::VerifiedUniversal`] carries a single universal [`LockTargetDigest`] and never
///   per-host targets.
/// - [`Self::VerifiedPlatform`] carries a non-empty map keyed by [`HostPlatform`] (which
///   excludes `"universal"` by construction) and never a flat top-level digest.
/// - [`Self::PendingRefresh`] carries no digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier1Lock {
    /// Verified universal VSIX hash lock (`universal: true` or omitted).
    VerifiedUniversal {
        /// Validated strict semver version.
        version: SemverVersion,
        /// Verified SHA-256 digest and official Marketplace HTTPS VSIX URL.
        digest: LockTargetDigest,
        /// Optional validated RFC 3339 verification timestamp.
        verified_at: Option<Rfc3339Timestamp>,
        /// Preserves `"targets": { "universal": ... }` on wire for lossless byte-identical round-trip.
        include_universal_target: bool,
        /// Preserves explicit `"universal": true` vs omitted on wire.
        explicit_universal: bool,
        /// Optional security-relevant manifest facts recorded at pin refresh time.
        manifest_facts: Option<Box<ManifestFacts>>,
        /// Optional registry signature verification status recorded at pin refresh time.
        signature_status: Option<SignatureStatus>,
    },
    /// Verified platform-specific native VSIX hash locks (`universal: false`).
    VerifiedPlatform {
        /// Validated strict semver version.
        version: SemverVersion,
        /// Optional validated RFC 3339 verification timestamp.
        verified_at: Option<Rfc3339Timestamp>,
        /// Non-empty per-host digests (keyed by [`HostPlatform`], excluding `"universal"`).
        targets: BTreeMap<HostPlatform, LockTargetDigest>,
        /// Optional security-relevant manifest facts recorded at pin refresh time.
        manifest_facts: Option<Box<ManifestFacts>>,
        /// Optional registry signature verification status recorded at pin refresh time.
        signature_status: Option<SignatureStatus>,
    },
    /// Tier 1 entry structurally locked and awaiting online `vsp dev pins --refresh`.
    PendingRefresh {
        /// Declared universality flag (`Some(true)`, `Some(false)`, or `None`).
        universal: Option<bool>,
        /// Preserves an explicit empty `"targets": {}` block on wire if present.
        include_empty_targets: bool,
    },
}

/// Validated Tier 2 version-locked extension state inside [`LockEntry::Tier2`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier2Lock {
    /// Verified strict semver version lock.
    Verified {
        /// Declared universality flag (`Some(true)`, `Some(false)`, or `None`).
        universal: Option<bool>,
        /// Validated strict semver version.
        version: SemverVersion,
        /// Optional validated RFC 3339 verification timestamp.
        verified_at: Option<Rfc3339Timestamp>,
    },
    /// Tier 2 entry awaiting online `vsp dev pins --refresh`.
    PendingRefresh {
        /// Declared universality flag (`Some(true)`, `Some(false)`, or `None`).
        universal: Option<bool>,
    },
}

/// Discriminated extension lock record in `vsp.lock.json` (Tiers 1, 2, or 3).
///
/// Illegal tier/field combinations (including Astra A16 platform-only flat-digest mixing and
/// `"universal"` targets under `universal: false`) are unrepresentable by construction.
/// Tier 0 (`compromised` and `removed`) extensions remain exclusively in
/// `catalog/extensions.jsonc` for unconditional Step 0 uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockEntry {
    /// Tier 1: SHA-256 hash-locked extension.
    Tier1(Tier1Lock),
    /// Tier 2: semver version-locked executable extension.
    Tier2(Tier2Lock),
    /// Tier 3: unlocked declarative theme, grammar, or keymap extension.
    Tier3,
}

impl LockEntry {
    /// Returns the numeric security lock tier (`1`, `2`, or `3`).
    #[must_use]
    pub const fn tier(&self) -> u8 {
        match self {
            Self::Tier1(_) => 1,
            Self::Tier2(_) => 2,
            Self::Tier3 => 3,
        }
    }

    /// Returns the verification status (`Some(Verified)` or `Some(PendingRefresh)`) for
    /// Tiers 1 and 2, or `None` for Tier 3.
    #[must_use]
    pub const fn status(&self) -> Option<LockEntryStatus> {
        match self {
            Self::Tier1(
                Tier1Lock::VerifiedUniversal { .. } | Tier1Lock::VerifiedPlatform { .. },
            )
            | Self::Tier2(Tier2Lock::Verified { .. }) => Some(LockEntryStatus::Verified),
            Self::Tier1(Tier1Lock::PendingRefresh { .. })
            | Self::Tier2(Tier2Lock::PendingRefresh { .. }) => {
                Some(LockEntryStatus::PendingRefresh)
            }
            Self::Tier3 => None,
        }
    }

    /// Returns the locked [`SemverVersion`] when this entry is a verified Tier 1 or Tier 2 lock.
    #[must_use]
    pub const fn version(&self) -> Option<&SemverVersion> {
        match self {
            Self::Tier1(
                Tier1Lock::VerifiedUniversal { version, .. }
                | Tier1Lock::VerifiedPlatform { version, .. },
            )
            | Self::Tier2(Tier2Lock::Verified { version, .. }) => Some(version),
            Self::Tier1(Tier1Lock::PendingRefresh { .. })
            | Self::Tier2(Tier2Lock::PendingRefresh { .. })
            | Self::Tier3 => None,
        }
    }

    /// Returns the verification [`Rfc3339Timestamp`] when present on a verified Tier 1 or Tier 2 entry.
    #[must_use]
    pub const fn verified_at(&self) -> Option<Rfc3339Timestamp> {
        match self {
            Self::Tier1(
                Tier1Lock::VerifiedUniversal { verified_at, .. }
                | Tier1Lock::VerifiedPlatform { verified_at, .. },
            )
            | Self::Tier2(Tier2Lock::Verified { verified_at, .. }) => *verified_at,
            Self::Tier1(Tier1Lock::PendingRefresh { .. })
            | Self::Tier2(Tier2Lock::PendingRefresh { .. })
            | Self::Tier3 => None,
        }
    }

    /// Returns the declared `universal` flag when applicable.
    #[must_use]
    pub const fn universal(&self) -> Option<bool> {
        match self {
            Self::Tier1(Tier1Lock::VerifiedUniversal { .. }) => Some(true),
            Self::Tier1(Tier1Lock::VerifiedPlatform { .. }) => Some(false),
            Self::Tier1(Tier1Lock::PendingRefresh { universal, .. })
            | Self::Tier2(
                Tier2Lock::Verified { universal, .. } | Tier2Lock::PendingRefresh { universal, .. },
            ) => *universal,
            Self::Tier3 => None,
        }
    }

    /// Returns the recorded [`ManifestFacts`] when present on a verified Tier 1 lock entry.
    #[must_use]
    pub fn manifest_facts(&self) -> Option<&ManifestFacts> {
        match self {
            Self::Tier1(
                Tier1Lock::VerifiedUniversal { manifest_facts, .. }
                | Tier1Lock::VerifiedPlatform { manifest_facts, .. },
            ) => manifest_facts.as_deref(),
            Self::Tier1(Tier1Lock::PendingRefresh { .. }) | Self::Tier2(_) | Self::Tier3 => None,
        }
    }

    /// Returns the recorded [`SignatureStatus`] when present on a verified Tier 1 lock entry.
    #[must_use]
    pub const fn signature_status(&self) -> Option<SignatureStatus> {
        match self {
            Self::Tier1(
                Tier1Lock::VerifiedUniversal {
                    signature_status, ..
                }
                | Tier1Lock::VerifiedPlatform {
                    signature_status, ..
                },
            ) => *signature_status,
            Self::Tier1(Tier1Lock::PendingRefresh { .. }) | Self::Tier2(_) | Self::Tier3 => None,
        }
    }

    /// Resolves the verified Tier 1 [`LockTargetDigest`] for `host_platform`.
    ///
    /// Enforces Astra A16: [`Tier1Lock::VerifiedPlatform`] resolves strictly by concrete
    /// [`HostPlatform`] and returns `None` when `host_platform` is [`TargetPlatform::Universal`]
    /// or not listed in `targets`.
    #[must_use]
    pub fn host_digest(&self, host_platform: TargetPlatform) -> Option<&LockTargetDigest> {
        match self {
            Self::Tier1(Tier1Lock::VerifiedUniversal { digest, .. }) => Some(digest),
            Self::Tier1(Tier1Lock::VerifiedPlatform { targets, .. }) => {
                HostPlatform::try_from(host_platform)
                    .ok()
                    .and_then(|hp| targets.get(&hp))
            }
            _ => None,
        }
    }
}

impl From<&LockEntry> for RawLockEntryDto {
    fn from(entry: &LockEntry) -> Self {
        match entry {
            LockEntry::Tier1(Tier1Lock::VerifiedUniversal {
                version,
                digest,
                verified_at,
                include_universal_target,
                explicit_universal,
                manifest_facts,
                signature_status,
            }) => {
                let targets = include_universal_target.then(|| {
                    BTreeMap::from([(
                        "universal".to_string(),
                        RawLockTargetDigestDto::from(digest),
                    )])
                });
                Self {
                    manifest_facts: manifest_facts.as_deref().cloned(),
                    sha256: Some(digest.sha256.as_str().to_string()),
                    signature_status: *signature_status,
                    status: Some(LockEntryStatus::Verified),
                    targets,
                    tier: 1,
                    universal: explicit_universal.then_some(true),
                    verified_at: verified_at.map(|ts| ts.to_rfc3339_utc_secs()),
                    version: Some(version.as_str().to_string()),
                    vsix_url: Some(digest.vsix_url.as_str().to_string()),
                }
            }
            LockEntry::Tier1(Tier1Lock::VerifiedPlatform {
                version,
                verified_at,
                targets,
                manifest_facts,
                signature_status,
            }) => {
                let raw_targets = targets
                    .iter()
                    .map(|(plat, digest)| {
                        (
                            plat.as_str().to_string(),
                            RawLockTargetDigestDto::from(digest),
                        )
                    })
                    .collect();
                Self {
                    manifest_facts: manifest_facts.as_deref().cloned(),
                    sha256: None,
                    signature_status: *signature_status,
                    status: Some(LockEntryStatus::Verified),
                    targets: Some(raw_targets),
                    tier: 1,
                    universal: Some(false),
                    verified_at: verified_at.map(|ts| ts.to_rfc3339_utc_secs()),
                    version: Some(version.as_str().to_string()),
                    vsix_url: None,
                }
            }
            LockEntry::Tier1(Tier1Lock::PendingRefresh {
                universal,
                include_empty_targets,
            }) => Self {
                manifest_facts: None,
                sha256: None,
                signature_status: None,
                status: Some(LockEntryStatus::PendingRefresh),
                targets: include_empty_targets.then(BTreeMap::new),
                tier: 1,
                universal: *universal,
                verified_at: None,
                version: None,
                vsix_url: None,
            },
            LockEntry::Tier2(Tier2Lock::Verified {
                universal,
                version,
                verified_at,
            }) => Self {
                manifest_facts: None,
                sha256: None,
                signature_status: None,
                status: Some(LockEntryStatus::Verified),
                targets: None,
                tier: 2,
                universal: *universal,
                verified_at: verified_at.map(|ts| ts.to_rfc3339_utc_secs()),
                version: Some(version.as_str().to_string()),
                vsix_url: None,
            },
            LockEntry::Tier2(Tier2Lock::PendingRefresh { universal }) => Self {
                manifest_facts: None,
                sha256: None,
                signature_status: None,
                status: Some(LockEntryStatus::PendingRefresh),
                targets: None,
                tier: 2,
                universal: *universal,
                verified_at: None,
                version: None,
                vsix_url: None,
            },
            LockEntry::Tier3 => Self {
                manifest_facts: None,
                sha256: None,
                signature_status: None,
                status: None,
                targets: None,
                tier: 3,
                universal: None,
                verified_at: None,
                version: None,
                vsix_url: None,
            },
        }
    }
}

impl Serialize for LockEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        RawLockEntryDto::from(self).serialize(serializer)
    }
}

/// Validated 4-tier per-platform VSIX lockfile (`vsp.lock.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockfileManifest {
    /// Schema format version (always [`SCHEMA_VERSION`]).
    pub version: u32,
    /// Optional human-readable documentation note.
    pub note: Option<String>,
    /// Whether unpinned installs must fail closed.
    pub pin_required: bool,
    /// Supported target platform labels in exact declared order.
    pub platforms: Vec<TargetPlatform>,
    /// Explicit discriminated tier entries covering all active extensions.
    pub extensions: BTreeMap<String, LockEntry>,
}

impl From<&LockfileManifest> for RawLockfileDto {
    fn from(manifest: &LockfileManifest) -> Self {
        Self {
            extensions: manifest
                .extensions
                .iter()
                .map(|(k, v)| (k.clone(), RawLockEntryDto::from(v)))
                .collect(),
            note: manifest.note.clone(),
            pin_required: manifest.pin_required,
            platforms: manifest
                .platforms
                .iter()
                .map(|p| p.as_str().to_string())
                .collect(),
            version: manifest.version,
        }
    }
}

impl Serialize for LockfileManifest {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        RawLockfileDto::from(self).serialize(serializer)
    }
}

/// Legacy `<flavor>-{crisp,retina}` alias target declared in `presets.jsonc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LegacyAliasEntry {
    /// Target canonical preset name.
    #[garde(length(min = 1))]
    pub preset: String,
    /// Associated legacy UX preset hint.
    #[garde(skip)]
    pub ux: UxPreset,
}

/// Discriminated origin of a [`ResolvedPreset`] returned by [`resolve_preset_or_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetResolutionSource {
    /// Resolved directly from a canonical entry in `presets.jsonc`.
    Canonical,
    /// Resolved via a legacy `<flavor>-{crisp,retina}` alias in `presets.jsonc`.
    LegacyAlias {
        /// Original legacy alias name (for example `"ai-profile-crisp"`).
        alias: String,
        /// Associated legacy UX preset hint.
        ux_hint: UxPreset,
    },
    /// Synthesized implicitly as `general + <toolchain>` from a toolchain pack ID.
    ImplicitToolchain,
}

/// Result of resolving a preset name, legacy alias, or implicit toolchain preset.
#[derive(Debug, Clone)]
pub struct ResolvedPreset {
    /// Resolved canonical or synthesized [`ProfileRecipe`].
    pub recipe: ProfileRecipe,
    /// Discriminated resolution origin (canonical, legacy alias, or implicit toolchain).
    pub source: PresetResolutionSource,
}

impl ResolvedPreset {
    /// Returns `true` when synthesized implicitly as `general + <toolchain>` from a toolchain pack.
    #[must_use]
    pub const fn is_implicit_toolchain(&self) -> bool {
        matches!(self.source, PresetResolutionSource::ImplicitToolchain)
    }

    /// Returns the UX preset implied by a legacy alias, or `None` otherwise.
    #[must_use]
    pub const fn ux_hint(&self) -> Option<UxPreset> {
        match self.source {
            PresetResolutionSource::LegacyAlias { ux_hint, .. } => Some(ux_hint),
            PresetResolutionSource::Canonical | PresetResolutionSource::ImplicitToolchain => None,
        }
    }

    /// Returns the original legacy alias name when resolved via `legacyAliases`.
    #[must_use]
    pub fn alias_source(&self) -> Option<&str> {
        match &self.source {
            PresetResolutionSource::LegacyAlias { alias, .. } => Some(alias.as_str()),
            PresetResolutionSource::Canonical | PresetResolutionSource::ImplicitToolchain => None,
        }
    }
}

/// Complete validated v2.2 schema bundle together with its mapped [`WorkspaceCatalog`].
#[derive(Debug, Clone)]
pub struct LoadedSchema {
    /// Domain catalog mapped 1-to-1 into existing [`crate::model`] structs.
    pub catalog: WorkspaceCatalog,
    /// Authoritative extension group display/install order from `catalog/extensions.jsonc`.
    pub group_order: Vec<String>,
    /// Blocked publishers subtracted when deriving allowed publishers.
    pub blocked_publishers: Vec<String>,
    /// Parsed unified security and scope policy from `catalog/policy.jsonc`.
    pub policy: PolicyManifest,
    /// Parsed 4-tier per-platform VSIX lockfile from `vsp.lock.json`.
    pub lockfile: LockfileManifest,
    /// All declared legacy aliases from `presets.jsonc`.
    pub legacy_aliases: BTreeMap<String, LegacyAliasEntry>,
    /// Declarative `retireOnSwitch` rules indexed by pack ID.
    pub retire_on_switch: BTreeMap<String, PackRetireOnSwitch>,
    /// Raw embedded/loaded script bytes indexed by `pack_id -> relative_path` (e.g. `rtk-terminal`).
    pub pack_scripts: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
}

/// Strict Phase 1 wire DTO for `catalog/extensions.jsonc` (Draft 2020-12 JSON Schema enabled).
#[serde_as]
#[derive(Debug, Clone, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawExtensionsFile {
    /// Schema format version (must be `2`).
    #[garde(custom(validate_schema_version))]
    pub version: u32,
    /// Default capabilities and UX preset.
    #[garde(dive)]
    pub defaults: DefaultsManifest,
    /// Authoritative extension group ordering (must be non-empty).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(length(min = 1))]
    pub group_order: Vec<String>,
    /// Lowercase publisher IDs permanently excluded from the allowlist.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub blocked_publishers: Vec<String>,
    /// Extension lifecycle registry keyed by lowercase extension ID.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub extensions: BTreeMap<String, ExtensionRecord>,
}

/// Strict Phase 1 wire DTO for the `keybindings` block inside a `packs/*.jsonc` manifest.
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawPackKeybindings {
    /// Profile-layer keybinding entries (`null` or omitted defaults to empty).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub profile: Vec<KeybindingEntry>,
}

/// Strict Phase 1 wire DTO for the `settings` block inside a `packs/*.jsonc` manifest.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawPackSettings {
    /// Optional workspace settings fragment (`null` or omitted when absent).
    #[serde(default)]
    #[garde(skip)]
    pub workspace: Option<Map<String, Value>>,
    /// Optional profile settings fragment (`null` or omitted when absent).
    #[serde(default)]
    #[garde(skip)]
    pub profile: Option<Map<String, Value>>,
}

/// Strict Phase 1 wire DTO for `packs/<id>.jsonc` or `packs/<id>/<id>.jsonc`
/// (Draft 2020-12 JSON Schema enabled).
#[serde_as]
#[derive(Debug, Clone, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawPackFile {
    /// Schema format version (must be `2`).
    #[garde(custom(validate_schema_version))]
    pub version: u32,
    /// Pack identifier matching the filename stem (validated into [`PackId`] in Phase 2).
    #[garde(length(min = 1))]
    pub id: String,
    /// Pack category (`capability`, `toolchain`, or `ux`).
    #[garde(skip)]
    pub kind: ModuleKind,
    /// Human-readable pack summary.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub description: String,
    /// Hard transitive dependency pack IDs.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub requires: Vec<String>,
    /// Conditional companion pack IDs.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub default_with: Vec<String>,
    /// Symmetric mutually exclusive pack IDs.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub conflicts: Vec<String>,
    /// Workspace, profile, and unwanted extensions contributed by this pack.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub extensions: ModuleExtensions,
    /// Inline workspace and profile settings objects (`null` accepted via `DefaultOnNull`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub settings: RawPackSettings,
    /// Optional profile-layer keybindings declared by this pack (Rust-only per D4).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub keybindings: RawPackKeybindings,
    /// Optional inline VS Code `tasks.json` object (`null` or omitted when absent).
    #[serde(default)]
    #[garde(skip)]
    pub tasks: Option<Map<String, Value>>,
    /// Optional data-driven workspace detection specification (`null` or omitted when absent).
    #[serde(default)]
    #[garde(skip)]
    pub detect: Option<RawDetectSpecDto>,
    /// Settings and extensions retired when switching to this mutually exclusive pack.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub retire_on_switch: PackRetireOnSwitch,
    /// Settings intentionally pinned at their upstream manifest default value, mapped to a
    /// non-empty human-readable reason (accepted by the inventory redundancy check).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub pinned_by_intent: BTreeMap<String, String>,
    /// Relative paths to bundled script assets (validated into [`SafeRelPath`] as exit `5` in Phase 2).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub scripts: Vec<String>,
}

/// Strict Phase 1 wire DTO for a single preset entry inside `presets.jsonc`.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawPresetEntry {
    /// Human-readable preset summary.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub description: String,
    /// Optional parent preset name inherited via `extends`.
    #[serde(default)]
    #[garde(skip)]
    pub extends: Option<String>,
    /// Whether default capabilities are prepended.
    #[serde(default)]
    #[garde(skip)]
    pub use_defaults: Option<bool>,
    /// Packs added by this preset.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub packs: Vec<String>,
    /// Packs excluded by this preset.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub exclude_packs: Vec<String>,
    /// Optional UX preset (`crisp`, `retina`, or `default`).
    #[serde(default)]
    #[garde(skip)]
    pub ux: Option<UxPreset>,
    /// Scoped (`{workspace, profile}`) or flat setting overrides.
    #[serde(default)]
    #[garde(skip)]
    pub overrides: Value,
}

/// Strict Phase 1 wire DTO for `presets.jsonc` (Draft 2020-12 JSON Schema enabled).
#[serde_as]
#[derive(Debug, Clone, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RawPresetsFile {
    /// Schema format version (must be `2`).
    #[garde(custom(validate_schema_version))]
    pub version: u32,
    /// Canonical presets keyed by preset ID.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub presets: BTreeMap<String, RawPresetEntry>,
    /// Legacy `<flavor>-{crisp,retina}` aliases mapping to canonical presets.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub legacy_aliases: BTreeMap<String, LegacyAliasEntry>,
}

fn validate_schema_version(actual: &u32, _ctx: &()) -> garde::Result {
    if *actual == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(garde::Error::new(format!(
            "unsupported schema version {actual} (expected {SCHEMA_VERSION})"
        )))
    }
}

/// Returns the compile-time embedded v2.2 snapshot entries in deterministic `LC_ALL=C` order.
#[must_use]
pub fn embedded_snapshot_files() -> &'static [(&'static str, &'static [u8])] {
    embedded_snapshot::EMBEDDED_SNAPSHOT_FILES
}

/// Returns all embedded RTK shell script assets (`packs/rtk-terminal/scripts/...`)
/// in deterministic `LC_ALL=C` order.
#[must_use]
pub fn embedded_rtk_scripts() -> Vec<(&'static str, &'static [u8])> {
    embedded_snapshot_files()
        .iter()
        .copied()
        .filter(|(path, _)| path.starts_with("packs/rtk-terminal/scripts/"))
        .collect()
}

/// Returns `true` when `dir` contains the complete consolidated v2.2 layout
/// (`catalog/extensions.jsonc`, `catalog/policy.jsonc`, `presets.jsonc`,
/// `vsp.lock.json`, and `packs/`).
#[must_use]
pub fn is_valid_v2_root(dir: &Path) -> bool {
    REQUIRED_SNAPSHOT_FILES
        .iter()
        .all(|rel| dir.join(rel).is_file())
        && dir.join("packs").is_dir()
}

/// Derives the `LC_ALL=C`-sorted publisher allowlist dynamically as
/// `{ ext.publisher | ext.status == Active } \ blocked_publishers`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if any active extension belongs to a
/// publisher listed in `blocked_publishers`.
pub fn derive_allowed_publishers(
    extensions: &ExtensionCatalog,
    blocked_publishers: &[String],
) -> VspResult<PublishersManifest> {
    let blocked: BTreeSet<String> = blocked_publishers
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();

    let mut allowed: BTreeSet<String> = BTreeSet::new();
    for (ext_id, rec) in &extensions.extensions {
        if rec.status == ExtensionStatus::Active {
            let pub_lc = rec.publisher.to_ascii_lowercase();
            if blocked.contains(&pub_lc) {
                return Err(VspError::SafetyRefusal(format!(
                    "active extension '{ext_id}' belongs to blocked publisher '{pub_lc}'"
                )));
            }
            allowed.insert(pub_lc);
        }
    }

    Ok(PublishersManifest {
        version: 1,
        publishers: allowed.into_iter().collect(),
    })
}

/// Parses strict JSON bytes into a Phase 1 [`RawLockfileDto`] with exact
/// `serde_path_to_error` paths.
///
/// # Errors
///
/// - [`VspError::Operational`] (exit `1`): invalid UTF-8 or strict JSON syntax error.
/// - [`VspError::UsageOrConfig`] (exit `4`): unknown field, missing required field, or wrong type.
pub fn parse_raw_lockfile_bytes(bytes: &[u8], label: &str) -> VspResult<RawLockfileDto> {
    parse_strict_json_bytes_typed(bytes, label, ErrorClass::Config)
}

/// Converts a single [`RawLockEntryDto`] into a validated discriminated [`LockEntry`],
/// appending any structural (`exit 4`) or URL-security (`exit 5`) issues into `acc`.
pub fn convert_raw_lock_entry(
    ext_id: &str,
    raw: RawLockEntryDto,
    entry_path: &FieldPath,
    acc: &mut ValidationAccumulator,
) -> Option<LockEntry> {
    let before = acc.len();
    match raw.tier {
        1 => convert_raw_tier1_entry(ext_id, raw, entry_path, acc, before),
        2 => convert_raw_tier2_entry(ext_id, raw, entry_path, acc, before),
        3 => convert_raw_tier3_entry(ext_id, raw, entry_path, acc, before),
        other => {
            acc.push(
                entry_path.with_key("tier"),
                ValidationCode::ValueConstraint,
                ErrorClass::Config,
                format!(
                    "invalid tier {other} for '{ext_id}' (must be 1, 2, or 3; Tier 0 lives in catalog/extensions.jsonc)"
                ),
            );
            None
        }
    }
}

fn convert_raw_tier1_entry(
    ext_id: &str,
    raw: RawLockEntryDto,
    entry_path: &FieldPath,
    acc: &mut ValidationAccumulator,
    before: usize,
) -> Option<LockEntry> {
    let has_universal_digest = raw.sha256.is_some() || raw.vsix_url.is_some();
    let targets_present = raw.targets.is_some();
    let targets_map = raw.targets.unwrap_or_default();
    let has_targets = !targets_map.is_empty();
    let has_digest = has_universal_digest || has_targets;

    if raw.universal == Some(false) && has_universal_digest {
        acc.push(
            entry_path.clone(),
            ValidationCode::CrossFieldConflict,
            ErrorClass::Config,
            format!(
                "platform-only Tier 1 pin '{ext_id}' (universal: false) must not declare top-level sha256 or vsixUrl; use per-platform targets"
            ),
        );
    }

    if raw.status == Some(LockEntryStatus::PendingRefresh) && !has_digest {
        if raw.version.is_some() {
            acc.push(
                entry_path.with_key("version"),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                format!("pending_refresh Tier 1 pin '{ext_id}' must not declare a locked version"),
            );
        }
        return (acc.len() == before).then_some(LockEntry::Tier1(Tier1Lock::PendingRefresh {
            universal: raw.universal,
            include_empty_targets: targets_present,
        }));
    }

    if raw.status != Some(LockEntryStatus::Verified) && !has_digest {
        acc.push(
            entry_path.with_key("status"),
            ValidationCode::MissingRequired,
            ErrorClass::Config,
            format!("Tier 1 pin '{ext_id}' must specify status 'verified' or 'pending_refresh'"),
        );
        return None;
    }

    if raw.status == Some(LockEntryStatus::PendingRefresh) && has_digest {
        acc.push(
            entry_path.with_key("status"),
            ValidationCode::CrossFieldConflict,
            ErrorClass::Config,
            format!("pending_refresh Tier 1 pin '{ext_id}' must not carry digest fields"),
        );
    }

    let ver_raw = raw.version.as_deref().unwrap_or("");
    let version = match SemverVersion::parse(ver_raw) {
        Ok(v) => Some(v),
        Err(_) => {
            acc.push(
                entry_path.with_key("version"),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!("verified Tier 1 pin '{ext_id}' has invalid semver version '{ver_raw}'"),
            );
            None
        }
    };

    let verified_at = match raw.verified_at.as_deref() {
        None => None,
        Some(ts) => match Rfc3339Timestamp::parse(ts) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                acc.push_type_error(entry_path.with_key("verifiedAt"), err);
                None
            }
        },
    };

    let targets_path = entry_path.with_key("targets");
    let mut validated_targets: BTreeMap<String, LockTargetDigest> = BTreeMap::new();
    let mut universal_target_sha: Option<Sha256Hex> = None;
    let mut universal_target_url: Option<MarketplaceVsixUrl> = None;
    for (platform, target) in &targets_map {
        let plat_path = targets_path.with_key(platform);
        let sha_res = Sha256Hex::try_new(&target.sha256);
        if sha_res.is_err() {
            acc.push(
                plat_path.with_key("sha256"),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!("target '{platform}' for '{ext_id}' has invalid sha256"),
            );
        }
        let url_res = MarketplaceVsixUrl::parse(&target.vsix_url);
        if let Err(err) = &url_res {
            acc.push(
                plat_path.with_key("vsixUrl"),
                ValidationCode::UnsafeUrl,
                ErrorClass::Safety,
                format!(
                    "target '{platform}' for '{ext_id}' has invalid Marketplace vsixUrl: {err}"
                ),
            );
        }
        if platform == "universal" {
            if let Ok(ref sha) = sha_res {
                universal_target_sha = Some(sha.clone());
            }
            if let Ok(ref url) = url_res {
                universal_target_url = Some(url.clone());
            }
        }
        if let (Ok(sha256), Ok(vsix_url)) = (sha_res, url_res) {
            validated_targets.insert(platform.clone(), LockTargetDigest { sha256, vsix_url });
        }
    }

    if raw.universal == Some(false) {
        if targets_map.is_empty() {
            acc.push(
                targets_path.clone(),
                ValidationCode::MissingRequired,
                ErrorClass::Config,
                format!("verified platform-only Tier 1 pin '{ext_id}' has no per-platform targets"),
            );
        }
        if targets_map.contains_key("universal") {
            acc.push(
                targets_path.with_key("universal"),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                format!(
                    "platform-only Tier 1 pin '{ext_id}' (universal: false) must not declare a 'universal' target"
                ),
            );
        }
        let mut host_targets: BTreeMap<HostPlatform, LockTargetDigest> = BTreeMap::new();
        for (platform, digest) in validated_targets {
            if platform == "universal" {
                continue;
            }
            match HostPlatform::parse(&platform) {
                Ok(hp) => {
                    host_targets.insert(hp, digest);
                }
                Err(err) => {
                    acc.push_type_error(targets_path.with_key(&platform), err);
                }
            }
        }
        return if acc.len() == before {
            Some(LockEntry::Tier1(Tier1Lock::VerifiedPlatform {
                version: version?,
                verified_at,
                targets: host_targets,
                manifest_facts: raw.manifest_facts.map(Box::new),
                signature_status: raw.signature_status,
            }))
        } else {
            None
        };
    }

    // Universal Tier 1 record (`universal: true` or omitted).
    let sha_raw = raw.sha256.as_deref().unwrap_or("");
    let url_raw = raw.vsix_url.as_deref().unwrap_or("");
    let sha_res = Sha256Hex::try_new(sha_raw);
    if sha_res.is_err() {
        acc.push(
            entry_path.with_key("sha256"),
            ValidationCode::InvalidFormat,
            ErrorClass::Config,
            format!("verified Tier 1 pin '{ext_id}' has invalid sha256 '{sha_raw}'"),
        );
    }
    let url_res = MarketplaceVsixUrl::parse(url_raw);
    if let Err(err) = &url_res {
        acc.push(
            entry_path.with_key("vsixUrl"),
            ValidationCode::UnsafeUrl,
            ErrorClass::Safety,
            format!("verified Tier 1 pin '{ext_id}' has invalid Marketplace vsixUrl: {err}"),
        );
    }
    for platform in targets_map.keys() {
        if platform != "universal" {
            acc.push(
                targets_path.with_key(platform),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                format!(
                    "universal Tier 1 pin '{ext_id}' must not declare non-universal target '{platform}'"
                ),
            );
        }
    }
    let include_universal_target = targets_map.contains_key("universal");
    if include_universal_target {
        let universal_path = targets_path.with_key("universal");
        if let (Ok(top_sha), Some(target_sha)) = (&sha_res, &universal_target_sha) {
            if target_sha != top_sha {
                acc.push(
                    universal_path.with_key("sha256"),
                    ValidationCode::CrossFieldConflict,
                    ErrorClass::Config,
                    format!(
                        "universal Tier 1 pin '{ext_id}' targets.universal.sha256 must match top-level sha256"
                    ),
                );
            }
        }
        if let (Ok(top_url), Some(target_url)) = (&url_res, &universal_target_url) {
            if target_url != top_url {
                acc.push(
                    universal_path.with_key("vsixUrl"),
                    ValidationCode::CrossFieldConflict,
                    ErrorClass::Config,
                    format!(
                        "universal Tier 1 pin '{ext_id}' targets.universal.vsixUrl must match top-level vsixUrl"
                    ),
                );
            }
        }
    }

    if acc.len() == before {
        let digest = LockTargetDigest {
            sha256: sha_res.ok()?,
            vsix_url: url_res.ok()?,
        };
        Some(LockEntry::Tier1(Tier1Lock::VerifiedUniversal {
            version: version?,
            digest,
            verified_at,
            include_universal_target,
            explicit_universal: raw.universal == Some(true),
            manifest_facts: raw.manifest_facts.map(Box::new),
            signature_status: raw.signature_status,
        }))
    } else {
        None
    }
}

fn convert_raw_tier2_entry(
    ext_id: &str,
    raw: RawLockEntryDto,
    entry_path: &FieldPath,
    acc: &mut ValidationAccumulator,
    before: usize,
) -> Option<LockEntry> {
    if raw.sha256.is_some() || raw.vsix_url.is_some() {
        acc.push(
            entry_path.clone(),
            ValidationCode::CrossFieldConflict,
            ErrorClass::Config,
            format!("Tier 2 pin '{ext_id}' must not declare top-level sha256 or vsixUrl"),
        );
    }
    if raw.targets.as_ref().is_some_and(|t| !t.is_empty()) {
        acc.push(
            entry_path.with_key("targets"),
            ValidationCode::CrossFieldConflict,
            ErrorClass::Config,
            format!("Tier 2 pin '{ext_id}' must not declare per-platform targets"),
        );
    }
    if raw.status == Some(LockEntryStatus::PendingRefresh)
        || (raw.status.is_none() && raw.version.is_none())
    {
        if raw.version.is_some() {
            acc.push(
                entry_path.with_key("version"),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                format!("pending_refresh Tier 2 pin '{ext_id}' must not declare a locked version"),
            );
        }
        return (acc.len() == before).then_some(LockEntry::Tier2(Tier2Lock::PendingRefresh {
            universal: raw.universal,
        }));
    }

    let ver_raw = raw.version.as_deref().unwrap_or("");
    let version = match SemverVersion::parse(ver_raw) {
        Ok(v) => Some(v),
        Err(_) => {
            acc.push(
                entry_path.with_key("version"),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!("verified Tier 2 pin '{ext_id}' has invalid semver version '{ver_raw}'"),
            );
            None
        }
    };
    let verified_at = match raw.verified_at.as_deref() {
        None => None,
        Some(ts) => match Rfc3339Timestamp::parse(ts) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                acc.push_type_error(entry_path.with_key("verifiedAt"), err);
                None
            }
        },
    };

    if acc.len() == before {
        Some(LockEntry::Tier2(Tier2Lock::Verified {
            universal: raw.universal,
            version: version?,
            verified_at,
        }))
    } else {
        None
    }
}

fn convert_raw_tier3_entry(
    ext_id: &str,
    raw: RawLockEntryDto,
    entry_path: &FieldPath,
    acc: &mut ValidationAccumulator,
    before: usize,
) -> Option<LockEntry> {
    if raw.sha256.is_some()
        || raw.vsix_url.is_some()
        || raw.version.is_some()
        || raw.status.is_some()
        || raw.verified_at.is_some()
        || raw.universal.is_some()
        || raw.targets.as_ref().is_some_and(|t| !t.is_empty())
    {
        acc.push(
            entry_path.clone(),
            ValidationCode::CrossFieldConflict,
            ErrorClass::Config,
            format!("Tier 3 entry '{ext_id}' must only declare 'tier: 3'"),
        );
    }
    (acc.len() == before).then_some(LockEntry::Tier3)
}

/// Validates and converts a [`RawLockfileDto`] into a domain [`LockfileManifest`] with
/// discriminated [`LockEntry`] variants.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) on spoofed/unsafe Marketplace VSIX URLs or
/// [`VspError::UsageOrConfig`] (exit `4`) on structural/tier/semver/Astra A16 errors.
pub fn convert_raw_lockfile(raw: RawLockfileDto, label: &str) -> VspResult<LockfileManifest> {
    let mut acc = ValidationAccumulator::new(label);
    if let Err(report) = raw.validate() {
        let code = if raw.version != SCHEMA_VERSION {
            ValidationCode::UnsupportedVersion
        } else {
            ValidationCode::ValueConstraint
        };
        acc.extend_garde(report, code, ErrorClass::Config);
    }

    let mut platforms = Vec::with_capacity(raw.platforms.len());
    let plat_path = FieldPath::from_key("platforms");
    for (idx, p) in raw.platforms.iter().enumerate() {
        match TargetPlatform::parse(p) {
            Ok(tp) => platforms.push(tp),
            Err(err) => acc.push_type_error(plat_path.with_index(idx), err),
        }
    }

    let ext_root = FieldPath::from_key("extensions");
    let mut extensions = BTreeMap::new();
    for (k, raw_entry) in raw.extensions {
        let entry_path = ext_root.with_key(&k);
        if k != k.to_ascii_lowercase() {
            acc.push(
                entry_path.clone(),
                ValidationCode::InvalidIdentifier,
                ErrorClass::Config,
                format!("non-lowercase extension key '{k}'"),
            );
        }
        if let Some(entry) = convert_raw_lock_entry(&k, raw_entry, &entry_path, &mut acc) {
            extensions.insert(k, entry);
        }
    }

    acc.finish_vsp()?;

    Ok(LockfileManifest {
        version: raw.version,
        note: raw.note,
        pin_required: raw.pin_required,
        platforms,
        extensions,
    })
}

/// Parses and validates strict `vsp.lock.json` bytes into a discriminated [`LockfileManifest`].
///
/// # Errors
///
/// - [`VspError::Operational`] (exit `1`): invalid UTF-8 or strict JSON syntax error.
/// - [`VspError::UsageOrConfig`] (exit `4`): unknown field, bad version, Astra A16 violation, or
///   invalid semver/sha256/platform.
/// - [`VspError::SafetyRefusal`] (exit `5`): spoofed, non-HTTPS, or userinfo-bearing VSIX URL.
pub fn parse_lockfile_manifest_bytes(bytes: &[u8], label: &str) -> VspResult<LockfileManifest> {
    let raw = parse_raw_lockfile_bytes(bytes, label)?;
    convert_raw_lockfile(raw, label)
}

/// Builds a zero-copy borrowed index over the compile-time embedded v2.2 snapshot entries.
fn embedded_snapshot_index() -> VspResult<BTreeMap<&'static str, &'static [u8]>> {
    let mut files = BTreeMap::new();
    for &(path, bytes) in embedded_snapshot_files() {
        if files.insert(path, bytes).is_some() {
            return Err(VspError::UsageOrConfig(format!(
                "duplicate path '{path}' in embedded v2.2 snapshot"
            )));
        }
    }
    Ok(files)
}

/// Loads and validates the compile-time embedded v2.2 snapshot into a [`LoadedSchema`].
///
/// Works identically regardless of the current working directory or disk contents and avoids
/// copying static snapshot buffers onto the heap.
///
/// # Errors
///
/// Returns [`VspError`] if the embedded snapshot violates any v2.2 schema invariant.
pub fn load_embedded_schema() -> VspResult<LoadedSchema> {
    let files = embedded_snapshot_index()?;
    load_schema_from_slices(PathBuf::from(EMBEDDED_ROOT_LABEL), &files)
}

/// Loads the compile-time embedded v2.2 snapshot directly into a [`WorkspaceCatalog`],
/// retaining `policy`, `retire_on_switch`, `lockfile`, and `group_order` without copying
/// static snapshot file buffers or cloning manifest payloads.
///
/// # Errors
///
/// Returns [`VspError`] if the embedded snapshot fails strict validation.
pub fn load_embedded() -> VspResult<WorkspaceCatalog> {
    let files = embedded_snapshot_index()?;
    load_catalog_from_slices(PathBuf::from(EMBEDDED_ROOT_LABEL), &files, false).map(|p| p.catalog)
}

fn read_external_v2_snapshot(root: &Path) -> VspResult<(PathBuf, BTreeMap<String, Vec<u8>>)> {
    if !root.exists() {
        return Err(VspError::TargetMissing(format!(
            "catalog directory not found: {}",
            root.display()
        )));
    }
    if !root.is_dir() {
        return Err(VspError::UsageOrConfig(format!(
            "catalog path is not a directory: {}",
            root.display()
        )));
    }
    let canon_root = fs::canonicalize(root).map_err(|err| {
        VspError::TargetMissing(format!(
            "cannot resolve catalog directory {}: {err}",
            root.display()
        ))
    })?;

    let mut files = BTreeMap::new();

    for &rel in REQUIRED_SNAPSHOT_FILES {
        let abs = canon_root.join(rel);
        if !abs.exists() {
            return Err(VspError::UsageOrConfig(format!(
                "incomplete v2.2 catalog at {}: missing required file '{rel}'",
                canon_root.display()
            )));
        }
        let canon = verify_inside_root(&canon_root, &abs)?;
        if !canon.is_file() {
            return Err(VspError::UsageOrConfig(format!(
                "expected regular file at '{rel}' in {}",
                canon_root.display()
            )));
        }
        let bytes = fs::read(&canon).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", canon.display()))
        })?;
        files.insert(rel.to_string(), bytes);
    }

    let inv_abs = canon_root.join(SETTINGS_INVENTORY_REL_PATH);
    if let Ok(meta) = fs::symlink_metadata(&inv_abs) {
        if meta.file_type().is_symlink() {
            return Err(VspError::SafetyRefusal(format!(
                "refusing symlink at '{SETTINGS_INVENTORY_REL_PATH}' in {}",
                canon_root.display()
            )));
        }
        let canon = verify_inside_root(&canon_root, &inv_abs)?;
        if !canon.is_file() {
            return Err(VspError::UsageOrConfig(format!(
                "expected regular file at '{SETTINGS_INVENTORY_REL_PATH}' in {}",
                canon_root.display()
            )));
        }
        let bytes = fs::read(&canon).map_err(|err| {
            VspError::Operational(format!("failed to read {}: {err}", canon.display()))
        })?;
        files.insert(SETTINGS_INVENTORY_REL_PATH.to_string(), bytes);
    }

    let packs_dir = canon_root.join("packs");
    if !packs_dir.exists() {
        return Err(VspError::UsageOrConfig(format!(
            "incomplete v2.2 catalog at {}: missing required directory 'packs/'",
            canon_root.display()
        )));
    }
    let canon_packs = verify_inside_root(&canon_root, &packs_dir)?;
    if !canon_packs.is_dir() {
        return Err(VspError::UsageOrConfig(format!(
            "'packs' is not a directory in {}",
            canon_root.display()
        )));
    }
    read_dir_tree_into_snapshot(&canon_root, &canon_packs, &mut files)?;

    Ok((canon_root, files))
}

/// Loads and validates an explicit external v2.2 catalog directory into a [`LoadedSchema`].
///
/// Never falls back to the embedded snapshot when files are missing or invalid.
/// Rejects symlinks or paths escaping `root` with [`VspError::SafetyRefusal`] (exit `5`).
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`): `root` does not exist or is not a directory.
/// - [`VspError::UsageOrConfig`] (exit `4`): required v2.2 files/directories are missing or invalid.
/// - [`VspError::SafetyRefusal`] (exit `5`): symlink or path escapes `root`, or security invariant fails.
/// - [`VspError::Operational`] (exit `1`): IO or JSON/JSONC syntax error.
pub fn load_schema_from_dir(root: &Path) -> VspResult<LoadedSchema> {
    let (canon_root, files) = read_external_v2_snapshot(root)?;
    load_from_snapshot(canon_root, &files)
}

/// Loads an explicit external v2.2 catalog directory directly into a [`WorkspaceCatalog`],
/// retaining `policy`, `retire_on_switch`, `lockfile`, and `group_order`.
///
/// Never falls back to the embedded snapshot.
///
/// # Errors
///
/// Returns [`VspError`] on missing directory, incomplete layout, out-of-root escape, or
/// schema validation failure.
pub fn load_from_dir(root: &Path) -> VspResult<WorkspaceCatalog> {
    let (canon_root, files) = read_external_v2_snapshot(root)?;
    let borrowed: BTreeMap<&str, &[u8]> = files
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    load_catalog_from_slices(canon_root, &borrowed, false).map(|p| p.catalog)
}

/// Loads a [`WorkspaceCatalog`] using the authoritative consolidated `packs/` CLI resolution policy:
///
/// 1. When `--catalog <DIR>` or non-empty `VSPCLI_ROOT` (via [`RuntimeSettings`]) is provided:
///    - Rejects missing paths with [`VspError::TargetMissing`] (exit `2`) and non-directories
///      with [`VspError::UsageOrConfig`] (exit `4`).
///    - Requires the consolidated `packs/` layout (`packs/`, `presets.jsonc`,
///      `catalog/extensions.jsonc`, `catalog/policy.jsonc`, `vsp.lock.json`) and fails closed
///      with [`VspError::UsageOrConfig`] (exit `4`) on retired v2 `modules/` + `profiles/`
///      checkouts. **NEVER** falls back to the embedded snapshot on an explicit external dir.
/// 2. When neither `--catalog` nor `VSPCLI_ROOT` is provided:
///    - Loads directly from [`load_embedded`] (**NEVER** auto-loads an untrusted catalog from
///      the current working directory).
/// 3. Honors an explicit non-empty `ARTAGON_VSCODE_PINS_FILE` environment override (via
///    [`RuntimeSettings`]) for pin manifest resolution.
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] (exit `2`), [`VspError::UsageOrConfig`] (exit `4`),
/// [`VspError::SafetyRefusal`] (exit `5`), or [`VspError::Operational`] (exit `1`).
pub fn load_catalog_auto(cli_catalog: Option<&Path>) -> VspResult<WorkspaceCatalog> {
    let settings = RuntimeSettings::from_env();
    let explicit_dir: Option<PathBuf> = cli_catalog
        .map(Path::to_path_buf)
        .or(settings.catalog_root_override);

    let mut catalog = if let Some(dir) = explicit_dir {
        load_explicit_catalog_dir(&dir)?
    } else {
        load_embedded()?
    };

    if let Some(override_pins) = settings.pins_file_override {
        catalog.pins = crate::legacy_loader::load_pins_state(&override_pins);
    }

    Ok(catalog)
}

/// Loads strictly from an explicit external catalog directory requiring the consolidated
/// `packs/` layout (`packs/`, `presets.jsonc`, `catalog/extensions.jsonc`,
/// `catalog/policy.jsonc`, and `vsp.lock.json`).
///
/// Fails closed with a migration diagnostic ([`VspError::UsageOrConfig`], exit `4`) if `dir`
/// points to a retired v2 `modules/` + `profiles/` checkout (including mixed checkouts that
/// retain `modules/` or `profiles/` alongside `packs/`), and never falls back to the
/// compile-time embedded snapshot.
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`) when `dir` does not exist.
/// - [`VspError::UsageOrConfig`] (exit `4`) when `dir` is not a directory, is incomplete, or
///   contains the retired v2 `modules/` or `profiles/` layout instead of `packs/` only.
/// - [`VspError::SafetyRefusal`] (exit `5`) on symlink escapes or security invariant failures.
/// - [`VspError::Operational`] (exit `1`) on unreadable or malformed JSON/JSONC.
pub fn load_explicit_catalog_dir(dir: &Path) -> VspResult<WorkspaceCatalog> {
    if !dir.exists() {
        return Err(VspError::TargetMissing(format!(
            "catalog directory not found: {}",
            dir.display()
        )));
    }
    if !dir.is_dir() {
        return Err(VspError::UsageOrConfig(format!(
            "catalog path is not a directory: {}",
            dir.display()
        )));
    }

    let has_v2_markers = is_valid_v2_root(dir)
        || dir.join("presets.jsonc").exists()
        || dir.join("packs").exists()
        || dir.join("catalog/extensions.jsonc").exists()
        || dir.join("catalog/policy.jsonc").exists();

    // Fail closed whenever retired `modules/` or `profiles/` paths are present — even in a
    // mixed checkout that also contains `packs/`.
    if dir.join("modules").symlink_metadata().is_ok()
        || dir.join("profiles").symlink_metadata().is_ok()
    {
        if has_v2_markers {
            return Err(VspError::UsageOrConfig(format!(
                "unsupported retired legacy catalog layout at {}: retired modules/ or profiles/ directory found alongside packs/; if you pulled onto an older checkout, remove leftover directories with `rm -rf modules profiles`",
                dir.display()
            )));
        }
        return Err(crate::legacy_loader::retired_legacy_layout_error(dir));
    }

    if has_v2_markers {
        return load_from_dir(dir);
    }

    if crate::legacy_loader::is_retired_legacy_catalog_dir(dir) {
        return Err(crate::legacy_loader::retired_legacy_layout_error(dir));
    }

    Err(VspError::UsageOrConfig(format!(
        "invalid catalog root {}: expected packs/ layout (packs/, presets.jsonc, catalog/extensions.jsonc, catalog/policy.jsonc, and vsp.lock.json)",
        dir.display()
    )))
}

/// Resolves a physical repository checkout directory for maintainer file operations
/// (`vsp dev hooks`, `vsp dev docs`), matching the consolidated `packs/` repository layout.
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] (exit `2`) if an explicit directory does not exist,
/// or [`VspError::UsageOrConfig`] (exit `4`) if no repository root can be located.
pub fn resolve_repo_dir(cli_catalog: Option<&Path>) -> VspResult<PathBuf> {
    let settings = RuntimeSettings::from_env();
    let explicit: Option<PathBuf> = cli_catalog
        .map(Path::to_path_buf)
        .or(settings.catalog_root_override);

    if let Some(dir) = explicit {
        if !dir.exists() {
            return Err(VspError::TargetMissing(format!(
                "repository directory not found: {}",
                dir.display()
            )));
        }
        return fs::canonicalize(&dir).map_err(|err| {
            VspError::TargetMissing(format!(
                "cannot resolve repository directory {}: {err}",
                dir.display()
            ))
        });
    }

    let is_repo = |d: &Path| {
        is_valid_v2_root(d) || (d.join("README.md").is_file() && d.join("docs/rust.md").is_file())
    };

    if let Ok(cwd) = std::env::current_dir() {
        let canon = fs::canonicalize(&cwd).unwrap_or(cwd);
        for ancestor in canon.ancestors() {
            if is_repo(ancestor) {
                return Ok(ancestor.to_path_buf());
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        let canon = fs::canonicalize(&exe).unwrap_or(exe);
        for ancestor in canon.ancestors().skip(1) {
            if is_repo(ancestor) {
                return Ok(ancestor.to_path_buf());
            }
        }
    }

    Err(VspError::UsageOrConfig(
        "could not locate repository root (pass --catalog <DIR> or run inside the repository)"
            .to_string(),
    ))
}

struct LoadedCatalogParts {
    catalog: WorkspaceCatalog,
    blocked_publishers: Vec<String>,
    legacy_aliases: BTreeMap<String, LegacyAliasEntry>,
    pack_scripts: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
}

/// Shared strict parser and validator powering both [`load_embedded_schema`] and
/// [`load_schema_from_dir`].
///
/// Validates:
/// - Safe relative snapshot paths (rejects leading `/`, `..`, `\`, or NUL bytes as exit `5`)
/// - Presence of all 4 required manifests and at least one pack under `packs/`
/// - Exact schema version (`2`) and strict `#[serde(deny_unknown_fields)]` on every manifest/pack
/// - Unique, valid pack IDs (`id == filename`) and absence of a dummy `packs/default.jsonc`
/// - Dynamic publisher derivation (`active \ blockedPublishers`) with blocked-active refusal
/// - Strict JSON parsing and 100% active extension coverage of 4-tier `vsp.lock.json`
/// - Discriminated [`LockEntry`] invariants (Astra A16, SHA-256 hex, Marketplace URL exit `5`, semver)
/// - Acyclic preset `extends` inheritance and `ai-profile-{crisp,retina} -> ai-copilot` invariant
/// - Clean virtual `default` UX synthesis (`{}` profile settings) with symmetric UX conflicts.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] (exit `4`) on incomplete/invalid schemas,
/// [`VspError::SafetyRefusal`] (exit `5`) on path-escape or security invariant violations,
/// or [`VspError::Operational`] (exit `1`) on JSON/JSONC syntax errors.
pub fn load_from_snapshot(
    root_label: PathBuf,
    files: &BTreeMap<String, Vec<u8>>,
) -> VspResult<LoadedSchema> {
    let borrowed: BTreeMap<&str, &[u8]> = files
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    load_schema_from_slices(root_label, &borrowed)
}

fn load_schema_from_slices(
    root_label: PathBuf,
    files: &BTreeMap<&str, &[u8]>,
) -> VspResult<LoadedSchema> {
    let parts = load_catalog_from_slices(root_label, files, true)?;
    let policy = parts.catalog.policy.clone().ok_or_else(|| {
        VspError::Operational("internal error: loaded v2.2 catalog missing policy".to_string())
    })?;
    let lockfile = parts.catalog.lockfile.clone().ok_or_else(|| {
        VspError::Operational("internal error: loaded v2.2 catalog missing lockfile".to_string())
    })?;
    let group_order = parts.catalog.group_order.clone();
    let retire_on_switch = parts.catalog.retire_on_switch.clone();
    Ok(LoadedSchema {
        catalog: parts.catalog,
        group_order,
        blocked_publishers: parts.blocked_publishers,
        policy,
        lockfile,
        legacy_aliases: parts.legacy_aliases,
        retire_on_switch,
        pack_scripts: parts.pack_scripts,
    })
}

fn load_catalog_from_slices(
    root_label: PathBuf,
    files: &BTreeMap<&str, &[u8]>,
    collect_scripts: bool,
) -> VspResult<LoadedCatalogParts> {
    // 1. Validate every relative path key is strictly inside the snapshot root (exit 5).
    for &rel in files.keys() {
        validate_relative_snapshot_path(rel)?;
    }

    // 2. Require all 4 consolidated root manifests.
    for &req in REQUIRED_SNAPSHOT_FILES {
        if !files.contains_key(req) {
            return Err(VspError::UsageOrConfig(format!(
                "incomplete v2.2 snapshot: missing required file '{req}'"
            )));
        }
    }

    // 3. Parse and validate catalog/extensions.jsonc.
    let ext_bytes = files
        .get("catalog/extensions.jsonc")
        .copied()
        .ok_or_else(|| {
            VspError::UsageOrConfig(
                "incomplete v2.2 snapshot: missing required file 'catalog/extensions.jsonc'"
                    .to_string(),
            )
        })?;
    let raw_exts: RawExtensionsFile = parse_jsonc_bytes(ext_bytes, "catalog/extensions.jsonc")?;
    validate_raw_extensions_file(&raw_exts)?;

    let extensions_catalog = ExtensionCatalog {
        version: 1,
        extensions: raw_exts.extensions,
    };
    let publishers = derive_allowed_publishers(&extensions_catalog, &raw_exts.blocked_publishers)?;

    // 4. Parse and validate catalog/policy.jsonc.
    let policy_bytes = files.get("catalog/policy.jsonc").copied().ok_or_else(|| {
        VspError::UsageOrConfig(
            "incomplete v2.2 snapshot: missing required file 'catalog/policy.jsonc'".to_string(),
        )
    })?;
    let raw_policy: RawPolicyFile = parse_jsonc_bytes(policy_bytes, "catalog/policy.jsonc")?;
    let policy = convert_raw_policy_file(raw_policy)?;

    let setting_scopes = SettingScopesManifest {
        version: 1,
        vscode_version: policy.vscode_version.clone(),
        forbidden_keys: policy.forbidden_keys.clone(),
        autonomy_deny_patterns: policy.autonomy_deny_list.patterns.clone(),
        autonomy_deny_presence: policy.autonomy_deny_list.presence_keys.clone(),
        settings: policy.scopes.clone(),
    };

    // 5. Discover and parse packs/** (single-file packs/<id>.jsonc & directory packs/<id>/<id>.jsonc).
    let ParsedPacks {
        mut modules,
        retire_on_switch,
        pinned_by_intent,
        pack_keybindings,
        pack_scripts,
    } = parse_packs_from_snapshot(&root_label, files, collect_scripts)?;

    // Synthesize virtual `default` UX preset (`{}` profile settings, zero dummy file on disk)
    // and ensure symmetric UX conflict declarations with all loaded UX packs.
    let ux_pack_ids: Vec<String> = modules
        .values()
        .filter(|m| m.manifest.kind == ModuleKind::Ux)
        .map(|m| m.manifest.id.clone())
        .collect();
    for ux_id in &ux_pack_ids {
        if let Some(def) = modules.get_mut(ux_id) {
            if !def.manifest.conflicts.iter().any(|c| c == "default") {
                def.manifest.conflicts.push("default".to_string());
            }
        }
    }
    modules.insert(
        "default".to_string(),
        ModuleDefinition {
            manifest: ModuleManifest {
                version: 1,
                id: "default".to_string(),
                kind: ModuleKind::Ux,
                description:
                    "UX-agnostic default preset (removes all 15 managed UX keys on explicit apply)"
                        .to_string(),
                requires: vec!["core-editor".to_string()],
                default_with: Vec::new(),
                conflicts: ux_pack_ids,
                extensions: ModuleExtensions::default(),
                settings: ModuleSettingsRefs::default(),
                tasks: None,
                detect: None,
            },
            dir: root_label.join("packs"),
            workspace_settings: None,
            profile_settings: Some(Map::new()),
            tasks_doc: None,
        },
    );

    // 6. Parse strict JSON 4-tier vsp.lock.json and validate 100% active coverage.
    let lock_bytes = files.get("vsp.lock.json").copied().ok_or_else(|| {
        VspError::UsageOrConfig(
            "incomplete v2.2 snapshot: missing required file 'vsp.lock.json'".to_string(),
        )
    })?;
    let lockfile = parse_lockfile_manifest_bytes(lock_bytes, "vsp.lock.json")?;
    let pins_manifest = validate_and_map_lockfile(
        &lockfile,
        &extensions_catalog,
        &raw_exts.defaults,
        &modules,
        &policy,
    )?;

    // 7. Parse presets.jsonc, resolve `extends` inheritance, and validate legacyAliases.
    let presets_bytes = files.get("presets.jsonc").copied().ok_or_else(|| {
        VspError::UsageOrConfig(
            "incomplete v2.2 snapshot: missing required file 'presets.jsonc'".to_string(),
        )
    })?;
    let raw_presets: RawPresetsFile = parse_jsonc_bytes(presets_bytes, "presets.jsonc")?;
    validate_raw_presets_header(&raw_presets)?;
    let profiles = resolve_presets_map(&raw_presets, &modules)?;
    validate_legacy_aliases(&raw_presets.legacy_aliases, &profiles)?;

    let settings_inventory = match files.get(SETTINGS_INVENTORY_REL_PATH).copied() {
        Some(inv_bytes) => Some(parse_settings_inventory_bytes(
            inv_bytes,
            SETTINGS_INVENTORY_REL_PATH,
        )?),
        None => None,
    };

    let catalog = WorkspaceCatalog {
        root: root_label,
        defaults: DefaultsManifest {
            version: 1,
            capabilities: raw_exts.defaults.capabilities,
            ux: raw_exts.defaults.ux,
        },
        blocked_publishers: crate::model::derive_blocked_publishers(
            &extensions_catalog,
            &raw_exts.blocked_publishers,
        ),
        extensions: extensions_catalog,
        publishers,
        pins: PinsLoadState::Loaded(pins_manifest),
        setting_scopes: Some(setting_scopes),
        modules,
        profiles,
        legacy_aliases: raw_presets
            .legacy_aliases
            .iter()
            .map(|(alias, entry)| (alias.clone(), (entry.preset.clone(), entry.ux)))
            .collect(),
        policy: Some(policy),
        retire_on_switch,
        pinned_by_intent,
        pack_keybindings,
        lockfile: Some(lockfile),
        group_order: raw_exts.group_order,
        settings_inventory,
    };

    Ok(LoadedCatalogParts {
        catalog,
        blocked_publishers: raw_exts.blocked_publishers,
        legacy_aliases: raw_presets.legacy_aliases,
        pack_scripts,
    })
}

fn validate_raw_extensions_file(raw: &RawExtensionsFile) -> VspResult<()> {
    let mut acc = ValidationAccumulator::new("catalog/extensions.jsonc");
    if let Err(report) = raw.validate() {
        let code = if raw.version != SCHEMA_VERSION {
            ValidationCode::UnsupportedVersion
        } else {
            ValidationCode::ValueConstraint
        };
        acc.extend_garde(report, code, ErrorClass::Config);
    }

    let bp_path = FieldPath::from_key("blockedPublishers");
    for (idx, bp) in raw.blocked_publishers.iter().enumerate() {
        if PublisherId::try_new(bp).is_err() {
            acc.push(
                bp_path.with_index(idx),
                ValidationCode::InvalidIdentifier,
                ErrorClass::Config,
                format!("blockedPublishers entry '{bp}' must be non-empty lowercase"),
            );
        }
    }

    let ext_root = FieldPath::from_key("extensions");
    for (ext_id, rec) in &raw.extensions {
        let entry_path = ext_root.with_key(ext_id);
        match ExtensionId::parse_strict_lowercase(ext_id) {
            Ok(parsed_id) => {
                if rec.publisher != parsed_id.publisher() {
                    acc.push(
                        entry_path.with_key("publisher"),
                        ValidationCode::CrossFieldConflict,
                        ErrorClass::Config,
                        format!(
                            "publisher '{}' does not match prefix '{}' for '{ext_id}'",
                            rec.publisher,
                            parsed_id.publisher()
                        ),
                    );
                }
            }
            Err(_) => {
                acc.push(
                    entry_path.clone(),
                    ValidationCode::InvalidIdentifier,
                    ErrorClass::Config,
                    format!("extension key '{ext_id}' must be valid lowercase publisher.name"),
                );
            }
        }
        if rec.status == ExtensionStatus::Active
            && !raw
                .group_order
                .iter()
                .any(|g| g.eq_ignore_ascii_case(&rec.group))
        {
            acc.push(
                entry_path.with_key("group"),
                ValidationCode::ValueConstraint,
                ErrorClass::Config,
                format!(
                    "active extension '{ext_id}' group '{}' missing from groupOrder",
                    rec.group
                ),
            );
        }
    }

    acc.finish_vsp()
}

fn convert_raw_policy_file(raw: RawPolicyFile) -> VspResult<PolicyManifest> {
    let mut acc = ValidationAccumulator::new("catalog/policy.jsonc");
    if let Err(report) = raw.validate() {
        let code = if raw.version != SCHEMA_VERSION {
            ValidationCode::UnsupportedVersion
        } else {
            ValidationCode::ValueConstraint
        };
        acc.extend_garde(report, code, ErrorClass::Config);
    }

    let vscode_version = match SemverVersion::parse(&raw.vscode_version) {
        Ok(ver) => Some(ver),
        Err(_) => {
            acc.push(
                FieldPath::from_key("vscodeVersion"),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!("invalid semver vscodeVersion '{}'", raw.vscode_version),
            );
            None
        }
    };

    let exp_root = FieldPath::from_key("defaultProfileExpectations");
    let mut typed_expectations = BTreeMap::new();
    for (key, raw_exp) in raw.default_profile_expectations {
        match TypedJsonValue::from_type_and_value(raw_exp.value_type, raw_exp.expected) {
            Ok(expected) => {
                typed_expectations.insert(
                    key,
                    DefaultProfileExpectation {
                        expected,
                        reason: raw_exp.reason,
                    },
                );
            }
            Err(msg) => {
                acc.push(
                    exp_root.with_key(&key),
                    ValidationCode::SchemaType,
                    ErrorClass::Config,
                    format!("defaultProfileExpectations['{key}']: {msg}"),
                );
            }
        }
    }

    for (key, expected_type) in [
        ("telemetry.telemetryLevel", JsonValueType::String),
        (
            "security.workspace.trust.untrustedFiles",
            JsonValueType::String,
        ),
        ("extensions.autoUpdate", JsonValueType::String),
    ] {
        match typed_expectations.get(key) {
            None => acc.push(
                exp_root.with_key(key),
                ValidationCode::MissingRequired,
                ErrorClass::Config,
                format!("defaultProfileExpectations missing required key '{key}'"),
            ),
            Some(exp) if exp.value_type() != expected_type => acc.push(
                exp_root.with_key(key).with_key("type"),
                ValidationCode::SchemaType,
                ErrorClass::Config,
                format!("defaultProfileExpectations['{key}'].type must be '{expected_type}'"),
            ),
            Some(_) => {}
        }
    }

    let dep_root = FieldPath::from_key("deprecatedKeys");
    for (key, spec) in &raw.deprecated_keys {
        if !is_valid_iso_calendar_date(&spec.remove_after) {
            acc.push(
                dep_root.with_key(key).with_key("removeAfter"),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!(
                    "deprecatedKeys['{key}'].removeAfter '{}' must be a valid YYYY-MM-DD date",
                    spec.remove_after
                ),
            );
        }
    }

    let pat_root = FieldPath::from_key("autonomyDenyList").with_key("patterns");
    for (idx, pat) in raw.autonomy_deny_list.patterns.iter().enumerate() {
        if let Err(reason) = crate::policy::validate_autonomy_pattern(pat) {
            acc.push(
                pat_root.with_index(idx),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!("autonomyDenyList.patterns[{idx}] ('{pat}') is invalid: {reason}"),
            );
        }
    }

    let exp_reg_root = FieldPath::from_key("experimentalSettings");
    for (key, entry) in &raw.experimental_settings {
        if SemverVersion::parse(entry.baseline_checked.as_str()).is_err() {
            acc.push(
                exp_reg_root.with_key(key).with_key("baselineChecked"),
                ValidationCode::InvalidFormat,
                ErrorClass::Config,
                format!(
                    "experimentalSettings['{key}'].baselineChecked '{}' must be a valid semantic version",
                    entry.baseline_checked
                ),
            );
        }
        if !matches!(entry.status.as_str(), "experimental" | "preview") {
            acc.push(
                exp_reg_root.with_key(key).with_key("status"),
                ValidationCode::ValueConstraint,
                ErrorClass::Config,
                format!(
                    "experimentalSettings['{key}'].status '{}' must be 'experimental' or 'preview'",
                    entry.status
                ),
            );
        }
    }

    acc.finish_vsp()?;

    let vscode_version = vscode_version.ok_or_else(|| {
        VspError::UsageOrConfig("catalog/policy.jsonc: invalid vscodeVersion".to_string())
    })?;

    Ok(PolicyManifest {
        version: raw.version,
        vscode_version,
        forbidden_keys: raw.forbidden_keys,
        deprecated_keys: raw.deprecated_keys,
        autonomy_deny_list: raw.autonomy_deny_list,
        default_profile_expectations: typed_expectations,
        ux: raw.ux,
        tier1_privileged: raw.tier1_privileged,
        experimental_settings: raw.experimental_settings,
        scopes: raw.scopes,
    })
}

fn is_valid_iso_calendar_date(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Ok(year) = raw[0..4].parse::<i32>() else {
        return false;
    };
    let Ok(month_u8) = raw[5..7].parse::<u8>() else {
        return false;
    };
    let Ok(day) = raw[8..10].parse::<u8>() else {
        return false;
    };
    let Ok(month) = time::Month::try_from(month_u8) else {
        return false;
    };
    time::Date::from_calendar_date(year, month, day).is_ok()
}

fn validate_raw_presets_header(raw: &RawPresetsFile) -> VspResult<()> {
    let mut acc = ValidationAccumulator::new("presets.jsonc");
    if let Err(report) = raw.validate() {
        let code = if raw.version != SCHEMA_VERSION {
            ValidationCode::UnsupportedVersion
        } else {
            ValidationCode::ValueConstraint
        };
        acc.extend_garde(report, code, ErrorClass::Config);
    }
    acc.finish_vsp()
}

/// Resolves a preset name via:
/// 1. `legacyAliases` in `presets.jsonc` (e.g. `ai-profile-crisp` -> `ai-copilot` + `Crisp`),
/// 2. Explicit canonical presets in `presets.jsonc`, or
/// 3. Implicit toolchain presets (any [`ModuleKind::Toolchain`] pack ID not explicitly
///    overridden resolves as `general + <toolchain>`).
#[must_use]
pub fn resolve_preset_or_toolchain(schema: &LoadedSchema, name: &str) -> Option<ResolvedPreset> {
    if let Some(alias) = schema.legacy_aliases.get(name) {
        let recipe = schema.catalog.profiles.get(&alias.preset)?.clone();
        return Some(ResolvedPreset {
            recipe,
            source: PresetResolutionSource::LegacyAlias {
                alias: name.to_string(),
                ux_hint: alias.ux,
            },
        });
    }

    if let Some(recipe) = schema.catalog.profiles.get(name) {
        return Some(ResolvedPreset {
            recipe: recipe.clone(),
            source: PresetResolutionSource::Canonical,
        });
    }

    // The same builder backs the CLI (`--preset <toolchain>`), so both give one recipe.
    let recipe = schema.catalog.implicit_toolchain_recipe(name)?;

    Some(ResolvedPreset {
        recipe,
        source: PresetResolutionSource::ImplicitToolchain,
    })
}

/// Returns the sorted list of Tier 0 blocked extension IDs (`compromised` and `removed`)
/// that must be uninstalled unconditionally in Step 0.
#[must_use]
pub fn tier0_blocked_ids(schema: &LoadedSchema) -> Vec<String> {
    schema
        .catalog
        .extensions
        .extensions
        .iter()
        .filter(|(_, rec)| {
            matches!(
                rec.status,
                ExtensionStatus::Compromised | ExtensionStatus::Removed
            )
        })
        .map(|(id, _)| id.clone())
        .collect()
}

fn validate_relative_snapshot_path(rel: &str) -> VspResult<SafeRelPath> {
    SafeRelPath::try_new(rel).map_err(VspError::from)
}

fn verify_inside_root(canon_root: &Path, candidate: &Path) -> VspResult<PathBuf> {
    let canon = fs::canonicalize(candidate).map_err(|err| {
        VspError::Operational(format!(
            "cannot resolve path {}: {err}",
            candidate.display()
        ))
    })?;
    if !canon.starts_with(canon_root) {
        return Err(VspError::SafetyRefusal(format!(
            "path escapes catalog root {}: {}",
            canon_root.display(),
            candidate.display()
        )));
    }
    Ok(canon)
}

fn read_dir_tree_into_snapshot(
    canon_root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> VspResult<()> {
    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|err| VspError::Operational(format!("failed to list {}: {err}", dir.display())))?
        .map(|res| {
            res.map(|e| e.path()).map_err(|err| {
                VspError::Operational(format!("failed to read entry in {}: {err}", dir.display()))
            })
        })
        .collect::<VspResult<Vec<_>>>()?;
    children.sort();

    for child in children {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            return Err(VspError::UsageOrConfig(format!(
                "non-UTF-8 path inside catalog: {}",
                child.display()
            )));
        };
        if name == ".DS_Store" {
            continue;
        }
        let canon = verify_inside_root(canon_root, &child)?;
        if canon.is_dir() {
            read_dir_tree_into_snapshot(canon_root, &canon, files)?;
        } else if canon.is_file() {
            let rel = canon
                .strip_prefix(canon_root)
                .map_err(|_| {
                    VspError::SafetyRefusal(format!(
                        "path escapes catalog root: {}",
                        canon.display()
                    ))
                })?
                .components()
                .map(|c| {
                    c.as_os_str().to_str().ok_or_else(|| {
                        VspError::UsageOrConfig(format!(
                            "non-UTF-8 component in {}",
                            canon.display()
                        ))
                    })
                })
                .collect::<VspResult<Vec<_>>>()?
                .join("/");
            let bytes = fs::read(&canon).map_err(|err| {
                VspError::Operational(format!("failed to read {}: {err}", canon.display()))
            })?;
            files.insert(rel, bytes);
        }
    }
    Ok(())
}

fn strip_settings_metadata(mut map: Map<String, Value>) -> Map<String, Value> {
    map.remove("$schema");
    map.remove("@extends");
    map
}

struct ParsedPacks {
    modules: BTreeMap<String, ModuleDefinition>,
    retire_on_switch: BTreeMap<String, PackRetireOnSwitch>,
    pinned_by_intent: BTreeMap<String, BTreeMap<String, String>>,
    pack_keybindings: BTreeMap<String, Vec<KeybindingEntry>>,
    pack_scripts: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
}

fn parse_packs_from_snapshot(
    root_label: &Path,
    files: &BTreeMap<&str, &[u8]>,
    collect_scripts: bool,
) -> VspResult<ParsedPacks> {
    let mut pack_manifests: Vec<(&str, &str, &str, PathBuf, &[u8])> = Vec::new();
    let mut dir_pack_assets: BTreeMap<&str, BTreeMap<String, &[u8]>> = BTreeMap::new();

    for (&rel, &bytes) in files {
        let Some(sub) = rel.strip_prefix("packs/") else {
            continue;
        };
        let parts: Vec<&str> = sub.split('/').collect();
        match parts.as_slice() {
            [file] => {
                let Some(stem) = file.strip_suffix(".jsonc") else {
                    return Err(VspError::UsageOrConfig(format!(
                        "unexpected non-.jsonc file directly under packs/: '{rel}'"
                    )));
                };
                pack_manifests.push((stem, rel, file, root_label.join("packs"), bytes));
            }
            [dir_id, file] if file.ends_with(".jsonc") => {
                let stem = file.strip_suffix(".jsonc").unwrap_or("");
                if stem != *dir_id {
                    return Err(VspError::UsageOrConfig(format!(
                        "directory pack manifest '{rel}' must be named '{dir_id}.jsonc'"
                    )));
                }
                pack_manifests.push((
                    dir_id,
                    rel,
                    file,
                    root_label.join("packs").join(dir_id),
                    bytes,
                ));
            }
            [dir_id, rest @ ..] => {
                if rest.last().is_some_and(|f| f.ends_with(".jsonc")) {
                    return Err(VspError::UsageOrConfig(format!(
                        "unexpected nested .jsonc pack file: '{rel}'"
                    )));
                }
                let asset_rel = rest.join("/");
                dir_pack_assets
                    .entry(dir_id)
                    .or_default()
                    .insert(asset_rel, bytes);
            }
            [] => {}
        }
    }

    if pack_manifests.is_empty() {
        return Err(VspError::UsageOrConfig(
            "incomplete v2.2 snapshot: no pack manifests found under packs/".to_string(),
        ));
    }

    let mut modules = BTreeMap::new();
    let mut retire_on_switch = BTreeMap::new();
    let mut pinned_by_intent = BTreeMap::new();
    let mut pack_keybindings = BTreeMap::new();
    let mut pack_scripts = BTreeMap::new();

    for (expected_id, rel_path, manifest_file, pack_dir, bytes) in pack_manifests {
        PackId::parse_on_disk(expected_id)
            .map_err(|err| VspError::UsageOrConfig(format!("{rel_path}: {err}")))?;

        let raw: RawPackFile = parse_jsonc_bytes(bytes, rel_path)?;
        let mut acc = ValidationAccumulator::new(rel_path);
        if let Err(report) = raw.validate() {
            let code = if raw.version != SCHEMA_VERSION {
                ValidationCode::UnsupportedVersion
            } else {
                ValidationCode::ValueConstraint
            };
            acc.extend_garde(report, code, ErrorClass::Config);
        }
        if raw.id != expected_id {
            acc.push(
                FieldPath::from_key("id"),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                format!(
                    "pack id '{}' does not match filename '{expected_id}'",
                    raw.id
                ),
            );
        }
        if modules.contains_key(&raw.id) {
            acc.push(
                FieldPath::from_key("id"),
                ValidationCode::CrossFieldConflict,
                ErrorClass::Config,
                format!("duplicate pack id '{}' detected at '{rel_path}'", raw.id),
            );
        }

        let detect: Option<DetectSpec> = match raw.detect {
            Some(raw_detect) => raw_detect.into_domain(&FieldPath::from_key("detect"), &mut acc),
            None => None,
        };

        let mut validated_scripts = Vec::with_capacity(raw.scripts.len());
        let scripts_path = FieldPath::from_key("scripts");
        for (idx, script_rel) in raw.scripts.iter().enumerate() {
            match SafeRelPath::try_new(script_rel) {
                Ok(safe) => validated_scripts.push(safe),
                Err(err) => acc.push_type_error(scripts_path.with_index(idx), err),
            }
        }

        let pinned_path = FieldPath::from_key("pinnedByIntent");
        for (pin_key, reason) in &raw.pinned_by_intent {
            if pin_key.trim().is_empty() {
                acc.push(
                    pinned_path.clone(),
                    ValidationCode::ValueConstraint,
                    ErrorClass::Config,
                    "pinnedByIntent key must be non-empty".to_string(),
                );
                continue;
            }
            if reason.trim().is_empty() {
                acc.push(
                    pinned_path.with_key(pin_key),
                    ValidationCode::ValueConstraint,
                    ErrorClass::Config,
                    format!("pinnedByIntent entry '{pin_key}' must include a non-empty reason"),
                );
            }
            let in_ws = raw
                .settings
                .workspace
                .as_ref()
                .is_some_and(|m| m.contains_key(pin_key));
            let in_prof = raw
                .settings
                .profile
                .as_ref()
                .is_some_and(|m| m.contains_key(pin_key));
            if !in_ws && !in_prof {
                acc.push(
                    pinned_path.with_key(pin_key),
                    ValidationCode::CrossFieldConflict,
                    ErrorClass::Config,
                    format!(
                        "pinnedByIntent entry '{pin_key}' is not set in settings.workspace or settings.profile"
                    ),
                );
            }
        }

        let kb_path = FieldPath::from_key("keybindings").with_key("profile");
        let mut seen_kb_ids: BTreeSet<crate::model::KeybindingIdentity> = BTreeSet::new();
        for (idx, kb) in raw.keybindings.profile.iter().enumerate() {
            let entry_path = kb_path.with_index(idx);
            if kb.key.trim().is_empty() {
                acc.push(
                    entry_path.with_key("key"),
                    ValidationCode::ValueConstraint,
                    ErrorClass::Config,
                    "keybinding entry must specify a non-empty 'key'".to_string(),
                );
            }
            let cmd = kb.command.trim();
            if cmd.is_empty() {
                acc.push(
                    entry_path.with_key("command"),
                    ValidationCode::ValueConstraint,
                    ErrorClass::Config,
                    "keybinding entry must specify a non-empty 'command'".to_string(),
                );
            } else if cmd.starts_with('-') {
                if !kb.remove {
                    acc.push(
                        entry_path.with_key("remove"),
                        ValidationCode::CrossFieldConflict,
                        ErrorClass::Config,
                        format!(
                            "unbinding keybinding '{cmd}' must explicitly set \"remove\": true"
                        ),
                    );
                } else if cmd.len() == 1 {
                    acc.push(
                        entry_path.with_key("command"),
                        ValidationCode::ValueConstraint,
                        ErrorClass::Config,
                        "removal keybinding command '-' must name a command to unbind".to_string(),
                    );
                }
            } else if kb.remove {
                acc.push(
                    entry_path.with_key("command"),
                    ValidationCode::CrossFieldConflict,
                    ErrorClass::Config,
                    format!(
                        "keybinding with \"remove\": true must prefix command '{cmd}' with '-'"
                    ),
                );
            }
            if kb.when.as_deref().map(str::trim).is_none_or(str::is_empty) {
                acc.push(
                    entry_path.with_key("when"),
                    ValidationCode::ValueConstraint,
                    ErrorClass::Config,
                    format!(
                        "keybinding entry for '{}' must specify a non-empty 'when' clause",
                        kb.command
                    ),
                );
            }
            for (plat_name, plat_val) in [("mac", &kb.mac), ("linux", &kb.linux), ("win", &kb.win)]
            {
                if let Some(raw_chord) = plat_val {
                    if raw_chord.trim().is_empty() {
                        acc.push(
                            entry_path.with_key(plat_name),
                            ValidationCode::ValueConstraint,
                            ErrorClass::Config,
                            format!("keybinding '{plat_name}' override must be non-empty when set"),
                        );
                    }
                }
            }
            if !kb.key.trim().is_empty() && !cmd.is_empty() {
                let ident = kb.identity();
                if !seen_kb_ids.insert(ident) {
                    acc.push(
                        entry_path,
                        ValidationCode::CrossFieldConflict,
                        ErrorClass::Config,
                        format!(
                            "duplicate keybinding entry ({}, {}, {}) in pack '{}'",
                            kb.key,
                            kb.command,
                            kb.when.as_deref().unwrap_or(""),
                            raw.id
                        ),
                    );
                }
            }
        }

        acc.finish_vsp()?;

        let workspace_settings = raw.settings.workspace.map(strip_settings_metadata);
        let profile_settings = raw.settings.profile.map(strip_settings_metadata);
        let tasks_doc = raw.tasks.map(Value::Object);

        if !validated_scripts.is_empty() {
            let assets = dir_pack_assets.get(raw.id.as_str()).ok_or_else(|| {
                VspError::UsageOrConfig(format!(
                    "{rel_path}: declares scripts {:?} but no directory assets exist under packs/{}/",
                    raw.scripts, raw.id
                ))
            })?;
            let mut scripts_map = BTreeMap::new();
            for script_rel in &validated_scripts {
                let &data = assets.get(script_rel.as_str()).ok_or_else(|| {
                    VspError::UsageOrConfig(format!(
                        "{rel_path}: declared script '{}' missing from packs/{}/",
                        script_rel, raw.id
                    ))
                })?;
                if collect_scripts {
                    scripts_map.insert(script_rel.as_str().to_string(), data.to_vec());
                }
            }
            if collect_scripts {
                pack_scripts.insert(raw.id.clone(), scripts_map);
            }
        }

        if !raw.retire_on_switch.is_empty() {
            retire_on_switch.insert(raw.id.clone(), raw.retire_on_switch);
        }
        if !raw.pinned_by_intent.is_empty() {
            pinned_by_intent.insert(raw.id.clone(), raw.pinned_by_intent);
        }
        if !raw.keybindings.profile.is_empty() {
            pack_keybindings.insert(raw.id.clone(), raw.keybindings.profile);
        }

        let settings_refs = ModuleSettingsRefs {
            workspace: workspace_settings
                .as_ref()
                .map(|_| manifest_file.to_string()),
            profile: profile_settings.as_ref().map(|_| manifest_file.to_string()),
        };
        let tasks_ref = tasks_doc.as_ref().map(|_| manifest_file.to_string());

        let manifest = ModuleManifest {
            version: 1,
            id: raw.id.clone(),
            kind: raw.kind,
            description: raw.description,
            requires: raw.requires,
            default_with: raw.default_with,
            conflicts: raw.conflicts,
            extensions: raw.extensions,
            settings: settings_refs,
            tasks: tasks_ref,
            detect,
        };

        modules.insert(
            raw.id,
            ModuleDefinition {
                manifest,
                dir: pack_dir,
                workspace_settings,
                profile_settings,
                tasks_doc,
            },
        );
    }

    Ok(ParsedPacks {
        modules,
        retire_on_switch,
        pinned_by_intent,
        pack_keybindings,
        pack_scripts,
    })
}

fn validate_and_map_lockfile(
    lockfile: &LockfileManifest,
    extensions: &ExtensionCatalog,
    defaults: &DefaultsManifest,
    modules: &BTreeMap<String, ModuleDefinition>,
    policy: &PolicyManifest,
) -> VspResult<ExtensionPinsManifest> {
    let mut required_tier1: BTreeSet<String> = BTreeSet::new();
    for cap_id in &defaults.capabilities {
        let def = modules.get(cap_id).ok_or_else(|| {
            VspError::UsageOrConfig(format!(
                "catalog/extensions.jsonc: default capability '{cap_id}' not found in packs/"
            ))
        })?;
        for ext_id in def
            .manifest
            .extensions
            .workspace
            .iter()
            .chain(def.manifest.extensions.profile.iter())
        {
            required_tier1.insert(ext_id.to_ascii_lowercase());
        }
    }
    for (ext_id, rec) in &extensions.extensions {
        if rec.status == ExtensionStatus::Active && rec.group.eq_ignore_ascii_case("AI") {
            required_tier1.insert(ext_id.clone());
        }
    }
    for priv_id in &policy.tier1_privileged {
        required_tier1.insert(priv_id.to_ascii_lowercase());
    }

    let mut acc = ValidationAccumulator::new("vsp.lock.json");
    let ext_root = FieldPath::from_key("extensions");

    for k in lockfile.extensions.keys() {
        let entry_path = ext_root.with_key(k);
        let Some(rec) = extensions.extensions.get(k) else {
            acc.push(
                entry_path,
                ValidationCode::UnknownField,
                ErrorClass::Config,
                format!("unknown extension '{k}' missing from catalog/extensions.jsonc"),
            );
            continue;
        };
        if rec.status != ExtensionStatus::Active {
            acc.push(
                entry_path,
                ValidationCode::PolicyViolation,
                ErrorClass::Config,
                format!(
                    "non-active extension '{k}' (status={}) must not appear in lockfile",
                    rec.status.as_str()
                ),
            );
        }
    }

    let mut pins: BTreeMap<String, ExtensionPin> = BTreeMap::new();

    for (ext_id, rec) in &extensions.extensions {
        if rec.status != ExtensionStatus::Active {
            continue;
        }
        let entry_path = ext_root.with_key(ext_id);
        let Some(entry) = lockfile.extensions.get(ext_id) else {
            acc.push(
                entry_path,
                ValidationCode::MissingRequired,
                ErrorClass::Config,
                format!("active extension '{ext_id}' is missing an explicit tier entry"),
            );
            continue;
        };

        if required_tier1.contains(ext_id) && entry.tier() != 1 {
            acc.push(
                entry_path.with_key("tier"),
                ValidationCode::PolicyViolation,
                ErrorClass::Config,
                format!(
                    "privileged/default/AI extension '{ext_id}' must be tier 1 (found tier {})",
                    entry.tier()
                ),
            );
        }

        // The flat pin manifest holds verified universal Tier 1 digests only.
        // Platform-specific records are resolved per host platform from the lockfile at install time.
        if let LockEntry::Tier1(Tier1Lock::VerifiedUniversal {
            version,
            digest,
            verified_at,
            ..
        }) = entry
        {
            pins.insert(
                ext_id.clone(),
                ExtensionPin {
                    sha256: Some(digest.sha256.clone()),
                    version: version.clone(),
                    vsix_url: Some(PinVsixUrl::Marketplace(digest.vsix_url.clone())),
                    verified_at: *verified_at,
                },
            );
        }
    }

    acc.finish_vsp()?;

    Ok(ExtensionPinsManifest {
        version: 1,
        note: lockfile.note.clone(),
        pin_required: lockfile.pin_required,
        pins,
    })
}

fn resolve_presets_map(
    raw: &RawPresetsFile,
    modules: &BTreeMap<String, ModuleDefinition>,
) -> VspResult<BTreeMap<String, ProfileRecipe>> {
    let mut resolved = BTreeMap::new();
    for name in raw.presets.keys() {
        let mut visiting = Vec::new();
        let recipe = resolve_single_preset(name, raw, &mut visiting, &mut resolved)?;
        for pack_id in recipe.modules.iter().chain(recipe.exclude_modules.iter()) {
            if !modules.contains_key(pack_id) {
                return Err(VspError::UsageOrConfig(format!(
                    "presets.jsonc: preset '{name}' references unknown pack '{pack_id}'"
                )));
            }
        }
        resolved.insert(name.clone(), recipe);
    }
    Ok(resolved)
}

fn resolve_single_preset(
    name: &str,
    raw: &RawPresetsFile,
    visiting: &mut Vec<String>,
    cache: &mut BTreeMap<String, ProfileRecipe>,
) -> VspResult<ProfileRecipe> {
    if let Some(existing) = cache.get(name) {
        return Ok(existing.clone());
    }
    if visiting.iter().any(|v| v == name) {
        return Err(VspError::UsageOrConfig(format!(
            "presets.jsonc: inheritance cycle detected involving preset '{name}'"
        )));
    }
    let entry = raw.presets.get(name).ok_or_else(|| {
        VspError::UsageOrConfig(format!("presets.jsonc: unknown parent preset '{name}'"))
    })?;

    visiting.push(name.to_string());

    let parent = match &entry.extends {
        Some(parent_name) => Some(resolve_single_preset(parent_name, raw, visiting, cache)?),
        None => None,
    };

    visiting.pop();

    let use_defaults = entry
        .use_defaults
        .unwrap_or_else(|| parent.as_ref().is_none_or(|p| p.use_defaults));

    let mut modules = parent
        .as_ref()
        .map(|p| p.modules.clone())
        .unwrap_or_default();
    for pack in &entry.packs {
        if !modules.iter().any(|m| m == pack) {
            modules.push(pack.clone());
        }
    }

    let mut exclude_modules = parent
        .as_ref()
        .map(|p| p.exclude_modules.clone())
        .unwrap_or_default();
    for ex in &entry.exclude_packs {
        if !exclude_modules.iter().any(|m| m == ex) {
            exclude_modules.push(ex.clone());
        }
    }

    let ux = entry
        .ux
        .unwrap_or_else(|| parent.as_ref().map_or(UxPreset::Default, |p| p.ux));

    let (parent_ws, parent_prof) = parent
        .as_ref()
        .map(ProfileRecipe::split_overrides)
        .unwrap_or_default();
    let child_ov = ScopedOverrides::from_raw_value(
        entry.overrides.clone(),
        &format!("presets.jsonc: preset '{name}'"),
    )
    .map_err(VspError::UsageOrConfig)?;
    let merged_ws = recursive_object_multiply(&parent_ws, &child_ov.workspace);
    let merged_prof = recursive_object_multiply(&parent_prof, &child_ov.profile);

    let recipe = ProfileRecipe {
        version: 1,
        name: name.to_string(),
        description: entry.description.clone(),
        use_defaults,
        modules,
        exclude_modules,
        ux,
        overrides: ScopedOverrides {
            workspace: merged_ws,
            profile: merged_prof,
        },
    };
    cache.insert(name.to_string(), recipe.clone());
    Ok(recipe)
}

fn validate_legacy_aliases(
    aliases: &BTreeMap<String, LegacyAliasEntry>,
    profiles: &BTreeMap<String, ProfileRecipe>,
) -> VspResult<()> {
    let mut acc = ValidationAccumulator::new("presets.jsonc");
    let alias_root = FieldPath::from_key("legacyAliases");
    for (alias, target) in aliases {
        if !profiles.contains_key(&target.preset) {
            acc.push(
                alias_root.with_key(alias).with_key("preset"),
                ValidationCode::MissingRequired,
                ErrorClass::Config,
                format!(
                    "legacyAlias '{alias}' points to unknown preset '{}'",
                    target.preset
                ),
            );
        }
    }
    for copilot_alias in ["ai-profile-crisp", "ai-profile-retina"] {
        if let Some(target) = aliases.get(copilot_alias) {
            if target.preset != "ai-copilot" {
                acc.push(
                    alias_root.with_key(copilot_alias).with_key("preset"),
                    ValidationCode::PolicyViolation,
                    ErrorClass::Safety,
                    format!(
                        "security invariant violated — '{copilot_alias}' MUST map to 'ai-copilot', found '{}'",
                        target.preset
                    ),
                );
            }
        }
    }
    acc.finish_vsp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit_codes::ExitCode;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const MARKETPLACE_URL_A: &str = "https://bierner.gallerycdn.vsassets.io/extensions/bierner/markdown-mermaid/1.32.1/1779321933835/Microsoft.VisualStudio.Services.VSIXPackage";
    const MARKETPLACE_URL_B: &str = "https://bierner.gallerycdn.vsassets.io/extensions/bierner/markdown-mermaid/1.32.2/1779321933999/Microsoft.VisualStudio.Services.VSIXPackage";

    fn raw_universal_tier1_entry(
        explicit_universal: Option<bool>,
        top_sha: &str,
        top_url: &str,
        target_sha: &str,
        target_url: &str,
    ) -> RawLockEntryDto {
        RawLockEntryDto {
            manifest_facts: None,
            sha256: Some(top_sha.to_string()),
            signature_status: None,
            status: Some(LockEntryStatus::Verified),
            targets: Some(BTreeMap::from([(
                "universal".to_string(),
                RawLockTargetDigestDto {
                    sha256: target_sha.to_string(),
                    vsix_url: target_url.to_string(),
                },
            )])),
            tier: 1,
            universal: explicit_universal,
            verified_at: Some("2026-11-27T17:48:41Z".to_string()),
            version: Some("1.32.1".to_string()),
            vsix_url: Some(top_url.to_string()),
        }
    }

    fn wrap_single_lockfile_json(ext_id: &str, entry: &RawLockEntryDto) -> Vec<u8> {
        let raw = RawLockfileDto {
            extensions: BTreeMap::from([(ext_id.to_string(), entry.clone())]),
            note: None,
            pin_required: false,
            platforms: vec!["universal".to_string()],
            version: SCHEMA_VERSION,
        };
        serde_json::to_vec(&raw).expect("serialize test lockfile")
    }

    #[test]
    fn snapshot_path_validator_rejects_escapes() {
        assert!(validate_relative_snapshot_path("packs/rust.jsonc").is_ok());
        assert!(validate_relative_snapshot_path("packs/rtk-terminal/scripts/zsh/.zshrc").is_ok());
        assert!(validate_relative_snapshot_path("/etc/passwd").is_err());
        assert!(validate_relative_snapshot_path("../escape.jsonc").is_err());
        assert!(validate_relative_snapshot_path("packs/../escape.jsonc").is_err());
        assert!(validate_relative_snapshot_path("packs\\rust.jsonc").is_err());
        assert!(validate_relative_snapshot_path("").is_err());
    }

    #[test]
    fn universal_tier1_lock_rejects_mismatched_targets_universal_with_exit_4() {
        let ext_id = "bierner.markdown-mermaid";

        // Matching pair succeeds and preserves targets.universal on round-trip.
        let matching = raw_universal_tier1_entry(
            Some(true),
            SHA_A,
            MARKETPLACE_URL_A,
            SHA_A,
            MARKETPLACE_URL_A,
        );
        let manifest = parse_lockfile_manifest_bytes(
            &wrap_single_lockfile_json(ext_id, &matching),
            "vsp.lock.json",
        )
        .expect("matching targets.universal must succeed");
        let roundtrip = RawLockEntryDto::from(&manifest.extensions[ext_id]);
        assert_eq!(roundtrip, matching);

        // Mismatched sha256 (both explicit universal:true and omitted universal) -> CrossFieldConflict (exit 4).
        for explicit_universal in [Some(true), None] {
            let bad_sha = raw_universal_tier1_entry(
                explicit_universal,
                SHA_A,
                MARKETPLACE_URL_A,
                SHA_B,
                MARKETPLACE_URL_A,
            );
            let mut acc = ValidationAccumulator::new("vsp.lock.json");
            let entry_path = FieldPath::from_key("extensions").with_key(ext_id);
            assert!(
                convert_raw_lock_entry(ext_id, bad_sha.clone(), &entry_path, &mut acc).is_none()
            );
            assert_eq!(acc.issues().len(), 1);
            assert_eq!(acc.issues()[0].code, ValidationCode::CrossFieldConflict);
            assert_eq!(acc.issues()[0].class, ErrorClass::Config);
            assert_eq!(
                acc.issues()[0].path,
                entry_path
                    .with_key("targets")
                    .with_key("universal")
                    .with_key("sha256")
            );
            let err = parse_lockfile_manifest_bytes(
                &wrap_single_lockfile_json(ext_id, &bad_sha),
                "vsp.lock.json",
            )
            .expect_err("mismatched targets.universal.sha256 must fail");
            assert_eq!(err.exit_code(), ExitCode::UsageOrConfig, "{err}");
        }

        // Mismatched vsixUrl (both valid Marketplace URLs) -> CrossFieldConflict (exit 4).
        let bad_url = raw_universal_tier1_entry(
            Some(true),
            SHA_A,
            MARKETPLACE_URL_A,
            SHA_A,
            MARKETPLACE_URL_B,
        );
        let mut acc_url = ValidationAccumulator::new("vsp.lock.json");
        let entry_path = FieldPath::from_key("extensions").with_key(ext_id);
        assert!(
            convert_raw_lock_entry(ext_id, bad_url.clone(), &entry_path, &mut acc_url).is_none()
        );
        assert_eq!(acc_url.issues().len(), 1);
        assert_eq!(acc_url.issues()[0].code, ValidationCode::CrossFieldConflict);
        assert_eq!(acc_url.issues()[0].class, ErrorClass::Config);
        assert_eq!(
            acc_url.issues()[0].path,
            entry_path
                .with_key("targets")
                .with_key("universal")
                .with_key("vsixUrl")
        );
        let err_url = parse_lockfile_manifest_bytes(
            &wrap_single_lockfile_json(ext_id, &bad_url),
            "vsp.lock.json",
        )
        .expect_err("mismatched targets.universal.vsixUrl must fail");
        assert_eq!(err_url.exit_code(), ExitCode::UsageOrConfig, "{err_url}");

        // Both sha256 and vsixUrl mismatched -> two CrossFieldConflict issues (exit 4).
        let bad_both = raw_universal_tier1_entry(
            Some(true),
            SHA_A,
            MARKETPLACE_URL_A,
            SHA_B,
            MARKETPLACE_URL_B,
        );
        let mut acc_both = ValidationAccumulator::new("vsp.lock.json");
        assert!(
            convert_raw_lock_entry(ext_id, bad_both.clone(), &entry_path, &mut acc_both).is_none()
        );
        assert_eq!(acc_both.issues().len(), 2);
        assert!(
            acc_both
                .issues()
                .iter()
                .all(|i| i.code == ValidationCode::CrossFieldConflict
                    && i.class == ErrorClass::Config)
        );
        let err_both = parse_lockfile_manifest_bytes(
            &wrap_single_lockfile_json(ext_id, &bad_both),
            "vsp.lock.json",
        )
        .expect_err("mismatched universal pair must fail");
        assert_eq!(err_both.exit_code(), ExitCode::UsageOrConfig, "{err_both}");
    }

    #[test]
    fn universal_tier1_lock_preserves_unsafe_url_exit_5_precedence() {
        let ext_id = "bierner.markdown-mermaid";
        let secret = "super-secret-userinfo-token";
        let unsafe_url = format!("https://user:{secret}@evil.example/ext.vsix");

        // 1. Unsafe targets.universal.vsixUrl combined with mismatched sha256 -> exit 5 (Safety > Config).
        let unsafe_target_and_bad_sha =
            raw_universal_tier1_entry(Some(true), SHA_A, MARKETPLACE_URL_A, SHA_B, &unsafe_url);
        let mut acc = ValidationAccumulator::new("vsp.lock.json");
        let entry_path = FieldPath::from_key("extensions").with_key(ext_id);
        assert!(convert_raw_lock_entry(
            ext_id,
            unsafe_target_and_bad_sha.clone(),
            &entry_path,
            &mut acc
        )
        .is_none());
        assert!(acc
            .issues()
            .iter()
            .any(|i| i.code == ValidationCode::UnsafeUrl && i.class == ErrorClass::Safety));
        assert!(
            acc.issues()
                .iter()
                .any(|i| i.code == ValidationCode::CrossFieldConflict
                    && i.class == ErrorClass::Config)
        );

        let err = parse_lockfile_manifest_bytes(
            &wrap_single_lockfile_json(ext_id, &unsafe_target_and_bad_sha),
            "vsp.lock.json",
        )
        .expect_err("unsafe targets.universal.vsixUrl must fail with exit 5");
        assert_eq!(err.exit_code(), ExitCode::SafetyRefusal, "{err}");
        assert!(
            !err.to_string().contains(secret),
            "error must redact URL userinfo credentials: {err}"
        );

        // 2. Unsafe top-level vsixUrl combined with mismatched sha256 -> exit 5.
        let unsafe_top_and_bad_sha =
            raw_universal_tier1_entry(Some(true), SHA_A, &unsafe_url, SHA_B, MARKETPLACE_URL_A);
        let err_top = parse_lockfile_manifest_bytes(
            &wrap_single_lockfile_json(ext_id, &unsafe_top_and_bad_sha),
            "vsp.lock.json",
        )
        .expect_err("unsafe top-level vsixUrl must fail with exit 5");
        assert_eq!(err_top.exit_code(), ExitCode::SafetyRefusal, "{err_top}");
        assert!(
            !err_top.to_string().contains(secret),
            "error must redact URL userinfo credentials: {err_top}"
        );

        // 3. Unsafe targets.universal.vsixUrl alone (matching sha256) -> exit 5.
        let unsafe_target_only =
            raw_universal_tier1_entry(Some(true), SHA_A, MARKETPLACE_URL_A, SHA_A, &unsafe_url);
        let err_target = parse_lockfile_manifest_bytes(
            &wrap_single_lockfile_json(ext_id, &unsafe_target_only),
            "vsp.lock.json",
        )
        .expect_err("unsafe targets.universal.vsixUrl must fail with exit 5");
        assert_eq!(
            err_target.exit_code(),
            ExitCode::SafetyRefusal,
            "{err_target}"
        );
    }
}
