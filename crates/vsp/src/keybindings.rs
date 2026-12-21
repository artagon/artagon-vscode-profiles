//! Declarative profile keybindings compilation, `(key, command, when)` ownership identity,
//! toolchain language-scope validation, and conflict detection against VS Code baseline
//! defaults, locked extension manifests, and existing user-written bindings.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::exit_codes::{VspError, VspResult};
use crate::jsonc::parse_jsonc_value;
use crate::model::{KeybindingEntry, KeybindingIdentity, WorkspaceCatalog};

/// Action kind for a planned managed keybinding change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeybindingChangeKind {
    /// Add a missing managed keybinding entry to the profile's `keybindings.json`.
    Add,
    /// Remove a previously managed keybinding entry no longer declared by any selected pack.
    Remove,
}

/// Single keybinding change in a `vsp-plan/v1` preview (`vsp diff` / `vsp sync --dry-run`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeybindingChange {
    /// Target `keybindings.json` path.
    pub file: String,
    /// Planned action (`add` or `remove`).
    pub action: KeybindingChangeKind,
    /// Default key chord.
    pub key: String,
    /// Optional macOS key chord override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// Optional Linux key chord override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<String>,
    /// Optional Windows key chord override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win: Option<String>,
    /// Command identifier.
    pub command: String,
    /// Context expression (`when`), if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// Keybinding conflict detected between a managed pack entry and an existing VS Code default,
/// locked extension contribution, or user-written binding in an overlapping context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeybindingConflict {
    /// Key chord where the conflict occurs.
    pub key: String,
    /// Primary `key` chord of the managed pack entry (`entry.key`), distinguishing multiple
    /// managed entries that share the same `(command, when)` pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_key: Option<String>,
    /// Command declared by the managed pack entry.
    pub managed_command: String,
    /// `when` clause of the managed pack entry, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_when: Option<String>,
    /// Existing command that already binds this key chord.
    pub existing_command: String,
    /// `when` clause of the existing binding, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_when: Option<String>,
    /// Source of the existing binding (`"core"`, `"builtin:<ext>"`, `"extension:<id>"`, or `"user"`).
    pub source: String,
    /// Human-readable conflict summary naming both commands and the source.
    pub message: String,
}

impl KeybindingConflict {
    /// Returns the normalized [`KeybindingIdentity`] of the conflicting managed pack entry.
    #[must_use]
    pub fn managed_identity(&self) -> KeybindingIdentity {
        let primary_key = self.managed_key.as_deref().unwrap_or(&self.key);
        KeybindingIdentity::new(
            primary_key,
            &self.managed_command,
            self.managed_when.as_deref(),
        )
    }
}

