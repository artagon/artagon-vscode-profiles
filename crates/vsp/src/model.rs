//! Typed domain model for `vsp` catalogs, capability/toolchain/UX modules,
//! profile recipes, extensions, setting scopes, detection rules, and legacy aliases.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use garde::Validate;
use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::{serde_as, DefaultOnNull};

use crate::types::{
    MarketplaceVsixUrl, Rfc3339Timestamp, SafeRelPath, SemverVersion, Sha256Hex, TypeError,
    TypeErrorKind, VsixDownloadUrl,
};
use crate::validation::{ErrorClass, FieldPath, ValidationAccumulator, ValidationCode};

/// Authoritative extension group display/install order matching `install-extensions.sh`.
pub const GROUP_ORDER: &[&str] = &[
    "AI",
    "Themes",
    "DX",
    "CMake",
    "Java",
    "Rust",
    "Python",
    "Web",
    "Shell",
    "Markdown",
    "Quality",
    "Git",
    "Containers",
    "Collaboration",
    "General",
];

/// Top-level array setting keys merged by order-preserving set union instead of overwrite.
pub const COMPILER_UNION_KEYS: &[&str] = &[
    "shellcheck.exclude",
    "java.import.exclusions",
    "java.project.resourceFilters",
    "eslint.validate",
    "recommendations",
    "unwantedRecommendations",
];

/// Exact 15 symmetric managed UX keys shared by `crisp` and `retina` presets.
pub const EXPECTED_UX_KEYS: &[&str] = &[
    "editor.fontFamily",
    "editor.fontLigatures",
    "editor.fontSize",
    "editor.fontVariations",
    "editor.letterSpacing",
    "editor.lineHeight",
    "terminal.integrated.fontFamily",
    "terminal.integrated.fontSize",
    "window.density.editorTabHeight",
    "workbench.colorTheme",
    "workbench.fontAliasing",
    "workbench.iconTheme",
    "workbench.preferredDarkColorTheme",
    "workbench.productIconTheme",
    "workbench.tree.indent",
];

/// Authoritative 22 legacy `.code-profile` bundle alias pairs `(alias_filename, canonical_filename)`.
///
/// Security invariant: `ai-profile-{crisp,retina}.code-profile` ALWAYS map to
/// `ai-copilot.code-profile` (Copilot-only; never silently upgraded to the full AI suite).
pub const LEGACY_BUNDLE_ALIASES: &[(&str, &str)] = &[
    ("ai-profile-crisp.code-profile", "ai-copilot.code-profile"),
    ("ai-profile-retina.code-profile", "ai-copilot.code-profile"),
    ("ai-plus-crisp.code-profile", "ai-plus.code-profile"),
    ("ai-plus-retina.code-profile", "ai-plus.code-profile"),
    ("cpp-clangd-crisp.code-profile", "cpp-clangd.code-profile"),
    ("cpp-clangd-retina.code-profile", "cpp-clangd.code-profile"),
    (
        "cpp-intellisense-crisp.code-profile",
        "cpp-intellisense.code-profile",
    ),
    (
        "cpp-intellisense-retina.code-profile",
        "cpp-intellisense.code-profile",
    ),
    (
        "github-workflows-crisp.code-profile",
        "github-workflows.code-profile",
    ),
    (
        "github-workflows-retina.code-profile",
        "github-workflows.code-profile",
    ),
    ("java-gradle-crisp.code-profile", "java-gradle.code-profile"),
    (
        "java-gradle-retina.code-profile",
        "java-gradle.code-profile",
    ),
    ("java-maven-crisp.code-profile", "java-maven.code-profile"),
    ("java-maven-retina.code-profile", "java-maven.code-profile"),
    ("java-profile-crisp.code-profile", "java-maven.code-profile"),
    (
        "java-profile-retina.code-profile",
        "java-maven.code-profile",
    ),
    ("java-spring-crisp.code-profile", "java-spring.code-profile"),
    (
        "java-spring-retina.code-profile",
        "java-spring.code-profile",
    ),
    ("rust-profile-crisp.code-profile", "rust.code-profile"),
    ("rust-profile-retina.code-profile", "rust.code-profile"),
    ("web-astro-crisp.code-profile", "astro.code-profile"),
    ("web-astro-retina.code-profile", "astro.code-profile"),
];

/// Supported UX preset identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UxPreset {
    /// Crisp preset tuned for 1x external QHD displays.
    Crisp,
    /// Retina preset tuned for 2x HiDPI/Retina displays.
    Retina,
    /// UX-agnostic default preset (removes the 15 managed UX keys).
    Default,
}

impl UxPreset {
    /// Returns the canonical lowercase string identifier for this UX preset.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Crisp => "crisp",
            Self::Retina => "retina",
            Self::Default => "default",
        }
    }

    /// Parses a UX preset string (`"crisp"`, `"retina"`, or `"default"`).
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] if `raw` is not one of the 3 supported UX presets.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        match raw {
            "crisp" => Ok(Self::Crisp),
            "retina" => Ok(Self::Retina),
            "default" => Ok(Self::Default),
            _ => Err(TypeError::new(
                TypeErrorKind::InvalidPackId,
                format!("unsupported UX preset '{raw}' (expected crisp, retina, or default)"),
            )),
        }
    }
}