/// Normalizes a VS Code keybinding chord for deterministic identity & conflict comparison
/// (ASCII-lowercased, trimmed, single-space separated between chord strokes, normalized `+`
/// modifier spacing).
#[must_use]
pub fn normalize_key_chord(raw: &str) -> String {
    raw.split_whitespace()
        .map(|stroke| {
            stroke
                .split('+')
                .map(|part| part.trim().to_ascii_lowercase())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("+")
        })
        .filter(|stroke| !stroke.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Normalizes a VS Code `when` context clause for deterministic identity comparison
/// (collapses runs of whitespace into single spaces and trims ends).
#[must_use]
pub fn normalize_when_clause(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Compiles managed profile keybindings in topological pack resolution order, deduplicating by
/// `(key, command, when)` identity (later pack wins while preserving first-seen order).
#[must_use]
pub fn compile_profile_keybindings(
    catalog: &WorkspaceCatalog,
    resolved_modules: &[String],
) -> Vec<KeybindingEntry> {
    let mut out: Vec<KeybindingEntry> = Vec::new();
    let mut index_by_id: BTreeMap<KeybindingIdentity, usize> = BTreeMap::new();

    for mod_id in resolved_modules {
        for entry in catalog.keybindings_for_pack(mod_id) {
            let ident = entry.identity();
            if let Some(&idx) = index_by_id.get(&ident) {
                out[idx] = entry.clone();
            } else {
                index_by_id.insert(ident, out.len());
                out.push(entry.clone());
            }
        }
    }

    out
}

/// Parses an existing VS Code `keybindings.json` JSONC document into its top-level array items.
///
/// Empty, whitespace-only, and comment-only JSONC documents yield an empty vector.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if `text` is invalid JSONC or its root is not a JSON array.
pub fn parse_existing_keybindings_array(text: &str, label: &str) -> VspResult<Vec<Value>> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(root) =
        jsonc_parser::cst::CstRootNode::parse(text, &jsonc_parser::ParseOptions::default())
    {
        if root.value().is_none() {
            return Ok(Vec::new());
        }
    }
    let val = parse_jsonc_value(text, label)?;
    match val {
        Value::Array(items) => Ok(items),
        _ => Err(VspError::Operational(format!(
            "{label}: expected a JSON array at document root"
        ))),
    }
}

/// Checks whether a toolchain pack's `when` clause restricts a keybinding to that toolchain's
/// language(s) (Task 8.1 / `keybindings-management` spec).
///
/// Tracks parenthesis depth, rejects empty `||`/`&&` branches and unbalanced parentheses,
/// strips balanced outer parentheses around positive atoms, and never lets negated `!(...)`
/// expressions satisfy language scope.
#[must_use]
pub fn validate_toolchain_when_scope(pack_id: &str, when: &str) -> bool {
    let normalized = normalize_when_clause(when);
    if normalized.is_empty() {
        return false;
    }
    expr_matches_toolchain_scope(pack_id, &normalized)
}

fn expr_matches_toolchain_scope(pack_id: &str, expr: &str) -> bool {
    // Every top-level `||` branch must be language-scoped (a trailing/empty `||` branch or
    // unbalanced parentheses fails closed).
    let Some(clauses) = split_top_level_op(expr, "||") else {
        return false;
    };
    if clauses.is_empty() {
        return false;
    }
    clauses
        .iter()
        .all(|branch| branch_matches_toolchain_scope(pack_id, branch))
}

fn branch_matches_toolchain_scope(pack_id: &str, branch: &str) -> bool {
    let Some(atoms) = split_top_level_op(branch, "&&") else {
        return false;
    };
    if atoms.is_empty() {
        return false;
    }
    // Check direct positive equality conjuncts first.
    let lang_ids = extract_eq_values_from_atoms(&atoms, &["editorLangId", "resourceLangId"]);
    let exts = extract_eq_values_from_atoms(&atoms, &["resourceExtname"]);
    let filenames = extract_eq_values_from_atoms(&atoms, &["resourceFilename"]);
    if scope_values_match_pack(pack_id, &lang_ids, &exts, &filenames) {
        return true;
    }
    // Also allow a positive parenthesized sub-expression (e.g.
    // `(editorLangId == rust || resourceExtname == .rs) && editorTextFocus`),
    // while strictly refusing negated `!(...)` atoms.
    for atom in &atoms {
        let trimmed = atom.trim();
        if trimmed.starts_with('!') {
            continue;
        }
        if trimmed.starts_with('(') {
            if let Some(inner) = strip_balanced_outer_parens(trimmed) {
                if inner != trimmed && expr_matches_toolchain_scope(pack_id, inner) {
                    return true;
                }
            }
        }
    }
    false
}

fn scope_values_match_pack(
    pack_id: &str,
    lang_ids: &[String],
    exts: &[String],
    filenames: &[String],
) -> bool {
    if pack_id == "rust" || pack_id.starts_with("rust-") {
        return lang_ids.iter().any(|v| v.eq_ignore_ascii_case("rust"))
            || exts.iter().any(|v| v.eq_ignore_ascii_case(".rs"));
    }
    if pack_id == "python" || pack_id.starts_with("python-") {
        return lang_ids.iter().any(|v| v.eq_ignore_ascii_case("python"))
            || exts
                .iter()
                .any(|v| v.eq_ignore_ascii_case(".py") || v.eq_ignore_ascii_case(".pyi"));
    }
    if pack_id.starts_with("java") {
        return lang_ids.iter().any(|v| v.eq_ignore_ascii_case("java"))
            || exts.iter().any(|v| v.eq_ignore_ascii_case(".java"));
    }
    if pack_id.starts_with("cpp") {
        return lang_ids
            .iter()
            .any(|v| v.eq_ignore_ascii_case("cpp") || v.eq_ignore_ascii_case("c"))
            || exts.iter().any(|v| {
                matches!(
                    v.to_ascii_lowercase().as_str(),
                    ".c" | ".cc" | ".cpp" | ".cxx" | ".h" | ".hh" | ".hpp" | ".hxx"
                )
            });
    }
    if pack_id.starts_with("ts-") || pack_id == "biome" || pack_id == "astro" {
        return lang_ids.iter().any(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "typescript" | "typescriptreact" | "javascript" | "javascriptreact" | "astro"
            )
        }) || exts.iter().any(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                ".ts" | ".tsx" | ".js" | ".jsx" | ".mjs" | ".cjs" | ".astro"
            )
        });
    }
    if pack_id == "shell" {
        return lang_ids.iter().any(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "shellscript" | "fish" | "bats"
            )
        }) || exts.iter().any(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                ".sh" | ".bash" | ".zsh" | ".fish" | ".bats"
            )
        });
    }
    if pack_id == "markdown" {
        return lang_ids.iter().any(|v| v.eq_ignore_ascii_case("markdown"))
            || exts
                .iter()
                .any(|v| v.eq_ignore_ascii_case(".md") || v.eq_ignore_ascii_case(".markdown"));
    }
    if pack_id == "github-workflows" {
        return lang_ids.iter().any(|v| {
            v.eq_ignore_ascii_case("yaml") || v.eq_ignore_ascii_case("github-actions-workflow")
        }) || exts
            .iter()
            .any(|v| v.eq_ignore_ascii_case(".yml") || v.eq_ignore_ascii_case(".yaml"));
    }

    !lang_ids.is_empty() || !exts.is_empty() || !filenames.is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlatformSlot {
    Mac,
    Linux,
    Win,
}