impl FromStr for UxPreset {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for UxPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported AI composition modes for `--ai`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AiMode {
    /// Full default AI suite (`ai-agents`: Antigravity, Claude Code, Codex, Copilot Chat).
    Full,
    /// Strict Copilot-only mode (`ai-copilot`).
    Copilot,
    /// AI disabled (excludes AI packs and sets `chat.disableAIFeatures = true`).
    Off,
}

impl AiMode {
    /// Returns the canonical lowercase string identifier for this AI mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Copilot => "copilot",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for AiMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolves a legacy `<flavor>-{crisp,retina}` profile name into its canonical
/// `(canonical_profile, ux_preset)` pair.
///
/// Returns `None` for non-legacy names.
#[must_use]
pub fn resolve_legacy_profile_name(name: &str) -> Option<(&'static str, UxPreset)> {
    let (stem, ux) = if let Some(s) = name.strip_suffix("-crisp") {
        (s, UxPreset::Crisp)
    } else {
        (name.strip_suffix("-retina")?, UxPreset::Retina)
    };

    let canonical = match stem {
        "ai-profile" => "ai-copilot",
        "rust-profile" => "rust",
        "web-astro" => "astro",
        "java-profile" | "java-maven" => "java-maven",
        "ai-plus" => "ai-plus",
        "cpp-clangd" => "cpp-clangd",
        "cpp-intellisense" => "cpp-intellisense",
        "github-workflows" => "github-workflows",
        "java-gradle" => "java-gradle",
        "java-spring" => "java-spring",
        _ => return None,
    };

    Some((canonical, ux))
}

/// Validates a module identifier against `^[a-z0-9][a-z0-9-]*$`.
#[must_use]
pub fn is_valid_module_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    match bytes.next() {
        Some(b) if b.is_ascii_lowercase() || b.is_ascii_digit() => {}
        _ => return false,
    }
    bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Complete offline catalog loaded from the v2.2 consolidated layout or legacy repository layout
/// (`catalog/`, `modules/`, and `profiles/`).
#[derive(Debug, Clone)]
pub struct WorkspaceCatalog {
    /// Canonical root directory from which the catalog was loaded.
    pub root: PathBuf,
    /// Default capabilities and UX preset (`catalog/defaults.json` or `catalog/extensions.jsonc`).
    pub defaults: DefaultsManifest,
    /// Extension lifecycle registry (`catalog/extensions.json` or `catalog/extensions.jsonc`).
    pub extensions: ExtensionCatalog,
    /// Publisher allowlist (`catalog/publishers.json` or derived from `catalog/extensions.jsonc`).
    pub publishers: PublishersManifest,
    /// VSIX SHA-256 pin manifest load state (`catalog/extension-pins.json` or mapped from `vsp.lock.json`).
    pub pins: PinsLoadState,
    /// VS Code setting scope and schema registry (`catalog/setting-scopes.json` or mapped from `catalog/policy.jsonc`).
    pub setting_scopes: Option<SettingScopesManifest>,
    /// All discovered modules indexed by module ID (`packs/` or `modules/{capabilities,toolchains,ux}/`).
    pub modules: BTreeMap<String, ModuleDefinition>,
    /// All discovered canonical profile recipes indexed by profile name (`presets.jsonc` or `profiles/`).
    pub profiles: BTreeMap<String, ProfileRecipe>,
    /// Legacy aliases declared in `presets.jsonc` (`alias -> (canonical preset, UX preset)`).
    /// Empty for the legacy repository layout, which uses the built-in alias table only.
    pub legacy_aliases: BTreeMap<String, (String, UxPreset)>,
    /// Lowercase publishers that are never trusted: the `blockedPublishers` list of
    /// `catalog/extensions.jsonc`, plus the publishers of `compromised` and `removed`
    /// catalog extensions. See [`derive_blocked_publishers`] for the exact rule.
    pub blocked_publishers: BTreeSet<String>,
    /// Consolidated security and scope policy parsed from `catalog/policy.jsonc` (`Some` for
    /// v2.2 catalogs; `None` for the legacy repository layout).
    pub policy: Option<crate::schema_loader::PolicyManifest>,
    /// Declarative `retireOnSwitch` rules indexed by pack ID from v2.2 `packs/*.jsonc`.
    /// Empty for the legacy repository layout.
    pub retire_on_switch: BTreeMap<String, crate::schema_loader::PackRetireOnSwitch>,
    /// Declarative `pinnedByIntent` maps (`setting_key -> reason`) indexed by pack ID from v2.2
    /// `packs/*.jsonc`. Empty for the legacy repository layout.
    pub pinned_by_intent: BTreeMap<String, BTreeMap<String, String>>,
    /// Declarative profile-layer keybindings indexed by pack ID from v2.2 `packs/*.jsonc`
    /// (Rust-only per D4; empty for the legacy repository layout).
    pub pack_keybindings: BTreeMap<String, Vec<KeybindingEntry>>,
    /// Parsed 4-tier per-platform VSIX lockfile from `vsp.lock.json` (`Some` for v2.2
    /// catalogs; `None` for the legacy repository layout).
    pub lockfile: Option<crate::schema_loader::LockfileManifest>,
    /// Authoritative extension group display/install order from `catalog/extensions.jsonc`.
    /// Empty for the legacy repository layout, which falls back to [`GROUP_ORDER`].
    pub group_order: Vec<String>,
    /// Verified primary-source VS Code + locked extension settings inventory parsed from
    /// `catalog/settings-inventory.json` (`Some` when present in a v2.2 catalog; `None` for
    /// legacy or minimal synthetic catalogs).
    pub settings_inventory: Option<crate::schema_loader::SettingsInventoryManifest>,
}

/// Returns the lowercase publisher part of an extension ID (`publisher.name`).
#[must_use]
pub fn extension_publisher(ext_id: &str) -> String {
    ext_id
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Builds the blocked-publisher set of a catalog. All names are lowercase.
///
/// The set holds:
///
/// 1. Each name in `explicit` (the `blockedPublishers` list).
/// 2. Each publisher that owns a `compromised` extension. A publisher that shipped one
///    compromised extension is not trusted for any other extension ID.
/// 3. Each publisher that owns a `removed` extension, unless the same publisher also owns
///    an `active` catalog extension. `removed` is also the status of a deprecated
///    Marketplace listing (HTTP 404), so a publisher that the catalog still ships
///    (for example `vscjava`) stays trusted.
#[must_use]
pub fn derive_blocked_publishers(
    extensions: &ExtensionCatalog,
    explicit: &[String],
) -> BTreeSet<String> {
    // The publisher part of the ID is authoritative for `code --install-extension`. The
    // `publisher` field of the record is included in case the two differ.
    let publishers_of = |ext_id: &str, rec: &ExtensionRecord| -> BTreeSet<String> {
        [
            extension_publisher(ext_id),
            rec.publisher.trim().to_ascii_lowercase(),
        ]
        .into_iter()
        .filter(|name| !name.is_empty())
        .collect()
    };
    let with_status = |wanted: ExtensionStatus| -> BTreeSet<String> {
        extensions
            .extensions
            .iter()
            .filter(|(_, rec)| rec.status == wanted)
            .flat_map(|(ext_id, rec)| publishers_of(ext_id, rec))
            .collect()
    };

    let active = with_status(ExtensionStatus::Active);
    let mut blocked: BTreeSet<String> = explicit
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    blocked.extend(with_status(ExtensionStatus::Compromised));
    blocked.extend(
        with_status(ExtensionStatus::Removed)
            .into_iter()
            .filter(|name| !active.contains(name)),
    );
    blocked
}

impl WorkspaceCatalog {
    /// Returns `true` when this catalog was loaded from the consolidated v2.2 layout
    /// (`catalog/policy.jsonc`, `vsp.lock.json`, `presets.jsonc`, and `packs/`).
    #[must_use]
    pub const fn is_v2_layout(&self) -> bool {
        self.policy.is_some()
    }

    /// Returns the `pinnedByIntent` map (`setting_key -> reason`) declared by `pack_id`, if any.
    #[must_use]
    pub fn pinned_by_intent_for_pack(&self, pack_id: &str) -> Option<&BTreeMap<String, String>> {
        self.pinned_by_intent.get(pack_id)
    }

    /// Returns the profile-layer keybindings declared by `pack_id` (empty slice when absent).
    #[must_use]
    pub fn keybindings_for_pack(&self, pack_id: &str) -> &[KeybindingEntry] {
        self.pack_keybindings
            .get(pack_id)
            .map_or(&[], Vec::as_slice)
    }

    /// Returns `true` when the publisher of `ext_id` is in
    /// [`WorkspaceCatalog::blocked_publishers`].
    #[must_use]
    pub fn is_blocked_publisher(&self, ext_id: &str) -> bool {
        self.blocked_publishers
            .contains(&extension_publisher(ext_id))
    }

    /// Resolves a legacy alias name to `(canonical preset, UX preset)`.
    ///
    /// For v2.2 catalogs (`presets.jsonc`), [`WorkspaceCatalog::legacy_aliases`] is the single
    /// source of truth. The built-in `<flavor>-{crisp,retina}` table
    /// ([`resolve_legacy_profile_name`]) is used only as a fallback for the legacy repository
    /// layout.
    #[must_use]
    pub fn resolve_alias(&self, name: &str) -> Option<(String, UxPreset)> {
        if let Some((preset, ux)) = self.legacy_aliases.get(name) {
            return Some((preset.clone(), *ux));
        }
        if self.is_v2_layout() {
            return None;
        }
        resolve_legacy_profile_name(name).map(|(canonical, ux)| (canonical.to_string(), ux))
    }

    /// Returns `(alias_filename, canonical_filename)` `.code-profile` pairs for `dev dist`.
    ///
    /// Uses [`WorkspaceCatalog::legacy_aliases`] from `presets.jsonc` as the single source of
    /// truth for v2.2 catalogs, falling back to [`LEGACY_BUNDLE_ALIASES`] only for the legacy
    /// repository layout.
    #[must_use]
    pub fn bundle_alias_pairs(&self) -> Vec<(String, String)> {
        if self.is_v2_layout() {
            self.legacy_aliases
                .iter()
                .map(|(alias, (preset, _))| {
                    (
                        format!("{alias}.code-profile"),
                        format!("{preset}.code-profile"),
                    )
                })
                .collect()
        } else {
            LEGACY_BUNDLE_ALIASES
                .iter()
                .map(|&(alias, canonical)| (alias.to_string(), canonical.to_string()))
                .collect()
        }
    }

    /// Returns the authoritative extension group display/install order from
    /// `catalog/extensions.jsonc` (`groupOrder`), falling back to [`GROUP_ORDER`] for the
    /// legacy layout.
    #[must_use]
    pub fn effective_group_order(&self) -> Vec<&str> {
        if !self.group_order.is_empty() {
            self.group_order.iter().map(String::as_str).collect()
        } else {
            GROUP_ORDER.to_vec()
        }
    }

    /// Returns the sorted expected symmetric managed UX setting keys declared in
    /// `catalog/policy.jsonc` (`ux.managedKeys`), falling back to [`EXPECTED_UX_KEYS`] for the
    /// legacy layout.
    #[must_use]
    pub fn expected_ux_keys(&self) -> Vec<String> {
        if let Some(policy) = &self.policy {
            if !policy.ux.managed_keys.is_empty() {
                let mut keys = policy.ux.managed_keys.clone();
                keys.sort();
                keys.dedup();
                return keys;
            }
        }
        EXPECTED_UX_KEYS.iter().map(|s| (*s).to_string()).collect()
    }

    /// Builds the implicit preset of a toolchain pack: the `general` preset plus that pack.
    ///
    /// Returns `None` when `name` is an explicit preset, is not a pack, or is a pack of
    /// another kind. For example, `biome` gives `general + biome`.
    #[must_use]
    pub fn implicit_toolchain_recipe(&self, name: &str) -> Option<ProfileRecipe> {
        if self.profiles.contains_key(name) {
            return None;
        }
        let pack = self.modules.get(name)?;
        if pack.manifest.kind != ModuleKind::Toolchain {
            return None;
        }
        let base = self.profiles.get("general");
        let mut modules = base.map(|b| b.modules.clone()).unwrap_or_default();
        if !modules.iter().any(|m| m == name) {
            modules.push(name.to_string());
        }
        Some(ProfileRecipe {
            version: 1,
            name: name.to_string(),
            description: format!(
                "Implicit toolchain preset (general + {name}): {}",
                pack.manifest.description
            ),
            use_defaults: base.is_none_or(|b| b.use_defaults),
            modules,
            exclude_modules: base.map(|b| b.exclude_modules.clone()).unwrap_or_default(),
            ux: base.map_or(UxPreset::Default, |b| b.ux),
            overrides: base.map_or_else(ScopedOverrides::default, |b| b.overrides.clone()),
        })
    }

    /// Adds the implicit toolchain preset `name` to [`WorkspaceCatalog::profiles`] when
    /// `name` is not an explicit preset and names a toolchain pack. Returns `true` when a
    /// recipe was added.
    ///
    /// Commands call this only for a preset name that the user gave, so `vsp list` and
    /// `vsp dev dist` keep the explicit preset set.
    pub fn materialize_implicit_preset(&mut self, name: &str) -> bool {
        match self.implicit_toolchain_recipe(name) {
            Some(recipe) => {
                self.profiles.insert(name.to_string(), recipe);
                true
            }
            None => false,
        }
    }

    /// Looks up an extension catalog record case-insensitively.
    #[must_use]
    pub fn extension_record(&self, id: &str) -> Option<&ExtensionRecord> {
        let lc = id.to_ascii_lowercase();
        self.extensions.extensions.get(&lc)
    }

    /// Returns the catalog group for an extension ID, defaulting to `"General"`.
    #[must_use]
    pub fn extension_group(&self, id: &str) -> &str {
        self.extension_record(id)
            .map_or("General", |rec| rec.group.as_str())
    }

    /// Returns the sorted list of managed UX keys dynamically loaded from `crisp` (falling back
    /// to [`WorkspaceCatalog::expected_ux_keys`]).
    #[must_use]
    pub fn ux_managed_keys(&self) -> Vec<String> {
        self.modules
            .get("crisp")
            .and_then(|m| m.profile_settings.as_ref())
            .map_or_else(
                || self.expected_ux_keys(),
                |map| map.keys().cloned().collect(),
            )
    }

    /// Looks up a pin record case-insensitively when the pins manifest is loaded.
    #[must_use]
    pub fn lookup_pin(&self, id: &str) -> Option<&ExtensionPin> {
        let PinsLoadState::Loaded(manifest) = &self.pins else {
            return None;
        };
        let lc = id.to_ascii_lowercase();
        manifest
            .pins
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == lc)
            .map(|(_, v)| v)
    }
}

/// Load status of `catalog/extension-pins.json` so validation can fail closed when missing.
#[derive(Debug, Clone)]
pub enum PinsLoadState {
    /// Successfully loaded and parsed pin manifest.
    Loaded(ExtensionPinsManifest),
    /// Pin manifest file does not exist or cannot be read.
    Missing(PathBuf),
    /// Pin manifest exists but failed JSON or schema parsing.
    Invalid {
        /// Path to the malformed pin manifest.
        path: PathBuf,
        /// Human-readable parse error detail.
        error: String,
    },
}

/// Parsed `catalog/defaults.json` (or `defaults` block inside `catalog/extensions.jsonc`).
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DefaultsManifest {
    /// Manifest format version.
    #[serde(default = "default_version")]
    #[garde(skip)]
    pub version: u32,
    /// Ordered default capability module IDs included when `useDefaults` is true.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub capabilities: Vec<String>,
    /// Default UX preset (`crisp`, `retina`, or `default`).
    #[serde(default = "default_ux_preset")]
    #[garde(skip)]
    pub ux: UxPreset,
}

fn default_version() -> u32 {
    1
}

const fn default_ux_preset() -> UxPreset {
    UxPreset::Crisp
}

/// Lifecycle status of an extension in `catalog/extensions.json` or `catalog/extensions.jsonc`.
///
/// Unrecognized status strings are rejected fail-closed at raw DTO deserialization.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionStatus {
    /// Actively referenced by one or more modules.
    Active,
    /// Replaced by a newer active extension (`replacedBy`).
    Superseded,
    /// Removed from the Marketplace (e.g., HTTP 404).
    Removed,
    /// Security-compromised extension requiring unconditional Step 0 uninstall.
    Compromised,
    /// Retired/unmaintained extension no longer included in default profiles.
    Retired,
}

impl ExtensionStatus {
    /// Returns the canonical lowercase string label of this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Removed => "removed",
            Self::Compromised => "compromised",
            Self::Retired => "retired",
        }
    }
}