#[derive(Debug, Clone)]
struct ExistingBinding {
    command: String,
    key: Option<String>,
    mac: Option<String>,
    linux: Option<String>,
    win: Option<String>,
    when: Option<String>,
    source: String,
}

impl ExistingBinding {
    fn effective_chord(&self, slot: PlatformSlot) -> Option<String> {
        // Respect explicit platform guards inside `when` clauses (e.g. `isMac`, `isLinux`, `isWindows`).
        if let Some(when) = &self.when {
            if !when_allows_platform(when, slot) {
                return None;
            }
        }
        let raw = match slot {
            PlatformSlot::Mac => self.mac.as_deref().or(self.key.as_deref()),
            PlatformSlot::Linux => self.linux.as_deref().or(self.key.as_deref()),
            PlatformSlot::Win => self.win.as_deref().or(self.key.as_deref()),
        }?;
        let norm = normalize_key_chord(raw);
        (!norm.is_empty()).then_some(norm)
    }
}

fn managed_effective_chord(entry: &KeybindingEntry, slot: PlatformSlot) -> Option<String> {
    if let Some(when) = &entry.when {
        if !when_allows_platform(when, slot) {
            return None;
        }
    }
    let raw = match slot {
        PlatformSlot::Mac => entry.mac.as_deref().unwrap_or(&entry.key),
        PlatformSlot::Linux => entry.linux.as_deref().unwrap_or(&entry.key),
        PlatformSlot::Win => entry.win.as_deref().unwrap_or(&entry.key),
    };
    let norm = normalize_key_chord(raw);
    (!norm.is_empty()).then_some(norm)
}

fn when_allows_platform(when: &str, slot: PlatformSlot) -> bool {
    let Some(branches) = split_top_level_op(when, "||") else {
        return true;
    };
    if branches.is_empty() {
        return true;
    }
    branches.iter().any(|branch| {
        let Some(atoms) = split_top_level_op(branch, "&&") else {
            return true;
        };
        let tokens: Vec<&str> = atoms
            .iter()
            .filter_map(|a| strip_balanced_outer_parens(a.trim()))
            .collect();
        let has_mac = tokens.contains(&"isMac");
        let has_linux = tokens.contains(&"isLinux");
        let has_win = tokens.contains(&"isWindows");
        let not_mac = tokens.contains(&"!isMac");
        let not_linux = tokens.contains(&"!isLinux");
        let not_win = tokens.contains(&"!isWindows");

        match slot {
            PlatformSlot::Mac => !not_mac && !has_linux && !has_win,
            PlatformSlot::Linux => !not_linux && !has_mac && !has_win,
            PlatformSlot::Win => !not_win && !has_mac && !has_linux,
        }
    })
}