impl fmt::Display for ExtensionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Discriminated lifecycle view of an [`ExtensionRecord`], pairing [`Self::Superseded`]
/// directly with its optional replacement extension ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ExtensionLifecycle {
    /// Actively referenced by one or more packs/modules.
    Active,
    /// Replaced by a newer active extension (`replacedBy`).
    Superseded {
        /// Replacement extension ID declared by `replacedBy` (non-empty when present).
        #[serde(rename = "replacedBy", skip_serializing_if = "Option::is_none")]
        replaced_by: Option<String>,
    },
    /// Removed from the Marketplace (e.g., HTTP 404).
    Removed,
    /// Security-compromised extension requiring unconditional Step 0 uninstall.
    Compromised,
    /// Retired/unmaintained extension no longer included in default profiles.
    Retired,
}

/// Built-in VS Code feature that supersedes a third-party extension in `catalog/extensions.jsonc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BuiltinSupersession {
    /// Name or description of the built-in VS Code feature that makes the extension redundant.
    pub feature: String,
    /// VS Code baseline version that introduced the built-in replacement (for example `"1.150.0"`).
    pub since_version: String,
}

/// Maintainer vetting metadata recorded for an extension admitted to shipped packs.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExtensionVettingRecord {
    /// Verified publisher identifier (`publisher`).
    pub publisher: String,
    /// SPDX or upstream license identifier reported by the registry/manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Maintenance posture (`"active"`, `"maintained"`, `"low-activity"`, `"archived"`).
    pub maintenance_status: String,
    /// Registries on which the extension was observed (`"marketplace"`, `"open-vsx"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde_as(as = "DefaultOnNull")]
    pub registries: Vec<String>,
    /// Known incident or security advisory references, when applicable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde_as(as = "DefaultOnNull")]
    pub known_incidents: Vec<String>,
    /// Optional RFC 3339 or ISO date when the vetting record was last reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<String>,
}

/// Individual extension entry in `catalog/extensions.json` or `catalog/extensions.jsonc`.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ExtensionRecord {
    /// Expected lowercase publisher prefix matching the segment before `.`.
    #[garde(length(min = 1))]
    pub publisher: String,
    /// Logical extension group (must appear in [`GROUP_ORDER`] when active).
    #[serde(default = "default_group")]
    #[garde(skip)]
    pub group: String,
    /// Lifecycle status.
    #[garde(skip)]
    pub status: ExtensionStatus,
    /// Whether the extension ships a universal platform-independent VSIX.
    #[serde(default)]
    #[garde(skip)]
    pub universal: bool,
    /// Active replacement ID when `status == superseded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub replaced_by: Option<String>,
    /// Child extensions installed as part of an extension pack.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub pack_members: Vec<String>,
    /// Theme labels contributed by theme extensions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub theme_labels: Vec<String>,
    /// Optional human-readable maintainer notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub notes: Option<String>,
    /// Exact versions known to be compromised (version-scoped Step 0 removal; empty means
    /// all versions when `status == compromised`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub compromised_versions: Vec<String>,
    /// Primary security advisory URL or identifier confirming a compromise/impersonation record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub advisory: Option<String>,
    /// Official extension identifier imitated by a confirmed impersonator record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub impersonates: Option<String>,
    /// Built-in VS Code feature that supersedes this extension (planned as unwanted when installed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub superseded_by_builtin: Option<BuiltinSupersession>,
    /// Vetting metadata supporting pack admission reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub vetting: Option<ExtensionVettingRecord>,
}

impl ExtensionRecord {
    /// Returns the discriminated [`ExtensionLifecycle`] pairing `Superseded` with its
    /// non-empty `replaced_by` target.
    #[must_use]
    pub fn lifecycle(&self) -> ExtensionLifecycle {
        match self.status {
            ExtensionStatus::Active => ExtensionLifecycle::Active,
            ExtensionStatus::Superseded => ExtensionLifecycle::Superseded {
                replaced_by: self
                    .replaced_by
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
            },
            ExtensionStatus::Removed => ExtensionLifecycle::Removed,
            ExtensionStatus::Compromised => ExtensionLifecycle::Compromised,
            ExtensionStatus::Retired => ExtensionLifecycle::Retired,
        }
    }

    /// Returns `true` when this catalog record requires Step 0 uninstall for an installed
    /// extension at `installed_version`.
    ///
    /// - `status == removed`: always `true` (unconditional removal).
    /// - `status == compromised` with empty [`Self::compromised_versions`]: always `true`
    ///   (identifier compromised outright).
    /// - Non-empty [`Self::compromised_versions`] (whether `status == compromised` or
    ///   `status == active` for a single compromised historical release): `true` only when
    ///   `installed_version` matches one of the listed compromised versions.
    #[must_use]
    pub fn requires_step0_removal(&self, installed_version: Option<&str>) -> bool {
        if self.status == ExtensionStatus::Removed {
            return true;
        }
        if !self.compromised_versions.is_empty() {
            return installed_version
                .is_some_and(|ver| self.compromised_versions.iter().any(|cv| cv == ver));
        }
        self.status == ExtensionStatus::Compromised
    }

    /// Returns `true` when this record declares a compromise (outright or version-scoped) and
    /// carries a non-empty primary [`Self::advisory`] reference, or when no compromise is declared.
    #[must_use]
    pub fn has_valid_compromise_advisory(&self) -> bool {
        let is_compromise =
            self.status == ExtensionStatus::Compromised || !self.compromised_versions.is_empty();
        if !is_compromise {
            return true;
        }
        self.advisory
            .as_deref()
            .is_some_and(|adv| !adv.trim().is_empty())
    }

    /// Returns `true` when this extension is superseded by a built-in VS Code feature.
    #[must_use]
    pub const fn is_superseded_by_builtin(&self) -> bool {
        self.superseded_by_builtin.is_some()
    }
}

fn default_group() -> String {
    "General".to_string()
}

/// Parsed `catalog/extensions.json`.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtensionCatalog {
    /// Manifest format version.
    #[serde(default = "default_version")]
    #[garde(skip)]
    pub version: u32,
    /// Map from extension ID to its lifecycle metadata.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub extensions: BTreeMap<String, ExtensionRecord>,
}

/// Parsed `catalog/publishers.json`.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishersManifest {
    /// Manifest format version.
    #[serde(default = "default_version")]
    #[garde(skip)]
    pub version: u32,
    /// Sorted unique lowercase allowlisted publishers.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub publishers: Vec<String>,
}

/// Validated VSIX download URL stored in an [`ExtensionPin`].
///
/// Production pins from `catalog/extension-pins.json` and `vsp.lock.json` always hold
/// [`Self::Marketplace`]. Offline test fixtures under `ARTAGON_VSCODE_ALLOW_TEST_PIN_URL=1`
/// may hold [`Self::Test`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PinVsixUrl {
    /// Official Visual Studio Marketplace HTTPS VSIX download URL.
    Marketplace(MarketplaceVsixUrl),
    /// Offline test-only loopback `http://` or hostless `file://` download URL.
    Test(VsixDownloadUrl),
}

impl PinVsixUrl {
    /// Parses a VSIX pin URL, preferring [`Self::Marketplace`] and accepting [`Self::Test`]
    /// only when `allow_test_urls` is `true`.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 5`) when the URL fails Marketplace / test URL policy.
    pub fn parse(raw: &str, allow_test_urls: bool) -> Result<Self, TypeError> {
        match MarketplaceVsixUrl::parse(raw) {
            Ok(mp) => Ok(Self::Marketplace(mp)),
            Err(_) if allow_test_urls => VsixDownloadUrl::parse(raw, true).map(Self::Test),
            Err(err) => Err(err),
        }
    }

    /// Returns the original validated URL string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Marketplace(u) => u.as_str(),
            Self::Test(u) => u.as_str(),
        }
    }

    /// Returns `true` when this URL is an official HTTPS Marketplace URL.
    #[must_use]
    pub const fn is_marketplace(&self) -> bool {
        matches!(self, Self::Marketplace(_))
    }

    /// Returns the inner [`MarketplaceVsixUrl`] when this is [`Self::Marketplace`].
    #[must_use]
    pub const fn as_marketplace(&self) -> Option<&MarketplaceVsixUrl> {
        match self {
            Self::Marketplace(u) => Some(u),
            Self::Test(_) => None,
        }
    }
}

impl From<MarketplaceVsixUrl> for PinVsixUrl {
    fn from(url: MarketplaceVsixUrl) -> Self {
        Self::Marketplace(url)
    }
}

impl fmt::Display for PinVsixUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for PinVsixUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Serialize for PinVsixUrl {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

fn serialize_opt_sha256_or_empty<S: serde::Serializer>(
    val: &Option<Sha256Hex>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(val.as_ref().map_or("", Sha256Hex::as_str))
}

fn serialize_opt_pin_url_or_empty<S: serde::Serializer>(
    val: &Option<PinVsixUrl>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(val.as_ref().map_or("", PinVsixUrl::as_str))
}

/// Individual VSIX SHA-256 pin record in `catalog/extension-pins.json` (or mapped from
/// verified universal Tier 1 entries in `vsp.lock.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionPin {
    /// Validated lowercase 64-hex SHA-256 digest of the VSIX archive (`None` only for unhashed
    /// placeholder entries prior to `vsp dev pins --refresh`).
    #[serde(serialize_with = "serialize_opt_sha256_or_empty")]
    pub sha256: Option<Sha256Hex>,
    /// Validated non-empty pinned extension semver version.
    pub version: SemverVersion,
    /// Validated VSIX download URL ([`PinVsixUrl::Marketplace`] in production catalogs;
    /// `None` only for unrefreshed placeholder entries).
    #[serde(serialize_with = "serialize_opt_pin_url_or_empty")]
    pub vsix_url: Option<PinVsixUrl>,
    /// Optional validated RFC 3339 verification timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<Rfc3339Timestamp>,
}

impl ExtensionPin {
    /// Returns the lowercase 64-hex SHA-256 digest string, or `""` when unhashed.
    #[must_use]
    pub fn sha256_str(&self) -> &str {
        self.sha256.as_ref().map_or("", Sha256Hex::as_str)
    }

    /// Returns the VSIX download URL string, or `""` when unset.
    #[must_use]
    pub fn vsix_url_str(&self) -> &str {
        self.vsix_url.as_ref().map_or("", PinVsixUrl::as_str)
    }
}

/// Parsed `catalog/extension-pins.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPinsManifest {
    /// Manifest format version.
    pub version: u32,
    /// Optional explanatory note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether unpinned installs must fail closed.
    pub pin_required: bool,
    /// Pinned extension records indexed by lowercase extension ID.
    pub pins: BTreeMap<String, ExtensionPin>,
}

/// Supported JSON value type declared in [`SettingScopeSpec`] and [`TypedJsonValue`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum JsonValueType {
    /// JSON string (`"string"`).
    String,
    /// JSON boolean (`"boolean"`).
    Boolean,
    /// JSON integer number (`"integer"`).
    Integer,
    /// JSON number (`"number"`).
    Number,
    /// JSON object (`"object"`).
    Object,
    /// JSON array (`"array"`).
    Array,
}

impl JsonValueType {
    /// Returns the canonical lowercase JSON type name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Object => "object",
            Self::Array => "array",
        }
    }

    /// Returns `true` if `value` conforms to this JSON value type.
    #[must_use]
    pub fn matches_value(self, value: &Value) -> bool {
        match self {
            Self::String => value.is_string(),
            Self::Boolean => value.is_boolean(),
            Self::Integer => is_json_integer_value(value),
            Self::Number => value.is_number(),
            Self::Object => value.is_object(),
            Self::Array => value.is_array(),
        }
    }
}