/// Determines whether two VS Code `when` context clauses can match the same editor state.
///
/// Conservative (may treat complex unknown expressions as overlapping), while accurately
/// distinguishing disjoint language scopes (`editorLangId == rust` vs `editorLangId == python`),
/// disjoint file extensions, direct boolean negations (`foo` vs `!foo`), and custom-editor
/// focus contexts (`markdownEditorFocus` vs non-markdown languages).
#[must_use]
pub fn when_clauses_overlap(a: Option<&str>, b: Option<&str>) -> bool {
    let Some(a_raw) = a.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let Some(b_raw) = b.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };

    let Some(branches_a) = split_top_level_op(a_raw, "||") else {
        return true;
    };
    let Some(branches_b) = split_top_level_op(b_raw, "||") else {
        return true;
    };
    for ba in &branches_a {
        for bb in &branches_b {
            if conjunctions_overlap(ba, bb) {
                return true;
            }
        }
    }
    false
}

fn conjunctions_overlap(a: &str, b: &str) -> bool {
    let Some(atoms_a_vec) = split_top_level_op(a, "&&") else {
        return true;
    };
    let Some(atoms_b_vec) = split_top_level_op(b, "&&") else {
        return true;
    };

    // 1. Disjoint language IDs.
    let langs_a = extract_eq_values_from_atoms(&atoms_a_vec, &["editorLangId", "resourceLangId"]);
    let langs_b = extract_eq_values_from_atoms(&atoms_b_vec, &["editorLangId", "resourceLangId"]);
    if !langs_a.is_empty()
        && !langs_b.is_empty()
        && !langs_a
            .iter()
            .any(|la| langs_b.iter().any(|lb| la.eq_ignore_ascii_case(lb)))
    {
        return false;
    }

    // 2. Disjoint file extensions.
    let exts_a = extract_eq_values_from_atoms(&atoms_a_vec, &["resourceExtname"]);
    let exts_b = extract_eq_values_from_atoms(&atoms_b_vec, &["resourceExtname"]);
    if !exts_a.is_empty()
        && !exts_b.is_empty()
        && !exts_a
            .iter()
            .any(|ea| exts_b.iter().any(|eb| ea.eq_ignore_ascii_case(eb)))
    {
        return false;
    }

    // 3. Markdown custom-editor focus cannot overlap a non-markdown editorLangId.
    let has_md_focus = |atoms: &[String]| {
        atoms.iter().any(|raw| {
            let Some(t) = strip_balanced_outer_parens(raw.trim()) else {
                return false;
            };
            t == "markdownEditorFocus"
                || t.starts_with("activeCustomEditorId == 'vscode.markdown.")
                || t.starts_with("activeCustomEditorId == \"vscode.markdown.")
        })
    };
    if has_md_focus(&atoms_a_vec)
        && !langs_b.is_empty()
        && !langs_b.iter().any(|l| l.eq_ignore_ascii_case("markdown"))
    {
        return false;
    }
    if has_md_focus(&atoms_b_vec)
        && !langs_a.is_empty()
        && !langs_a.iter().any(|l| l.eq_ignore_ascii_case("markdown"))
    {
        return false;
    }

    // 4. Direct boolean negation (`tok` vs `!tok`) across top-level `&&` atoms.
    let atoms_a: BTreeSet<&str> = atoms_a_vec
        .iter()
        .filter_map(|s| strip_balanced_outer_parens(s.trim()))
        .collect();
    let atoms_b: BTreeSet<&str> = atoms_b_vec
        .iter()
        .filter_map(|s| strip_balanced_outer_parens(s.trim()))
        .collect();
    for atom in &atoms_a {
        if let Some(pos) = atom.strip_prefix('!') {
            let pos = strip_balanced_outer_parens(pos.trim()).unwrap_or(pos.trim());
            if atoms_b.contains(pos) {
                return false;
            }
        } else {
            let neg = format!("!{atom}");
            if atoms_b.contains(neg.as_str()) {
                return false;
            }
        }
    }

    true
}

/// Strips redundant balanced outer parentheses around `expr`, returning `None` if parentheses
/// are unbalanced anywhere inside `expr`.
fn strip_balanced_outer_parens(expr: &str) -> Option<&str> {
    let mut current = expr.trim();
    loop {
        if !has_balanced_parens(current) {
            return None;
        }
        if current.starts_with('(') && current.ends_with(')') && outer_parens_wrap_all(current) {
            current = current[1..current.len() - 1].trim();
        } else {
            return Some(current);
        }
    }
}

fn has_balanced_parens(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in s.chars() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0 && in_quote.is_none()
}

fn outer_parens_wrap_all(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut iter = s.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && iter.peek().is_some() {
                    return false;
                }
                if depth < 0 {
                    return false;
                }
            }
            _ => {
                if idx == 0 {
                    return false;
                }
            }
        }
    }
    depth == 0
}

/// Splits `expr` on top-level occurrences of `op` (`"||"` or `"&&"`) at parenthesis depth 0
/// outside quoted strings. Returns `None` on unbalanced parentheses or empty branches
/// (e.g. trailing `"a || "` or `"a && && b"`).
fn split_top_level_op(expr: &str, op: &str) -> Option<Vec<String>> {
    let unwrapped = strip_balanced_outer_parens(expr)?;
    if unwrapped.is_empty() {
        return None;
    }
    let bytes = unwrapped.as_bytes();
    let op_bytes = op.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                in_quote = Some(b);
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                i += 1;
            }
            _ if depth == 0 && bytes[i..].starts_with(op_bytes) => {
                let seg = unwrapped[start..i].trim();
                if seg.is_empty() {
                    return None;
                }
                parts.push(seg.to_string());
                i += op_bytes.len();
                start = i;
            }
            _ => {
                i += 1;
            }
        }
    }
    if depth != 0 || in_quote.is_some() {
        return None;
    }
    let tail = unwrapped[start..].trim();
    if tail.is_empty() {
        return None;
    }
    parts.push(tail.to_string());
    Some(parts)
}

fn extract_eq_values_from_atoms(atoms: &[String], keys: &[&str]) -> Vec<String> {
    let mut vals = Vec::new();
    for raw_atom in atoms {
        let trimmed = raw_atom.trim();
        // Negated atoms (`!(editorLangId == rust)`, `!editorLangId`) never satisfy a positive equality.
        if trimmed.starts_with('!') {
            continue;
        }
        let Some(unwrapped) = strip_balanced_outer_parens(trimmed) else {
            continue;
        };
        if unwrapped.starts_with('!') {
            continue;
        }
        let Some((lhs, rhs)) = unwrapped.split_once("==") else {
            continue;
        };
        // Reject `===` or nested `==` ambiguities by trimming cleanly and matching exact lhs key.
        let lhs = lhs.trim();
        if !keys.contains(&lhs) {
            continue;
        }
        let rhs_trimmed = rhs.trim();
        // Ensure no trailing operators remain inside this atom (e.g. unparenthesized `||`).
        if rhs_trimmed.contains("||") || rhs_trimmed.contains("&&") {
            continue;
        }
        let cleaned = rhs_trimmed
            .trim_matches('\'')
            .trim_matches('"')
            .trim()
            .to_string();
        if !cleaned.is_empty() {
            vals.push(cleaned);
        }
    }
    vals
}