impl fmt::Display for JsonValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns `true` when `val` is a JSON number representing a finite integer.
#[must_use]
pub fn is_json_integer_value(val: &Value) -> bool {
    match val {
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                true
            } else if let Some(f) = n.as_f64() {
                f.is_finite() && f.fract() == 0.0
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Strictly typed JSON value pairing a concrete value with its [`JsonValueType`] so
/// type/value mismatches are unrepresentable by construction.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum TypedJsonValue {
    /// JSON string (`type == "string"`).
    String(String),
    /// JSON boolean (`type == "boolean"`).
    Boolean(bool),
    /// JSON integer (`type == "integer"`).
    Integer(i64),
    /// JSON floating-point number (`type == "number"`).
    Number(f64),
    /// JSON array (`type == "array"`).
    Array(Vec<Value>),
    /// JSON object (`type == "object"`).
    Object(Map<String, Value>),
}

impl TypedJsonValue {
    /// Validates and constructs a [`TypedJsonValue`] from an explicit `(value_type, value)` pair.
    ///
    /// # Errors
    ///
    /// Returns a human-readable mismatch description if `value` does not match `value_type`.
    pub fn from_type_and_value(value_type: JsonValueType, value: Value) -> Result<Self, String> {
        match (value_type, value) {
            (JsonValueType::String, Value::String(s)) => Ok(Self::String(s)),
            (JsonValueType::Boolean, Value::Bool(b)) => Ok(Self::Boolean(b)),
            (JsonValueType::Integer, Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    Ok(Self::Integer(i))
                } else {
                    Err(format!(
                        "expected value {n} does not match declared type 'integer'"
                    ))
                }
            }
            (JsonValueType::Number, Value::Number(n)) => n
                .as_f64()
                .map(Self::Number)
                .ok_or_else(|| format!("expected value {n} is not a finite 'number'")),
            (JsonValueType::Array, Value::Array(items)) => Ok(Self::Array(items)),
            (JsonValueType::Object, Value::Object(map)) => Ok(Self::Object(map)),
            (expected_ty, other) => Err(format!(
                "expected value {other} does not match declared type '{expected_ty}'"
            )),
        }
    }

    /// Returns the [`JsonValueType`] of this value.
    #[must_use]
    pub const fn value_type(&self) -> JsonValueType {
        match self {
            Self::String(_) => JsonValueType::String,
            Self::Boolean(_) => JsonValueType::Boolean,
            Self::Integer(_) => JsonValueType::Integer,
            Self::Number(_) => JsonValueType::Number,
            Self::Array(_) => JsonValueType::Array,
            Self::Object(_) => JsonValueType::Object,
        }
    }

    /// Converts this typed value back into a [`serde_json::Value`].
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        match self {
            Self::String(s) => Value::String(s.clone()),
            Self::Boolean(b) => Value::Bool(*b),
            Self::Integer(i) => Value::Number((*i).into()),
            Self::Number(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
            Self::Array(a) => Value::Array(a.clone()),
            Self::Object(o) => Value::Object(o.clone()),
        }
    }

    /// Returns `true` when `actual` equals this typed value.
    #[must_use]
    pub fn matches_json(&self, actual: &Value) -> bool {
        match (self, actual) {
            (Self::String(a), Value::String(b)) => a == b,
            (Self::Boolean(a), Value::Bool(b)) => a == b,
            (Self::Integer(a), Value::Number(b)) => b.as_i64() == Some(*a),
            (Self::Number(a), Value::Number(b)) => b.as_f64() == Some(*a),
            (Self::Array(a), Value::Array(b)) => a == b,
            (Self::Object(a), Value::Object(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for TypedJsonValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_json_value())
    }
}

/// VS Code configuration scope declared in `catalog/policy.jsonc` / `catalog/setting-scopes.json`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SettingScope {
    /// Workspace-shareable setting (`.vscode/settings.json`).
    Workspace,
    /// User/profile-level setting (`User/settings.json` or profile `settings.json`).
    Profile,
    /// Machine-local setting forbidden in shared workspace fragments.
    Machine,
    /// Application-wide setting applied to VS Code's Default profile.
    Application,
}

impl SettingScope {
    /// Returns the canonical lowercase scope label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Profile => "profile",
            Self::Machine => "machine",
            Self::Application => "application",
        }
    }
}

impl fmt::Display for SettingScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Advisory effective configuration target declared on application-scoped [`SettingScopeSpec`]s.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum EffectiveTarget {
    /// Setting takes effect only in VS Code's built-in Default profile (`"default-profile"`).
    DefaultProfile,
}

impl EffectiveTarget {
    /// Returns the canonical kebab-case effective target label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultProfile => "default-profile",
        }
    }
}

impl fmt::Display for EffectiveTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Individual setting specification in `catalog/policy.jsonc` (`scopes`) or `catalog/setting-scopes.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SettingScopeSpec {
    /// Expected JSON value type (`string`, `boolean`, `integer`, `number`, `object`, `array`).
    #[serde(rename = "type")]
    #[garde(skip)]
    pub value_type: JsonValueType,
    /// VS Code setting scope (`workspace`, `profile`, `machine`, `application`).
    #[garde(skip)]
    pub scope: SettingScope,
    /// Optional allowed string enum values.
    #[serde(rename = "enum", default)]
    #[garde(skip)]
    pub allowed_enum: Option<Vec<String>>,
    /// Whether boolean values are also accepted for string-typed settings.
    #[serde(default)]
    #[garde(skip)]
    pub allow_boolean: bool,
    /// Optional object value type constraint (e.g. [`JsonValueType::Integer`]).
    #[serde(rename = "valueType", default)]
    #[garde(skip)]
    pub nested_value_type: Option<JsonValueType>,
    /// Whether application-scoped keys are permitted in compiled profile fragments.
    #[serde(default)]
    #[garde(skip)]
    pub allow_in_compiled_profile: Option<bool>,
    /// Optional advisory effective target ([`EffectiveTarget::DefaultProfile`]).
    #[serde(default)]
    #[garde(skip)]
    pub effective_target: Option<EffectiveTarget>,
}

/// Parsed `catalog/setting-scopes.json` (or compatibility projection from `catalog/policy.jsonc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingScopesManifest {
    /// Manifest format version.
    pub version: u32,
    /// Target VS Code baseline semantic version.
    pub vscode_version: SemverVersion,
    /// Deprecated or removed VS Code setting keys forbidden across all fragments.
    pub forbidden_keys: Vec<String>,
    /// Regex patterns for denied autonomy keys.
    pub autonomy_deny_patterns: Vec<String>,
    /// Keys forbidden anywhere in configuration regardless of value.
    pub autonomy_deny_presence: Vec<String>,
    /// Setting scope and type rules indexed by key name.
    pub settings: BTreeMap<String, SettingScopeSpec>,
}

/// Category of a composable module under `packs/` or `modules/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModuleKind {
    /// Cross-cutting developer capability (`modules/capabilities/`).
    Capability,
    /// Language or build-system toolchain (`modules/toolchains/`).
    Toolchain,
    /// Display/font/theme UX preset (`modules/ux/`).
    Ux,
}

impl ModuleKind {
    /// Returns the subdirectory name under `modules/` for this kind.
    #[must_use]
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Capability => "capabilities",
            Self::Toolchain => "toolchains",
            Self::Ux => "ux",
        }
    }

    /// Returns the singular lowercase label for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Toolchain => "toolchain",
            Self::Ux => "ux",
        }
    }
}

impl fmt::Display for ModuleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Extensions declared by a pack or `module.json` manifest.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModuleExtensions {
    /// Team-shareable workspace recommendation IDs.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub workspace: Vec<String>,
    /// Profile-scoped extension IDs.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub profile: Vec<String>,
    /// Unwanted/superseded extension IDs suppressed in workspace recommendations.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub unwanted: Vec<String>,
}

/// Relative settings fragment references declared in `module.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModuleSettingsRefs {
    /// Relative path to workspace settings fragment (e.g. `settings.workspace.jsonc`).
    #[serde(default)]
    #[garde(skip)]
    pub workspace: Option<String>,
    /// Relative path to profile settings fragment (e.g. `settings.profile.jsonc`).
    #[serde(default)]
    #[garde(skip)]
    pub profile: Option<String>,
}

/// Rule combination mode for module auto-detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DetectMatchMode {
    /// Module matches when any rule succeeds.
    #[default]
    Any,
    /// Module matches only when every rule succeeds.
    All,
}

/// Validated workspace-relative search directory for [`DetectRule::Glob`] and
/// [`DetectRule::FileAndGrep`].
///
/// Represents either the workspace root (`"."`) or a validated traversal-free [`SafeRelPath`]
/// subdirectory (for example `".github/workflows"` or `"src/main/java"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum DetectSearchDir {
    /// Search from the workspace root (`"."`).
    #[default]
    WorkspaceRoot,
    /// Search from a validated relative subdirectory inside the workspace root.
    Subdir(SafeRelPath),
}