/// Detects conflicts between `desired` managed keybindings and:
/// 1. Baseline VS Code default keybindings (`catalog.settings_inventory.default_keybindings`),
/// 2. Locked extension `contributes.keybindings` for extensions enabled in the target profile, and
/// 3. Existing user-written entries in the profile's `keybindings.json`.
///
/// Removal entries (`entry.remove` / `command.starts_with('-')`) never trigger conflicts because
/// they explicitly unbind a command.
#[must_use]
pub fn detect_keybinding_conflicts(
    catalog: &WorkspaceCatalog,
    enabled_ext_ids: &[String],
    existing_entries: &[Value],
    previously_managed: &[KeybindingIdentity],
    desired: &[KeybindingEntry],
) -> Vec<KeybindingConflict> {
    if desired.is_empty() {
        return Vec::new();
    }

    let mut baselines: Vec<ExistingBinding> = Vec::new();

    if let Some(inv) = &catalog.settings_inventory {
        for kb in &inv.default_keybindings {
            if kb.command.starts_with('-') {
                continue;
            }
            baselines.push(ExistingBinding {
                command: kb.command.clone(),
                key: kb.key.clone(),
                mac: kb.mac.clone(),
                linux: kb.linux.clone(),
                win: kb.win.clone(),
                when: kb.when.clone(),
                source: kb.source.clone(),
            });
        }

        let enabled_lc: BTreeSet<String> = enabled_ext_ids
            .iter()
            .map(|id| id.to_ascii_lowercase())
            .collect();
        for ext_id in &enabled_lc {
            if let Some(ext_rec) = inv.extensions.get(ext_id) {
                for kb in &ext_rec.keybindings {
                    if kb.command.starts_with('-') {
                        continue;
                    }
                    baselines.push(ExistingBinding {
                        command: kb.command.clone(),
                        key: kb.key.clone(),
                        mac: kb.mac.clone(),
                        linux: kb.linux.clone(),
                        win: kb.win.clone(),
                        when: kb.when.clone(),
                        source: format!("extension:{ext_id}"),
                    });
                }
            }
        }
    }

    let prev_managed_set: BTreeSet<&KeybindingIdentity> = previously_managed.iter().collect();
    let desired_id_set: BTreeSet<KeybindingIdentity> =
        desired.iter().map(KeybindingEntry::identity).collect();

    for raw in existing_entries {
        let Some(obj) = raw.as_object() else {
            continue;
        };
        let Some(ident) = KeybindingIdentity::from_json_value(raw) else {
            continue;
        };
        if ident.command.starts_with('-') {
            continue;
        }
        // Skip entries owned by vsp (either from a prior sync or matching a desired identity).
        if prev_managed_set.contains(&ident) || desired_id_set.contains(&ident) {
            continue;
        }
        baselines.push(ExistingBinding {
            command: ident.command,
            key: obj.get("key").and_then(Value::as_str).map(str::to_string),
            mac: obj.get("mac").and_then(Value::as_str).map(str::to_string),
            linux: obj.get("linux").and_then(Value::as_str).map(str::to_string),
            win: obj.get("win").and_then(Value::as_str).map(str::to_string),
            when: obj.get("when").and_then(Value::as_str).map(str::to_string),
            source: "user".to_string(),
        });
    }

    let mut conflicts = Vec::new();
    let mut seen: BTreeSet<(String, KeybindingIdentity, String, String)> = BTreeSet::new();

    for entry in desired {
        if entry.remove || entry.command.starts_with('-') {
            continue;
        }
        let managed_ident = entry.identity();
        for existing in &baselines {
            if existing.command == entry.command {
                continue;
            }
            if !when_clauses_overlap(entry.when.as_deref(), existing.when.as_deref()) {
                continue;
            }
            let matching_chord = [PlatformSlot::Mac, PlatformSlot::Linux, PlatformSlot::Win]
                .into_iter()
                .find_map(|slot| {
                    let mc = managed_effective_chord(entry, slot)?;
                    let ec = existing.effective_chord(slot)?;
                    (mc == ec).then_some(mc)
                });
            let Some(chord) = matching_chord else {
                continue;
            };

            let dedup_key = (
                chord.clone(),
                managed_ident.clone(),
                existing.command.clone(),
                existing.source.clone(),
            );
            if !seen.insert(dedup_key) {
                continue;
            }
            let message = format!(
                "keybinding conflict on '{}': managed command '{}' conflicts with existing '{}' (source: {})",
                chord, entry.command, existing.command, existing.source
            );
            conflicts.push(KeybindingConflict {
                key: chord,
                managed_key: Some(entry.key.clone()),
                managed_command: entry.command.clone(),
                managed_when: entry.when.clone(),
                existing_command: existing.command.clone(),
                existing_when: existing.when.clone(),
                source: existing.source.clone(),
                message,
            });
        }
    }

    conflicts
}

/// Computes planned [`KeybindingChange`]s and [`KeybindingConflict`]s for a target profile's
/// `keybindings.json`.
///
/// Entries that conflict with an existing user-written binding (`source == "user"`) are NOT
/// scheduled as additions so `vsp` reports the conflict instead of overriding the user's binding.
/// Exclusion is keyed on the full [`KeybindingIdentity`] (`key`, `command`, `when`) so another
/// managed chord for the same `(command, when)` is unaffected.
#[must_use]
pub fn diff_profile_keybindings(
    file_label: &str,
    catalog: &WorkspaceCatalog,
    enabled_ext_ids: &[String],
    existing_entries: &[Value],
    previously_managed: &[KeybindingIdentity],
    desired: &[KeybindingEntry],
) -> (Vec<KeybindingChange>, Vec<KeybindingConflict>) {
    let conflicts = detect_keybinding_conflicts(
        catalog,
        enabled_ext_ids,
        existing_entries,
        previously_managed,
        desired,
    );

    let user_conflicted_ids: BTreeSet<KeybindingIdentity> = conflicts
        .iter()
        .filter(|c| c.source == "user")
        .map(KeybindingConflict::managed_identity)
        .collect();

    let existing_ids: BTreeSet<KeybindingIdentity> = existing_entries
        .iter()
        .filter_map(KeybindingIdentity::from_json_value)
        .collect();
    let desired_ids: BTreeSet<KeybindingIdentity> =
        desired.iter().map(KeybindingEntry::identity).collect();

    let mut changes = Vec::new();

    for entry in desired {
        let ident = entry.identity();
        if user_conflicted_ids.contains(&ident) {
            continue;
        }
        if !existing_ids.contains(&ident) {
            changes.push(KeybindingChange {
                file: file_label.to_string(),
                action: KeybindingChangeKind::Add,
                key: entry.key.clone(),
                mac: entry.mac.clone(),
                linux: entry.linux.clone(),
                win: entry.win.clone(),
                command: entry.command.clone(),
                when: entry.when.clone(),
            });
        }
    }

    for prev in previously_managed {
        if !desired_ids.contains(prev) && existing_ids.contains(prev) {
            changes.push(KeybindingChange {
                file: file_label.to_string(),
                action: KeybindingChangeKind::Remove,
                key: prev.key.clone(),
                mac: None,
                linux: None,
                win: None,
                command: prev.command.clone(),
                when: (!prev.when.is_empty()).then(|| prev.when.clone()),
            });
        }
    }

    (changes, conflicts)
}

/// Filters `desired` to exclude entries whose [`KeybindingIdentity`] conflicts with existing
/// user-written bindings so non-`--strict` sync never shadows a user's binding.
#[must_use]
pub fn filter_user_conflicting_entries(
    desired: &[KeybindingEntry],
    conflicts: &[KeybindingConflict],
) -> Vec<KeybindingEntry> {
    let user_conflicted_ids: BTreeSet<KeybindingIdentity> = conflicts
        .iter()
        .filter(|c| c.source == "user")
        .map(KeybindingConflict::managed_identity)
        .collect();

    desired
        .iter()
        .filter(|e| !user_conflicted_ids.contains(&e.identity()))
        .cloned()
        .collect()
}

/// Serializes a [`KeybindingEntry`] into its VS Code `keybindings.json` object representation
/// (omitting internal `remove` metadata and empty optional fields).
#[must_use]
pub fn keybinding_to_vscode_value(entry: &KeybindingEntry) -> Value {
    let mut obj = Map::new();
    obj.insert("key".to_string(), Value::String(entry.key.clone()));
    if let Some(mac) = &entry.mac {
        obj.insert("mac".to_string(), Value::String(mac.clone()));
    }
    if let Some(linux) = &entry.linux {
        obj.insert("linux".to_string(), Value::String(linux.clone()));
    }
    if let Some(win) = &entry.win {
        obj.insert("win".to_string(), Value::String(win.clone()));
    }
    obj.insert("command".to_string(), Value::String(entry.command.clone()));
    if let Some(when) = &entry.when {
        obj.insert("when".to_string(), Value::String(when.clone()));
    }
    if let Some(args) = &entry.args {
        obj.insert("args".to_string(), args.clone());
    }
    Value::Object(obj)
}