impl DetectSearchDir {
    /// Parses a search directory string (`"."` -> [`Self::WorkspaceRoot`], otherwise a
    /// validated [`SafeRelPath`] rejecting empty paths, absolute paths, and `..` traversal with
    /// exit `5`).
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 5`) if `raw` is not `"."` and fails [`SafeRelPath::try_new`].
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        if raw == "." {
            return Ok(Self::WorkspaceRoot);
        }
        SafeRelPath::try_new(raw).map(Self::Subdir)
    }

    /// Returns the string representation (`"."` or relative subdirectory path).
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::WorkspaceRoot => ".",
            Self::Subdir(p) => p.as_str(),
        }
    }
}

impl fmt::Display for DetectSearchDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for DetectSearchDir {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl JsonSchema for DetectSearchDir {
    fn schema_name() -> Cow<'static, str> {
        "DetectSearchDir".into()
    }

    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::DetectSearchDir").into()
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1
        })
    }
}

/// Individual validated data-driven detection rule inside `packs/*.jsonc` or `module.json`'s
/// `detect.rules[]`.
///
/// Every file/directory path is validated as a non-empty [`SafeRelPath`] (or [`DetectSearchDir`])
/// during two-phase DTO loading so empty paths, absolute paths, and `..` traversals are
/// unrepresentable by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DetectRule {
    /// Matches if a single relative file path exists as a regular file.
    File {
        /// Validated relative file path inside workspace root.
        path: SafeRelPath,
    },
    /// Matches if any of the listed relative paths exists as a regular file.
    AnyFile {
        /// Non-empty list of candidate validated relative file paths.
        paths: Vec<SafeRelPath>,
    },
    /// Matches if all `paths` exist and (when non-empty) at least one `any_extra` file exists.
    AllFiles {
        /// Non-empty list of required validated relative file paths.
        paths: Vec<SafeRelPath>,
        /// Optional extra validated paths where at least one must exist.
        #[serde(default)]
        any_extra: Vec<SafeRelPath>,
    },
    /// Matches if any regular file matching `pattern` exists under `dir` within `max_depth`.
    Glob {
        /// Filename glob pattern (e.g. `*.bats`, `*.yml`).
        pattern: String,
        /// Validated workspace-relative search root (defaults to `"."`).
        dir: DetectSearchDir,
        /// Maximum directory depth (defaults to `3`).
        max_depth: usize,
    },
    /// Matches if `present` is a regular file and `absent` (when specified) does not exist.
    FileAndAbsent {
        /// Validated relative path that must exist as a file.
        present: SafeRelPath,
        /// Optional validated relative path that must NOT exist.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        absent: Option<SafeRelPath>,
    },
    /// Matches if any manifest in `paths` exists AND a file matching `glob` under `search_dir`
    /// contains the literal substring `pattern`.
    FileAndGrep {
        /// Non-empty candidate manifest paths (at least one must exist).
        paths: Vec<SafeRelPath>,
        /// Validated workspace-relative subdirectory to scan (defaults to `"."`).
        search_dir: DetectSearchDir,
        /// Filename glob pattern (defaults to `*`).
        glob: String,
        /// Literal substring to search inside matching files.
        pattern: String,
    },
}

fn default_dot() -> String {
    ".".to_string()
}

fn default_star() -> String {
    "*".to_string()
}

const fn default_glob_depth() -> usize {
    3
}

const fn default_detect_priority() -> u32 {
    50
}

/// Strict Phase 1 wire DTO for a single rule inside `detect.rules[]`.
///
/// Intentionally keeps path fields as raw `String` during `serde::Deserialize` so Phase 2
/// validation maps traversal and absolute paths to [`ErrorClass::Safety`] (exit `5`) instead of
/// collapsing them into exit `4`.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RawDetectRuleDto {
    /// Wire form of [`DetectRule::File`].
    File {
        /// Raw relative path validated into [`SafeRelPath`] in Phase 2.
        #[garde(skip)]
        path: String,
    },
    /// Wire form of [`DetectRule::AnyFile`].
    AnyFile {
        /// Candidate relative paths (must be non-empty).
        #[garde(length(min = 1))]
        paths: Vec<String>,
    },
    /// Wire form of [`DetectRule::AllFiles`].
    AllFiles {
        /// Required relative paths (must be non-empty).
        #[garde(length(min = 1))]
        paths: Vec<String>,
        /// Optional extra relative paths.
        #[serde(default)]
        #[serde_as(as = "DefaultOnNull")]
        #[garde(skip)]
        any_extra: Vec<String>,
    },
    /// Wire form of [`DetectRule::Glob`].
    Glob {
        /// Filename glob pattern.
        #[garde(length(min = 1))]
        pattern: String,
        /// Relative search directory (defaults to `"."`).
        #[serde(default = "default_dot")]
        #[garde(skip)]
        dir: String,
        /// Maximum recursion depth (defaults to `3`).
        #[serde(default = "default_glob_depth")]
        #[garde(skip)]
        max_depth: usize,
    },
    /// Wire form of [`DetectRule::FileAndAbsent`].
    FileAndAbsent {
        /// Relative path that must exist.
        #[garde(skip)]
        present: String,
        /// Optional relative path that must be absent.
        #[serde(default)]
        #[garde(skip)]
        absent: Option<String>,
    },
    /// Wire form of [`DetectRule::FileAndGrep`].
    FileAndGrep {
        /// Candidate manifest paths (must be non-empty).
        #[garde(length(min = 1))]
        paths: Vec<String>,
        /// Relative search directory (defaults to `"."`).
        #[serde(default = "default_dot")]
        #[garde(skip)]
        search_dir: String,
        /// Filename glob pattern (defaults to `"*"`).
        #[serde(default = "default_star")]
        #[garde(length(min = 1))]
        glob: String,
        /// Non-empty literal substring to search.
        #[garde(length(min = 1))]
        pattern: String,
    },
}

/// Strict Phase 1 wire DTO for `detect` inside `packs/*.jsonc` or `module.json`.
#[serde_as]
#[derive(Debug, Clone, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawDetectSpecDto {
    /// Ascending priority order.
    #[serde(default = "default_detect_priority")]
    #[garde(skip)]
    pub priority: u32,
    /// Whether this detector only activates if no primary detector matched.
    #[serde(default)]
    #[garde(skip)]
    pub fallback: bool,
    /// Rule aggregation mode (`any` or `all`).
    #[serde(rename = "match", default)]
    #[garde(skip)]
    pub match_mode: DetectMatchMode,
    /// Module IDs superseded when this detector matches.
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pub supersedes: Vec<String>,
    /// Raw rules validated in Phase 2 into [`DetectRule`].
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pub rules: Vec<RawDetectRuleDto>,
}

/// Validated auto-detection specification inside a pack or `module.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectSpec {
    /// Ascending priority order (lower values evaluate and sort earlier).
    pub priority: u32,
    /// Whether this detector only activates if no primary detector matched.
    pub fallback: bool,
    /// Rule aggregation mode (`any` or `all`).
    #[serde(rename = "match")]
    pub match_mode: DetectMatchMode,
    /// Module IDs superseded when this detector matches.
    pub supersedes: Vec<String>,
    /// Validated rules evaluated against a target workspace directory.
    pub rules: Vec<DetectRule>,
}

impl RawDetectSpecDto {
    /// Validates and converts this raw wire DTO into a domain [`DetectSpec`], recording any
    /// structural (`exit 4`) or unsafe-path (`exit 5`) issues into `acc`.
    #[must_use]
    pub fn into_domain(
        self,
        base_path: &FieldPath,
        acc: &mut ValidationAccumulator,
    ) -> Option<DetectSpec> {
        let initial_len = acc.len();
        if let Err(report) = self.validate() {
            acc.extend_garde_at(
                base_path,
                report,
                ValidationCode::ValueConstraint,
                ErrorClass::Config,
            );
        }

        let rules_path = base_path.with_key("rules");
        let mut rules = Vec::with_capacity(self.rules.len());
        for (idx, raw_rule) in self.rules.into_iter().enumerate() {
            let rule_path = rules_path.with_index(idx);
            if let Some(rule) = convert_raw_detect_rule(raw_rule, &rule_path, acc) {
                rules.push(rule);
            }
        }

        if acc.len() > initial_len {
            None
        } else {
            Some(DetectSpec {
                priority: self.priority,
                fallback: self.fallback,
                match_mode: self.match_mode,
                supersedes: self.supersedes,
                rules,
            })
        }
    }
}

fn convert_safe_rel_list(
    raw_paths: Vec<String>,
    field_path: &FieldPath,
    require_non_empty: bool,
    acc: &mut ValidationAccumulator,
) -> Option<Vec<SafeRelPath>> {
    let before = acc.len();
    if require_non_empty && raw_paths.is_empty() {
        acc.push(
            field_path.clone(),
            ValidationCode::ValueConstraint,
            ErrorClass::Config,
            "detect rule paths must not be empty",
        );
    }
    let mut out = Vec::with_capacity(raw_paths.len());
    for (i, raw) in raw_paths.into_iter().enumerate() {
        match SafeRelPath::try_new(raw) {
            Ok(p) => out.push(p),
            Err(err) => acc.push_type_error(field_path.with_index(i), err),
        }
    }
    (acc.len() == before).then_some(out)
}

fn convert_raw_detect_rule(
    raw: RawDetectRuleDto,
    rule_path: &FieldPath,
    acc: &mut ValidationAccumulator,
) -> Option<DetectRule> {
    match raw {
        RawDetectRuleDto::File { path } => match SafeRelPath::try_new(path) {
            Ok(p) => Some(DetectRule::File { path: p }),
            Err(err) => {
                acc.push_type_error(rule_path.with_key("path"), err);
                None
            }
        },
        RawDetectRuleDto::AnyFile { paths } => {
            let paths = convert_safe_rel_list(paths, &rule_path.with_key("paths"), true, acc)?;
            Some(DetectRule::AnyFile { paths })
        }
        RawDetectRuleDto::AllFiles { paths, any_extra } => {
            let req = convert_safe_rel_list(paths, &rule_path.with_key("paths"), true, acc);
            let extra =
                convert_safe_rel_list(any_extra, &rule_path.with_key("any_extra"), false, acc);
            Some(DetectRule::AllFiles {
                paths: req?,
                any_extra: extra?,
            })
        }
        RawDetectRuleDto::Glob {
            pattern,
            dir,
            max_depth,
        } => {
            let dir = match DetectSearchDir::parse(&dir) {
                Ok(d) => d,
                Err(err) => {
                    acc.push_type_error(rule_path.with_key("dir"), err);
                    return None;
                }
            };
            Some(DetectRule::Glob {
                pattern,
                dir,
                max_depth,
            })
        }
        RawDetectRuleDto::FileAndAbsent { present, absent } => {
            let present_res = SafeRelPath::try_new(present);
            let absent_res = match absent {
                None => Ok(None),
                Some(raw_abs) => SafeRelPath::try_new(raw_abs).map(Some),
            };
            let present_ok = match present_res {
                Ok(p) => Some(p),
                Err(err) => {
                    acc.push_type_error(rule_path.with_key("present"), err);
                    None
                }
            };
            let absent_ok = match absent_res {
                Ok(a) => Some(a),
                Err(err) => {
                    acc.push_type_error(rule_path.with_key("absent"), err);
                    None
                }
            };
            Some(DetectRule::FileAndAbsent {
                present: present_ok?,
                absent: absent_ok?,
            })
        }
        RawDetectRuleDto::FileAndGrep {
            paths,
            search_dir,
            glob,
            pattern,
        } => {
            let paths_ok = convert_safe_rel_list(paths, &rule_path.with_key("paths"), true, acc);
            let dir_ok = match DetectSearchDir::parse(&search_dir) {
                Ok(d) => Some(d),
                Err(err) => {
                    acc.push_type_error(rule_path.with_key("search_dir"), err);
                    None
                }
            };
            Some(DetectRule::FileAndGrep {
                paths: paths_ok?,
                search_dir: dir_ok?,
                glob,
                pattern,
            })
        }
    }
}

/// Validated module manifest (`packs/*.jsonc` or `modules/<kind>/<id>/module.json`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleManifest {
    /// Manifest format version.
    pub version: u32,
    /// Unique module identifier (must equal directory/file basename).
    pub id: String,
    /// Module kind (`capability`, `toolchain`, or `ux`).
    pub kind: ModuleKind,
    /// Human-readable summary of the module.
    pub description: String,
    /// Hard transitive dependencies.
    pub requires: Vec<String>,
    /// Conditional default companions suppressed if excluded or conflicting.
    pub default_with: Vec<String>,
    /// Mutually exclusive module IDs (must be declared symmetrically).
    pub conflicts: Vec<String>,
    /// Declared workspace, profile, and unwanted extensions.
    pub extensions: ModuleExtensions,
    /// Relative paths to JSONC settings fragments.
    pub settings: ModuleSettingsRefs,
    /// Optional relative path to a VS Code `tasks.json` fragment.
    pub tasks: Option<String>,
    /// Optional data-driven workspace detection specification.
    pub detect: Option<DetectSpec>,
}

/// Loaded module manifest together with its resolved directory and parsed fragments.
#[derive(Debug, Clone)]
pub struct ModuleDefinition {
    /// Parsed manifest.
    pub manifest: ModuleManifest,
    /// Physical directory containing the manifest and sibling fragments.
    pub dir: PathBuf,
    /// Parsed workspace settings fragment with `$schema`/`@extends` stripped, if declared.
    pub workspace_settings: Option<Map<String, Value>>,
    /// Parsed profile settings fragment with `$schema`/`@extends` stripped, if declared.
    pub profile_settings: Option<Map<String, Value>>,
    /// Parsed tasks JSON document, if declared.
    pub tasks_doc: Option<Value>,
}

/// Typed scoped overrides (`workspace` and `profile` setting maps) for a [`ProfileRecipe`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScopedOverrides {
    /// Workspace-scoped setting overrides.
    pub workspace: Map<String, Value>,
    /// Profile-scoped setting overrides.
    pub profile: Map<String, Value>,
}

impl ScopedOverrides {
    /// Returns `true` when both `workspace` and `profile` override maps are empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.workspace.is_empty() && self.profile.is_empty()
    }

    /// Parses a raw `overrides` JSON value supporting `{ "workspace": {...}, "profile": {...} }`,
    /// flat profile-override objects `{ "key": val }`, empty objects `{}`, and `null`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable schema error when `overrides`, `overrides.workspace`, or
    /// `overrides.profile` is not a JSON object or `null`.
    pub fn from_raw_value(overrides: Value, context_label: &str) -> Result<Self, String> {
        match overrides {
            Value::Null => Ok(Self::default()),
            Value::Object(mut map) => {
                if map.is_empty() {
                    Ok(Self::default())
                } else if map.contains_key("workspace") || map.contains_key("profile") {
                    let ws = match map.remove("workspace") {
                        None | Some(Value::Null) => Map::new(),
                        Some(Value::Object(m)) => m,
                        Some(_) => {
                            return Err(format!(
                                "{context_label} overrides.workspace must be an object"
                            ));
                        }
                    };
                    let prof = match map.remove("profile") {
                        None | Some(Value::Null) => Map::new(),
                        Some(Value::Object(m)) => m,
                        Some(_) => {
                            return Err(format!(
                                "{context_label} overrides.profile must be an object"
                            ));
                        }
                    };
                    if let Some(extra_key) = map.keys().next() {
                        return Err(format!(
                            "{context_label} overrides has unknown scoped key '{extra_key}' (expected only 'workspace' and 'profile')"
                        ));
                    }
                    Ok(Self {
                        workspace: ws,
                        profile: prof,
                    })
                } else {
                    Ok(Self {
                        workspace: Map::new(),
                        profile: map,
                    })
                }
            }
            _ => Err(format!("{context_label} overrides must be an object")),
        }
    }
}

/// Parsed canonical or user-extended profile recipe (`presets.jsonc` or `profiles/<name>/profile.json`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRecipe {
    /// Recipe format version.
    pub version: u32,
    /// Canonical profile name (matches directory basename or preset key).
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// Whether default capabilities are prepended to root modules.
    pub use_defaults: bool,
    /// Explicitly requested module IDs.
    pub modules: Vec<String>,
    /// Excluded module IDs (can be overridden by CLI `--with`).
    pub exclude_modules: Vec<String>,
    /// Recipe default UX preset (`default`, `crisp`, or `retina`).
    pub ux: UxPreset,
    /// Scoped setting overrides (`workspace` and `profile`).
    pub overrides: ScopedOverrides,
}

impl ProfileRecipe {
    /// Extracts `(workspace_overrides, profile_overrides)` matching `scripts/lib/compiler.sh`.
    #[must_use]
    pub fn split_overrides(&self) -> (Map<String, Value>, Map<String, Value>) {
        (
            self.overrides.workspace.clone(),
            self.overrides.profile.clone(),
        )
    }
}

/// VS Code `extensions.json` element shape (`{ "identifier": { "id": "..." } }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsCodeExtensionEntry {
    /// Nested identifier wrapper required by VS Code profile `extensions.json`.
    pub identifier: VsCodeExtensionIdentifier,
}

/// Nested extension identifier wrapper inside [`VsCodeExtensionEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsCodeExtensionIdentifier {
    /// Extension identifier string (`publisher.name`).
    pub id: String,
}

/// Compiled `.vscode/extensions.json` structure for workspace targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceExtensionsFile {
    /// Ordered, case-insensitively deduplicated workspace extension recommendations.
    pub recommendations: Vec<String>,
    /// Ordered, case-insensitively deduplicated unwanted extension recommendations.
    pub unwanted_recommendations: Vec<String>,
}

/// Ownership identity triple `(key, command, when)` recorded in XDG profile provenance.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct KeybindingIdentity {
    /// Canonicalized default `key` chord (lowercased, single-space separated).
    pub key: String,
    /// Exact VS Code command identifier.
    pub command: String,
    /// Normalized `when` context clause (`""` when omitted).
    #[serde(default)]
    pub when: String,
}

impl KeybindingIdentity {
    /// Constructs a canonical [`KeybindingIdentity`] from raw `(key, command, when)` components.
    #[must_use]
    pub fn new(key: &str, command: &str, when: Option<&str>) -> Self {
        Self {
            key: crate::keybindings::normalize_key_chord(key),
            command: command.trim().to_string(),
            when: when
                .map(crate::keybindings::normalize_when_clause)
                .unwrap_or_default(),
        }
    }

    /// Extracts a [`KeybindingIdentity`] from a JSON object in `keybindings.json`.
    ///
    /// Returns `None` if `val` is not an object with non-empty string `key` and `command`.
    #[must_use]
    pub fn from_json_value(val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        let key = obj.get("key")?.as_str()?;
        let command = obj.get("command")?.as_str()?;
        let when = obj.get("when").and_then(Value::as_str);
        if key.trim().is_empty() || command.trim().is_empty() {
            return None;
        }
        Some(Self::new(key, command, when))
    }
}

/// Single declarative VS Code keybinding entry in `packs/*.jsonc` (`keybindings.profile`)
/// or an exported `.code-profile` bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KeybindingEntry {
    /// Default key chord (for example `"ctrl+alt+f12"` or `"ctrl+shift+d"`).
    pub key: String,
    /// Command identifier (for example `"rust-analyzer.childModules"` or `"-cmd"` with `remove: true`).
    pub command: String,
    /// Context expression scoping when this binding is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// Optional macOS-specific key chord emitted alongside `key` in the same entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// Optional Linux-specific key chord emitted alongside `key` in the same entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<String>,
    /// Optional Windows-specific key chord emitted alongside `key` in the same entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win: Option<String>,
    /// Optional command arguments payload passed to VS Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    /// Explicit removal opt-in required whenever `command` begins with `'-'`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove: bool,
}

impl KeybindingEntry {
    /// Returns the canonical `(key, command, when)` ownership identity for this entry.
    #[must_use]
    pub fn identity(&self) -> KeybindingIdentity {
        KeybindingIdentity::new(&self.key, &self.command, self.when.as_deref())
    }

    /// Serializes this entry into a VS Code `keybindings.json` JSON object (omitting internal
    /// `remove` metadata).
    #[must_use]
    pub fn to_vscode_json_value(&self) -> Value {
        crate::keybindings::keybinding_to_vscode_value(self)
    }
}

/// Exported `.code-profile` bundle JSON structure matching `exports/*.code-profile` byte-for-byte.
///
/// Field declaration order (`name`, `settings`, `extensions`, optional `keybindings`) is
/// intentionally preserved during serialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeProfileBundle {
    /// Canonical profile name.
    pub name: String,
    /// UX-agnostic merged settings object with lexicographically sorted keys.
    pub settings: Map<String, Value>,
    /// Bundle extensions block.
    pub extensions: BundleExtensions,
    /// Managed profile keybindings (omitted when empty so non-keybinding bundles stay unchanged).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keybindings: Vec<KeybindingEntry>,
}

/// Extensions section inside [`CodeProfileBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleExtensions {
    /// Ordered enabled extension IDs.
    pub enabled: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Opus R2-H1: the blocked set has the explicit list, the publishers of compromised
    /// extensions, and the publishers of removed extensions that own no active extension.
    #[test]
    fn blocked_publishers_follow_the_three_rules() {
        let record = |publisher: &str, status: ExtensionStatus| ExtensionRecord {
            publisher: publisher.to_string(),
            group: "General".to_string(),
            status,
            universal: true,
            replaced_by: None,
            pack_members: Vec::new(),
            theme_labels: Vec::new(),
            notes: None,
            compromised_versions: Vec::new(),
            advisory: None,
            impersonates: None,
            superseded_by_builtin: None,
            vetting: None,
        };
        let extensions = ExtensionCatalog {
            version: 1,
            extensions: [
                ("shipped.tool", "shipped", ExtensionStatus::Active),
                ("shipped.old-tool", "shipped", ExtensionStatus::Removed),
                ("gone.tool", "gone", ExtensionStatus::Removed),
                ("Evil.Tool", "evil", ExtensionStatus::Compromised),
                ("evil.other", "evil", ExtensionStatus::Active),
                ("retired.tool", "retired", ExtensionStatus::Retired),
                ("old.tool", "old", ExtensionStatus::Superseded),
            ]
            .into_iter()
            .map(|(id, publisher, status)| (id.to_string(), record(publisher, status)))
            .collect(),
        };

        let blocked = derive_blocked_publishers(&extensions, &[" Listed ".to_string()]);
        let expected: BTreeSet<String> = ["evil", "gone", "listed"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(blocked, expected);

        assert_eq!(extension_publisher("JSCearcy.Rust-Doc"), "jscearcy");
        assert_eq!(extension_publisher("no-dot"), "no-dot");
        assert_eq!(extension_publisher(""), "");
    }

    #[test]
    fn module_id_validation_matches_regex() {
        assert!(is_valid_module_id("core-editor"));
        assert!(is_valid_module_id("0-test"));
        assert!(is_valid_module_id("a"));
        assert!(!is_valid_module_id(""));
        assert!(!is_valid_module_id("-leading"));
        assert!(!is_valid_module_id("UpperCase"));
        assert!(!is_valid_module_id("under_score"));
        assert!(!is_valid_module_id("../escape"));
    }

    #[test]
    fn legacy_profile_resolution_preserves_ai_copilot_invariant() {
        assert_eq!(
            resolve_legacy_profile_name("ai-profile-crisp"),
            Some(("ai-copilot", UxPreset::Crisp))
        );
        assert_eq!(
            resolve_legacy_profile_name("ai-profile-retina"),
            Some(("ai-copilot", UxPreset::Retina))
        );
        assert_eq!(
            resolve_legacy_profile_name("rust-profile-crisp"),
            Some(("rust", UxPreset::Crisp))
        );
        assert_eq!(
            resolve_legacy_profile_name("web-astro-retina"),
            Some(("astro", UxPreset::Retina))
        );
        assert_eq!(
            resolve_legacy_profile_name("java-profile-crisp"),
            Some(("java-maven", UxPreset::Crisp))
        );
        assert_eq!(resolve_legacy_profile_name("rust"), None);
        assert_eq!(resolve_legacy_profile_name("unknown-crisp"), None);
        assert_eq!(LEGACY_BUNDLE_ALIASES.len(), 22);
    }

    #[test]
    fn profile_recipe_split_overrides_handles_nested_and_flat_forms() {
        let nested_ov = ScopedOverrides::from_raw_value(
            json!({
                "workspace": { "a": 1 },
                "profile": { "b": 2 }
            }),
            "test",
        )
        .expect("nested");
        let nested = ProfileRecipe {
            version: 1,
            name: "test".to_string(),
            description: String::new(),
            use_defaults: true,
            modules: Vec::new(),
            exclude_modules: Vec::new(),
            ux: UxPreset::Default,
            overrides: nested_ov,
        };
        let (ws, prof) = nested.split_overrides();
        assert_eq!(ws.get("a"), Some(&json!(1)));
        assert_eq!(prof.get("b"), Some(&json!(2)));

        let flat_ov =
            ScopedOverrides::from_raw_value(json!({ "chat.editor.fontSize": 14 }), "test")
                .expect("flat");
        let flat = ProfileRecipe {
            overrides: flat_ov,
            ..nested
        };
        let (ws2, prof2) = flat.split_overrides();
        assert!(ws2.is_empty());
        assert_eq!(prof2.get("chat.editor.fontSize"), Some(&json!(14)));
    }
}
