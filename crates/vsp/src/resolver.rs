//! DAG module resolver, deterministic settings/extensions/tasks compiler,
//! `.code-profile` exporter, deterministic `dev dist` generator, and golden SHA-256
//! snapshot/diff compiler.
//!
//! Mirrors `scripts/lib/module-resolver.sh`, `scripts/lib/compiler.sh`, and
//! `scripts/export-profiles.sh` so resolved profiles and bundles achieve 100%
//! byte-for-byte parity with tracked artifacts.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::skip_serializing_none;
use sha2::{Digest, Sha256};

use crate::exit_codes::{VspError, VspResult};
use crate::model::{
    is_valid_module_id, AiMode, BundleExtensions, CodeProfileBundle, ExtensionStatus,
    KeybindingEntry, ModuleKind, ProfileRecipe, UxPreset, VsCodeExtensionEntry,
    VsCodeExtensionIdentifier, WorkspaceCatalog, WorkspaceExtensionsFile, COMPILER_UNION_KEYS,
};
use crate::provenance::write_file_atomic;
use crate::types::ExtensionId;

/// Case-insensitive extension identifier key preferring validated [`ExtensionId`] and falling
/// back to an ASCII-lowercased string for synthetic fixtures.
///
/// Ordering and equality strictly match [`str`] so [`Borrow<str>`] zero-clone lookups are sound.
#[derive(Debug, Clone)]
enum NormalizedExtKey {
    Valid(ExtensionId),
    Fallback(String),
}

impl NormalizedExtKey {
    fn parse(raw: &str) -> Self {
        match ExtensionId::try_new(raw) {
            Ok(id) => Self::Valid(id),
            Err(_) => Self::Fallback(raw.to_ascii_lowercase()),
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Valid(id) => id.as_str(),
            Self::Fallback(s) => s.as_str(),
        }
    }
}

impl PartialEq for NormalizedExtKey {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for NormalizedExtKey {}

impl PartialOrd for NormalizedExtKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NormalizedExtKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Borrow<str> for NormalizedExtKey {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

fn ext_set_contains(set: &BTreeSet<NormalizedExtKey>, raw: &str) -> bool {
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        return set.contains(raw);
    }
    let key = NormalizedExtKey::parse(raw);
    set.contains(key.as_str())
}

fn ext_set_insert(set: &mut BTreeSet<NormalizedExtKey>, raw: &str) -> bool {
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) && set.contains(raw) {
        return false;
    }
    set.insert(NormalizedExtKey::parse(raw))
}

/// Scope selector when compiling module settings fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsScope {
    /// Only `settings.workspace.jsonc` fragments.
    Workspace,
    /// Only `settings.profile.jsonc` fragments.
    Profile,
    /// Both workspace and profile fragments (workspace first, then profile per module).
    Both,
}

/// Task command prefix mode matching `compiler_compile_tasks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtkTaskMode {
    /// Portable plain commands (default for team-shareable workspaces).
    Plain,
    /// Prefix shell commands with `rtk ` when not already prefixed.
    Rtk,
}

/// Inputs to [`resolve_modules`].
#[derive(Debug, Clone, Default)]
pub struct ResolveRequest {
    /// Base root modules (defaults + recipe/detected modules).
    pub roots: Vec<String>,
    /// Recipe-level exclusions (can be overridden by `cli_with`).
    pub recipe_excludes: Vec<String>,
    /// Explicit CLI `--with` additions.
    pub cli_with: Vec<String>,
    /// Explicit CLI `--without` exclusions.
    pub cli_without: Vec<String>,
}

/// Result of writing (or planning in `--dry-run` mode) `.code-profile` bundles and `SHA256SUMS`.
#[derive(Debug, Clone)]
pub struct DistReport {
    /// Destination directory where bundles and `SHA256SUMS` were written or planned.
    pub out_dir: PathBuf,
    /// Canonical bundle filenames written or planned.
    pub canonical_bundles: Vec<String>,
    /// Materialized legacy alias bundle filenames written or planned.
    pub alias_bundles: Vec<String>,
    /// Path to the generated `SHA256SUMS` manifest.
    pub sha256sums_path: PathBuf,
    /// Ordered `(sha256_hex, filename)` entries recorded in `SHA256SUMS`.
    pub checksums: Vec<(String, String)>,
}

impl DistReport {
    /// Returns all destination file paths that this export/dist run writes (or would write
    /// under `dry_run = true`): canonical bundles, legacy alias bundles, and `SHA256SUMS`.
    #[must_use]
    pub fn planned_paths(&self) -> Vec<PathBuf> {
        let mut paths =
            Vec::with_capacity(self.canonical_bundles.len() + self.alias_bundles.len() + 1);
        for fname in &self.canonical_bundles {
            paths.push(self.out_dir.join(fname));
        }
        for fname in &self.alias_bundles {
            paths.push(self.out_dir.join(fname));
        }
        paths.push(self.sha256sums_path.clone());
        paths
    }
}

/// Personal additions that [`export_profiles_with_additions`] applies to one profile bundle.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BundleAdditions {
    /// Settings merged into the bundle as the last layer.
    pub settings: Map<String, Value>,
    /// Extension IDs appended to the bundle `extensions.enabled` list.
    pub extensions: Vec<String>,
}

/// Resolves a module selection into a deterministic, parent-first ordered list of module IDs.
///
/// Enforces:
/// 1. Valid module ID syntax and non-contradictory `--with`/`--without`.
/// 2. Transitive `requires[]` closure with cycle detection and excluded-dependency rejection.
/// 3. Fixed-point conditional `defaultWith[]` expansion (suppressed on exclusion or conflict).
/// 4. Pairwise symmetric `conflicts[]` rejection.
/// 5. Deterministic total sort key ordering followed by a parent-first DFS pass.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] (exit `4`) on unknown module IDs, invalid ID syntax,
/// cycles, excluded required dependencies, or conflicting module selections.
pub fn resolve_modules(catalog: &WorkspaceCatalog, req: &ResolveRequest) -> VspResult<Vec<String>> {
    let roots = split_csv_items_borrowed(&req.roots);
    let recipe_excludes = split_csv_items_borrowed(&req.recipe_excludes);
    let cli_with = split_csv_items_borrowed(&req.cli_with);
    let cli_without = split_csv_items_borrowed(&req.cli_without);

    resolve_modules_core(catalog, &roots, &recipe_excludes, &cli_with, &cli_without)
}

fn resolve_modules_core<'cat>(
    catalog: &'cat WorkspaceCatalog,
    roots: &[&str],
    recipe_excludes: &[&str],
    cli_with: &[&str],
    cli_without: &[&str],
) -> VspResult<Vec<String>> {
    for &item in cli_with {
        if cli_without.contains(&item) {
            return Err(VspError::UsageOrConfig(format!(
                "contradictory selection: '{item}' passed in both --with and --without"
            )));
        }
    }

    // Unified effective exclusion set: (recipe_excludes + cli_without) - cli_with.
    let mut eff_excluded: Vec<&str> = Vec::with_capacity(recipe_excludes.len() + cli_without.len());
    for &item in recipe_excludes {
        if cli_with.contains(&item) {
            continue;
        }
        push_unique_str(&mut eff_excluded, item);
    }
    for &item in cli_without {
        push_unique_str(&mut eff_excluded, item);
    }

    for &item in &eff_excluded {
        if !is_valid_module_id(item) {
            return Err(VspError::UsageOrConfig(format!(
                "invalid excluded module id '{item}'"
            )));
        }
    }

    // Combine roots (minus eff_excluded) + cli_with.
    let mut initial: Vec<&str> = Vec::with_capacity(roots.len() + cli_with.len());
    for &item in roots {
        if eff_excluded.contains(&item) {
            continue;
        }
        push_unique_str(&mut initial, item);
    }
    for &item in cli_with {
        push_unique_str(&mut initial, item);
    }

    // Phase 1: Transitive requires[] DFS borrowing &'cat str directly from `catalog`.
    let mut visiting: Vec<&'cat str> = Vec::new();
    let mut visited: Vec<&'cat str> = Vec::new();
    for &item in &initial {
        visiting.clear();
        dfs_visit(
            catalog,
            item,
            &mut visiting,
            None,
            &eff_excluded,
            &mut visited,
        )?;
    }

    // Phase 2: Fixed-point conditional defaultWith[] expansion.
    let mut snapshot: Vec<&'cat str> = Vec::new();
    let mut closure: Vec<&'cat str> = Vec::new();
    loop {
        let mut added = false;
        snapshot.clear();
        snapshot.extend_from_slice(&visited);
        for &mod_id in &snapshot {
            let def = catalog
                .modules
                .get(mod_id)
                .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{mod_id}'")))?;
            for comp in &def.manifest.default_with {
                if can_add_default_companion(
                    catalog,
                    comp,
                    &visited,
                    &eff_excluded,
                    &mut visiting,
                    &mut closure,
                ) {
                    visiting.clear();
                    dfs_visit(
                        catalog,
                        comp,
                        &mut visiting,
                        Some(mod_id),
                        &eff_excluded,
                        &mut visited,
                    )?;
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }

    // Phase 3: Pairwise symmetric conflict check.
    for &m1 in &visited {
        let def1 = catalog
            .modules
            .get(m1)
            .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{m1}'")))?;
        for m2 in &def1.manifest.conflicts {
            if visited.contains(&m2.as_str()) {
                return Err(VspError::UsageOrConfig(format!(
                    "conflicting modules selected: '{m1}' conflicts with '{m2}' (resolve with --without <id>)"
                )));
            }
        }
    }

    // Phase 4: Deterministic total order preserving parent-first invariant.
    let mut keyed: Vec<(u8, u32, &'cat str)> = Vec::with_capacity(visited.len());
    for &mod_id in &visited {
        keyed.push(module_sort_key(catalog, mod_id)?);
    }
    keyed.sort_unstable();

    let mut ordered: Vec<&'cat str> = Vec::with_capacity(visited.len());
    for (_, _, seed) in keyed {
        visiting.clear();
        dfs_visit(
            catalog,
            seed,
            &mut visiting,
            None,
            &eff_excluded,
            &mut ordered,
        )?;
    }

    Ok(ordered.into_iter().map(str::to_string).collect())
}

/// Resolves a canonical profile recipe (`profiles/<name>/profile.json`) with optional
/// `--with`, `--without`, `--ux`, and `--ai` adjustments.
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] if `profile_name` does not exist in the catalog,
/// or [`VspError::UsageOrConfig`] on DAG resolution failures.
pub fn resolve_profile_recipe(
    catalog: &WorkspaceCatalog,
    profile_name: &str,
    cli_with: &[String],
    cli_without: &[String],
    ux_override: Option<UxPreset>,
    ai_mode: Option<AiMode>,
) -> VspResult<Vec<String>> {
    let recipe = catalog.profiles.get(profile_name).ok_or_else(|| {
        VspError::TargetMissing(format!("unknown profile recipe '{profile_name}'"))
    })?;

    let mut roots: Vec<&str> = Vec::with_capacity(
        usize::from(recipe.use_defaults) * catalog.defaults.capabilities.len()
            + recipe.modules.len()
            + 1,
    );
    if recipe.use_defaults {
        roots.extend(catalog.defaults.capabilities.iter().map(String::as_str));
    }
    roots.extend(recipe.modules.iter().map(String::as_str));

    let effective_ux = ux_override.unwrap_or(recipe.ux);
    if effective_ux != UxPreset::Default {
        roots.push(effective_ux.as_str());
    }

    // Recipe excludes are already split module IDs; only CLI `--with`/`--without` may carry CSV.
    let recipe_excludes: Vec<&str> = recipe.exclude_modules.iter().map(String::as_str).collect();
    let mut effective_with = split_csv_items_borrowed(cli_with);
    let mut effective_without = split_csv_items_borrowed(cli_without);
    apply_ai_mode_to_borrowed_lists(ai_mode, &mut effective_with, &mut effective_without);

    resolve_modules_core(
        catalog,
        &roots,
        &recipe_excludes,
        &effective_with,
        &effective_without,
    )
}

fn apply_ai_mode_to_borrowed_lists<'a>(
    ai_mode: Option<AiMode>,
    cli_with: &mut Vec<&'a str>,
    cli_without: &mut Vec<&'a str>,
) {
    match ai_mode {
        Some(AiMode::Full) => {
            push_unique_str(cli_with, "ai-agents");
            push_unique_str(cli_without, "ai-copilot");
        }
        Some(AiMode::Copilot) => {
            push_unique_str(cli_with, "ai-copilot");
            push_unique_str(cli_without, "ai-agents");
        }
        Some(AiMode::Off) => {
            push_unique_str(cli_without, "ai-agents");
            push_unique_str(cli_without, "ai-copilot");
        }
        None => {}
    }
}

/// Applies `--ai full|copilot|off` adjustments to `--with` and `--without` module lists.
pub fn apply_ai_mode_to_lists(
    ai_mode: Option<AiMode>,
    cli_with: &mut Vec<String>,
    cli_without: &mut Vec<String>,
) {
    match ai_mode {
        Some(AiMode::Full) => {
            push_unique(cli_with, "ai-agents");
            push_unique(cli_without, "ai-copilot");
        }
        Some(AiMode::Copilot) => {
            push_unique(cli_with, "ai-copilot");
            push_unique(cli_without, "ai-agents");
        }
        Some(AiMode::Off) => {
            push_unique(cli_without, "ai-agents");
            push_unique(cli_without, "ai-copilot");
        }
        None => {}
    }
}

/// Deep-merges two JSON values at key `key` using the exact semantics of `compiler.sh`:
/// - Object + Object: recursive merge
/// - Array + Array for keys in [`COMPILER_UNION_KEYS`]: order-preserving set union
/// - Everything else: right-hand replacement (`rhs`).
#[must_use]
pub fn merge_json_value(key: &str, lhs: Value, rhs: Value) -> Value {
    match (lhs, rhs) {
        (Value::Object(mut a), Value::Object(b)) => {
            for (sub_k, sub_v) in b {
                match a.remove(&sub_k) {
                    Some(prev) => {
                        let merged = merge_json_value(&sub_k, prev, sub_v);
                        a.insert(sub_k, merged);
                    }
                    None => {
                        a.insert(sub_k, sub_v);
                    }
                }
            }
            Value::Object(a)
        }
        (Value::Array(mut a), Value::Array(b)) if COMPILER_UNION_KEYS.contains(&key) => {
            for elem in b {
                if !a.contains(&elem) {
                    a.push(elem);
                }
            }
            Value::Array(a)
        }
        (_, rhs_val) => rhs_val,
    }
}

/// Merges a JSON object `overlay` into `target` using [`merge_json_value`].
pub fn merge_json_object_into(target: &mut Map<String, Value>, overlay: Map<String, Value>) {
    for (k, v) in overlay {
        match target.remove(&k) {
            Some(prev) => {
                let merged = merge_json_value(&k, prev, v);
                target.insert(k, merged);
            }
            None => {
                target.insert(k, v);
            }
        }
    }
}

/// Performs a pure recursive object merge (`jq`'s `$a * $b`) where arrays overwrite.
#[must_use]
pub fn recursive_object_multiply(
    lhs: &Map<String, Value>,
    rhs: &Map<String, Value>,
) -> Map<String, Value> {
    let mut out = lhs.clone();
    for (k, v) in rhs {
        match (out.get_mut(k), v) {
            (Some(Value::Object(a_sub)), Value::Object(b_sub)) => {
                let merged = recursive_object_multiply(a_sub, b_sub);
                *a_sub = merged;
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Compiles settings across resolved modules for the specified [`SettingsScope`],
/// applying an optional override map last.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if any module ID in `resolved_modules` is unknown.
pub fn compile_settings(
    catalog: &WorkspaceCatalog,
    scope: SettingsScope,
    resolved_modules: &[String],
    override_map: Option<&Map<String, Value>>,
) -> VspResult<Map<String, Value>> {
    let mut acc = Map::new();

    for mod_id in resolved_modules {
        let def = catalog
            .modules
            .get(mod_id)
            .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{mod_id}'")))?;

        if matches!(scope, SettingsScope::Workspace | SettingsScope::Both) {
            if let Some(ws) = &def.workspace_settings {
                merge_json_object_into(&mut acc, ws.clone());
            }
        }
        if matches!(scope, SettingsScope::Profile | SettingsScope::Both) {
            if let Some(prof) = &def.profile_settings {
                merge_json_object_into(&mut acc, prof.clone());
            }
        }
    }

    if let Some(ov) = override_map {
        let mut clean_ov = ov.clone();
        clean_ov.remove("$schema");
        clean_ov.remove("@extends");
        if !clean_ov.is_empty() {
            merge_json_object_into(&mut acc, clean_ov);
        }
    }

    Ok(acc)
}

/// Compiles canonical UX-agnostic merged profile settings from a pre-resolved module list.
///
/// Merges `workspace` + `profile` fragments, applies combined recipe overrides, and strips
/// all managed UX keys without re-running DAG recipe resolution.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if any module ID in `resolved_modules` is unknown.
pub fn compile_canonical_profile_settings_from_resolved(
    catalog: &WorkspaceCatalog,
    recipe: &ProfileRecipe,
    resolved_modules: &[String],
) -> VspResult<Map<String, Value>> {
    let (ov_ws, ov_prof) = recipe.split_overrides();
    let combined_ov = recursive_object_multiply(&ov_ws, &ov_prof);
    let mut merged = compile_settings(
        catalog,
        SettingsScope::Both,
        resolved_modules,
        Some(&combined_ov),
    )?;
    for ux_key in catalog.ux_managed_keys() {
        merged.remove(&ux_key);
    }
    Ok(merged)
}

/// Compiles canonical UX-agnostic merged profile settings matching `_merged/<name>.json`.
///
/// Resolves the recipe with `ux = default`, merges `workspace` + `profile` fragments,
/// applies combined recipe overrides, and strips all 15 symmetric managed UX keys.
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] if the profile does not exist, or
/// [`VspError::UsageOrConfig`] if resolution fails.
pub fn compile_canonical_profile_settings(
    catalog: &WorkspaceCatalog,
    profile_name: &str,
) -> VspResult<Map<String, Value>> {
    let recipe = catalog.profiles.get(profile_name).ok_or_else(|| {
        VspError::TargetMissing(format!("unknown profile recipe '{profile_name}'"))
    })?;
    let resolved = resolve_profile_recipe(
        catalog,
        profile_name,
        &[],
        &[],
        Some(UxPreset::Default),
        None,
    )?;
    compile_canonical_profile_settings_from_resolved(catalog, recipe, &resolved)
}

/// Compiles profile extensions in exact resolved-module order (`workspace[]` then `profile[]`),
/// case-insensitively deduplicated, matching `profiles/<name>/extensions.json`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if any resolved module ID is unknown.
pub fn compile_profile_extensions(
    catalog: &WorkspaceCatalog,
    resolved_modules: &[String],
) -> VspResult<Vec<VsCodeExtensionEntry>> {
    let mut seen: BTreeSet<NormalizedExtKey> = BTreeSet::new();
    let mut out: Vec<VsCodeExtensionEntry> = Vec::new();

    for mod_id in resolved_modules {
        let def = catalog
            .modules
            .get(mod_id)
            .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{mod_id}'")))?;
        for ext_id in def
            .manifest
            .extensions
            .workspace
            .iter()
            .chain(def.manifest.extensions.profile.iter())
        {
            if ext_set_insert(&mut seen, ext_id) {
                out.push(VsCodeExtensionEntry {
                    identifier: VsCodeExtensionIdentifier { id: ext_id.clone() },
                });
            }
        }
    }

    Ok(out)
}

/// Compiles workspace recommendations and unwanted recommendations matching
/// `compiler_compile_extensions workspace` in `scripts/lib/compiler.sh`.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if any resolved module ID is unknown.
pub fn compile_workspace_extensions(
    catalog: &WorkspaceCatalog,
    resolved_modules: &[String],
) -> VspResult<WorkspaceExtensionsFile> {
    let mut rec_seen: BTreeSet<NormalizedExtKey> = BTreeSet::new();
    let mut recs: Vec<String> = Vec::new();

    let mut unw_seen: BTreeSet<NormalizedExtKey> = BTreeSet::new();
    let mut unwanted: Vec<String> = Vec::new();

    for mod_id in resolved_modules {
        let def = catalog
            .modules
            .get(mod_id)
            .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{mod_id}'")))?;

        for ext_id in &def.manifest.extensions.workspace {
            if ext_set_insert(&mut rec_seen, ext_id) {
                recs.push(ext_id.clone());
            }
        }

        let is_ws_active = !def.manifest.extensions.workspace.is_empty()
            || def.manifest.settings.workspace.is_some();
        if is_ws_active {
            for ext_id in &def.manifest.extensions.unwanted {
                if ext_set_insert(&mut unw_seen, ext_id) {
                    unwanted.push(ext_id.clone());
                }
            }
        }
    }

    let recommendations: Vec<String> = recs
        .into_iter()
        .filter(|r| !ext_set_contains(&unw_seen, r))
        .collect();

    Ok(WorkspaceExtensionsFile {
        recommendations,
        unwanted_recommendations: unwanted,
    })
}

/// Orders extension IDs deterministically by the catalog's effective group order while
/// preserving relative order within each group.
#[must_use]
pub fn order_extensions_by_group(catalog: &WorkspaceCatalog, ids: &[String]) -> Vec<String> {
    let mut ordered = Vec::with_capacity(ids.len());
    let mut placed = vec![false; ids.len()];

    for grp in catalog.effective_group_order() {
        for (idx, id) in ids.iter().enumerate() {
            if !placed[idx] && catalog.extension_group(id).eq_ignore_ascii_case(grp) {
                ordered.push(id.clone());
                placed[idx] = true;
            }
        }
    }
    for (idx, id) in ids.iter().enumerate() {
        if !placed[idx] {
            ordered.push(id.clone());
        }
    }
    ordered
}

/// Compiles `tasks.json` across resolved modules, merging tasks by `.label`.
///
/// Returns `Ok(None)` when no resolved module contributes a tasks file.
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if any resolved module ID is unknown.
pub fn compile_tasks(
    catalog: &WorkspaceCatalog,
    mode: RtkTaskMode,
    resolved_modules: &[String],
) -> VspResult<Option<Value>> {
    let mut tasks: Vec<Value> = Vec::new();
    let mut any_file = false;

    for mod_id in resolved_modules {
        let def = catalog
            .modules
            .get(mod_id)
            .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{mod_id}'")))?;
        if let Some(doc) = &def.tasks_doc {
            any_file = true;
            if let Some(arr) = doc.get("tasks").and_then(Value::as_array) {
                for task in arr {
                    let label = task.get("label").and_then(Value::as_str);
                    if let Some(lbl) = label {
                        if let Some(pos) = tasks
                            .iter()
                            .position(|t| t.get("label").and_then(Value::as_str) == Some(lbl))
                        {
                            tasks[pos] = task.clone();
                        } else {
                            tasks.push(task.clone());
                        }
                    } else {
                        tasks.push(task.clone());
                    }
                }
            }
        }
    }

    if !any_file {
        return Ok(None);
    }

    if mode == RtkTaskMode::Rtk {
        for task in &mut tasks {
            if let Some(obj) = task.as_object_mut() {
                if let Some(cmd) = obj.get("command").and_then(Value::as_str) {
                    if !cmd.starts_with("rtk ") {
                        let prefixed = format!("rtk {cmd}");
                        obj.insert("command".to_string(), Value::String(prefixed));
                    }
                }
            }
        }
    }

    let mut root = Map::new();
    root.insert("version".to_string(), Value::String("2.0.0".to_string()));
    root.insert("tasks".to_string(), Value::Array(tasks));
    Ok(Some(Value::Object(root)))
}

/// Compiles a deterministic UX-agnostic [`CodeProfileBundle`] for a canonical profile
/// using a single DAG recipe resolution pass.
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] if the profile does not exist, or
/// [`VspError::UsageOrConfig`] on resolution error.
pub fn compile_code_profile_bundle(
    catalog: &WorkspaceCatalog,
    profile_name: &str,
) -> VspResult<CodeProfileBundle> {
    let recipe = catalog.profiles.get(profile_name).ok_or_else(|| {
        VspError::TargetMissing(format!("unknown profile recipe '{profile_name}'"))
    })?;
    let resolved = resolve_profile_recipe(
        catalog,
        profile_name,
        &[],
        &[],
        Some(UxPreset::Default),
        None,
    )?;
    let settings = compile_canonical_profile_settings_from_resolved(catalog, recipe, &resolved)?;
    let ext_entries = compile_profile_extensions(catalog, &resolved)?;
    let enabled = ext_entries
        .into_iter()
        .map(|entry| entry.identifier.id)
        .collect();
    let keybindings = crate::keybindings::compile_profile_keybindings(catalog, &resolved);

    Ok(CodeProfileBundle {
        name: profile_name.to_string(),
        settings,
        extensions: BundleExtensions { enabled },
        keybindings,
    })
}

/// Formats any serializable value as canonical 2-space pretty JSON with a single trailing `\n`.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if JSON serialization fails.
pub fn to_canonical_json_string<T: serde::Serialize>(value: &T) -> VspResult<String> {
    let mut s = serde_json::to_string_pretty(value)
        .map_err(|err| VspError::Operational(format!("JSON serialization error: {err}")))?;
    s.push('\n');
    Ok(s)
}

/// Computes the lowercase 64-character hex SHA-256 digest of a byte slice.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Emits deterministic `.code-profile` bundles for the requested profiles (or all 15
/// canonical profiles when `names` is empty) plus an `LC_ALL=C` sorted `SHA256SUMS` file.
///
/// Legacy profile names (such as `ai-profile-crisp`) resolve to their canonical profile
/// (`ai-copilot`).
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] if a requested profile name does not exist, or
/// [`VspError::Operational`] on filesystem errors.
pub fn export_profiles(
    catalog: &WorkspaceCatalog,
    names: &[String],
    out_dir: &Path,
    include_legacy_aliases: bool,
) -> VspResult<DistReport> {
    export_profiles_with_options(
        catalog,
        names,
        out_dir,
        include_legacy_aliases,
        &BTreeMap::new(),
        false,
    )
}

/// Same as [`export_profiles`], and also applies [`BundleAdditions`] to the bundle of each
/// profile named in `additions` (profile name -> additions).
///
/// The personal user configuration supplies `additions` for custom user profiles. Settings
/// are merged as the last layer, so a personal override of a managed UX key is kept in the
/// bundle. Extension IDs that the resolved packs already provide are not duplicated
/// (case-insensitive).
///
/// # Errors
///
/// Returns [`VspError::TargetMissing`] if a requested profile name does not exist, or
/// [`VspError::Operational`] on filesystem errors.
pub fn export_profiles_with_additions(
    catalog: &WorkspaceCatalog,
    names: &[String],
    out_dir: &Path,
    include_legacy_aliases: bool,
    additions: &BTreeMap<String, BundleAdditions>,
) -> VspResult<DistReport> {
    export_profiles_with_options(
        catalog,
        names,
        out_dir,
        include_legacy_aliases,
        additions,
        false,
    )
}

/// Exports or previews (when `dry_run == true`) `.code-profile` bundles and `SHA256SUMS`.
///
/// All requested profile names are validated and every bundle is compiled in memory BEFORE
/// touching the filesystem. When `dry_run` is `true`, performs ZERO directory creations and
/// ZERO file writes while returning the complete planned [`DistReport`] (including planned
/// bundle names, checksums, and [`DistReport::planned_paths`]).
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`): a requested profile name does not exist.
/// - [`VspError::SafetyRefusal`] (exit `5`): `include_legacy_aliases` is `true` and
///   `out_dir` already contains stale or unmanaged `.code-profile` files.
/// - [`VspError::Operational`] (exit `1`): compilation or filesystem error.
pub fn export_profiles_with_options(
    catalog: &WorkspaceCatalog,
    names: &[String],
    out_dir: &Path,
    include_legacy_aliases: bool,
    additions: &BTreeMap<String, BundleAdditions>,
    dry_run: bool,
) -> VspResult<DistReport> {
    // 1. Validate all requested profile names BEFORE any filesystem side effects.
    let target_profiles: Vec<String> = if names.is_empty() {
        catalog.profiles.keys().cloned().collect()
    } else {
        let mut selected = Vec::new();
        for raw in names {
            let canonical = catalog
                .resolve_alias(raw)
                .map_or_else(|| raw.clone(), |(canonical, _)| canonical);
            if !catalog.profiles.contains_key(&canonical) {
                return Err(VspError::TargetMissing(format!("unknown profile '{raw}'")));
            }
            push_unique(&mut selected, &canonical);
        }
        selected
    };

    // 2. Compile every bundle and legacy alias in memory before touching disk.
    let mut emitted_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut canonical_bundles = Vec::new();
    let mut alias_bundles = Vec::new();

    for profile in &target_profiles {
        let mut bundle = compile_code_profile_bundle(catalog, profile)?;
        if let Some(extra) = additions.get(profile) {
            merge_json_object_into(&mut bundle.settings, extra.settings.clone());
            if !extra.extensions.is_empty() {
                let mut seen: BTreeSet<NormalizedExtKey> = bundle
                    .extensions
                    .enabled
                    .iter()
                    .map(|id| NormalizedExtKey::parse(id))
                    .collect();
                for id in &extra.extensions {
                    if ext_set_insert(&mut seen, id) {
                        bundle.extensions.enabled.push(id.clone());
                    }
                }
            }
        }
        let json = to_canonical_json_string(&bundle)?;
        let bytes = json.into_bytes();
        let fname = format!("{profile}.code-profile");
        canonical_bundles.push(fname.clone());
        emitted_files.push((fname, bytes));
    }

    if include_legacy_aliases {
        for (alias_file, canonical_file) in catalog.bundle_alias_pairs() {
            if let Some((_, canonical_bytes)) = emitted_files
                .iter()
                .find(|(name, _)| name == &canonical_file)
            {
                let alias_bytes = canonical_bytes.clone();
                alias_bundles.push(alias_file.clone());
                emitted_files.push((alias_file, alias_bytes));
            }
        }
    }

    // 3. Inspect existing destination inventory without creating `out_dir` yet.
    if out_dir.exists() && !out_dir.is_dir() {
        return Err(VspError::Operational(format!(
            "output path is not a directory: {}",
            out_dir.display()
        )));
    }
    let existing_bundles = if out_dir.is_dir() {
        list_code_profile_files(out_dir)?
    } else {
        Vec::new()
    };

    if include_legacy_aliases {
        // A full distribution must not depend on the history of a reused directory. A
        // `.code-profile` file that this run does not produce (for example a removed
        // preset) would be shipped without a checksum, so the run is refused. vsp does not
        // delete files that it did not write.
        let stale: Vec<&String> = existing_bundles
            .iter()
            .filter(|name| !emitted_files.iter().any(|(emitted, _)| emitted == *name))
            .collect();
        if !stale.is_empty() {
            return Err(VspError::SafetyRefusal(format!(
                "distribution directory {} contains {} stale or unmanaged .code-profile file(s) that this run does not produce: {}; remove them or use an empty directory",
                out_dir.display(),
                stale.len(),
                stale.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            )));
        }
    }

    // 4. Build the full checksum inventory in memory before mutating disk.
    let mut inventory: BTreeMap<String, Vec<u8>> = emitted_files
        .iter()
        .map(|(name, bytes)| (name.clone(), bytes.clone()))
        .collect();
    if !include_legacy_aliases {
        for name in existing_bundles {
            if inventory.contains_key(&name) {
                continue;
            }
            let path = out_dir.join(&name);
            let bytes = fs::read(&path).map_err(|err| {
                VspError::Operational(format!("failed to read {}: {err}", path.display()))
            })?;
            inventory.insert(name, bytes);
        }
    }

    let mut checksums = Vec::with_capacity(inventory.len());
    let mut sums_buf = String::new();
    for (fname, bytes) in &inventory {
        let digest = sha256_hex(bytes);
        sums_buf.push_str(&digest);
        sums_buf.push_str("  ");
        sums_buf.push_str(fname);
        sums_buf.push('\n');
        checksums.push((digest, fname.clone()));
    }

    let sha256sums_path = out_dir.join("SHA256SUMS");

    // 5. Commit to disk only when `dry_run` is false.
    if !dry_run {
        fs::create_dir_all(out_dir).map_err(|err| {
            VspError::Operational(format!(
                "failed to create output directory {}: {err}",
                out_dir.display()
            ))
        })?;

        for (fname, bytes) in &emitted_files {
            write_file_atomic(&out_dir.join(fname), bytes, 0o644, false)?;
        }
        write_file_atomic(&sha256sums_path, sums_buf.as_bytes(), 0o644, false)?;
    }

    Ok(DistReport {
        out_dir: out_dir.to_path_buf(),
        canonical_bundles,
        alias_bundles,
        sha256sums_path,
        checksums,
    })
}

/// Filename of the deterministic `extensions.allowed` policy fragment written by `vsp dev dist`.
pub const EXTENSIONS_ALLOWED_FILENAME: &str = "extensions-allowed.json";

/// Core first-party VS Code publishers allowed at publisher granularity in `extensions-allowed.json`.
///
/// Active extensions from all other publishers are emitted with exact locked version arrays
/// (`["<version>"]`) derived from `vsp.lock.json` (or `true` when unlocked Tier 3).
pub const CORE_ALLOWED_PUBLISHERS: &[&str] = &[
    "github",
    "microsoft",
    "ms-azuretools",
    "ms-dotnettools",
    "ms-python",
    "ms-toolsai",
    "ms-vscode",
    "vscode",
];

/// Compiles a deterministic VS Code `extensions.allowed` JSON settings fragment from the
/// catalog's publisher allow-list, blocked publishers, and `vsp.lock.json`.
///
/// Follows the VS Code `1.151` `extensions.allowed` schema:
/// - `"*": false` (default-deny unlisted extensions)
/// - Blocked publishers and compromised/removed extensions mapped to `false`
/// - Core first-party active publishers ([`CORE_ALLOWED_PUBLISHERS`]) mapped to `true`
/// - Non-core active extensions mapped to `["<locked_version>"]` when pinned in `vsp.lock.json`,
///   or `true` when unlocked (Tier 3).
///
/// This fragment is emitted solely by `vsp dev dist` for opt-in administrator review and is
/// never written into user or workspace `settings.json`.
#[must_use]
pub fn compile_extensions_allowed_fragment(catalog: &WorkspaceCatalog) -> Value {
    let mut allowed = Map::new();
    allowed.insert("*".to_string(), Value::Bool(false));

    let mut blocked_pubs: BTreeSet<String> = catalog
        .blocked_publishers
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    for rec in catalog.extensions.extensions.values() {
        if rec.status == ExtensionStatus::Compromised && rec.compromised_versions.is_empty() {
            blocked_pubs.insert(rec.publisher.to_ascii_lowercase());
        }
    }
    for pub_id in &blocked_pubs {
        allowed.insert(pub_id.clone(), Value::Bool(false));
    }

    let mut core_active_pubs: BTreeSet<String> = BTreeSet::new();
    for rec in catalog.extensions.extensions.values() {
        if rec.status == ExtensionStatus::Active {
            let pub_lc = rec.publisher.to_ascii_lowercase();
            if CORE_ALLOWED_PUBLISHERS.contains(&pub_lc.as_str()) && !blocked_pubs.contains(&pub_lc)
            {
                core_active_pubs.insert(pub_lc);
            }
        }
    }
    for pub_id in &core_active_pubs {
        allowed.insert(pub_id.clone(), Value::Bool(true));
    }

    for (raw_id, rec) in &catalog.extensions.extensions {
        let id_lc = raw_id.to_ascii_lowercase();
        let pub_lc = rec.publisher.to_ascii_lowercase();
        if rec.status == ExtensionStatus::Removed
            || (rec.status == ExtensionStatus::Compromised && rec.compromised_versions.is_empty())
            || blocked_pubs.contains(&pub_lc)
        {
            allowed.insert(id_lc, Value::Bool(false));
            continue;
        }
        if rec.status != ExtensionStatus::Active {
            continue;
        }
        let is_core = core_active_pubs.contains(&pub_lc);
        if is_core && rec.compromised_versions.is_empty() {
            continue;
        }
        let locked_version = catalog
            .lockfile
            .as_ref()
            .and_then(|lf| lf.extensions.get(&id_lc))
            .and_then(|entry| entry.version())
            .map(|v| v.as_str().to_string());
        if let Some(ver) = locked_version {
            allowed.insert(id_lc, Value::Array(vec![Value::String(ver)]));
        } else {
            allowed.insert(id_lc, Value::Bool(true));
        }
    }

    let mut root = Map::new();
    root.insert("extensions.allowed".to_string(), Value::Object(allowed));
    Value::Object(root)
}

/// Serializes [`compile_extensions_allowed_fragment`] as canonical deterministic UTF-8 JSON bytes
/// with a trailing newline.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if canonical JSON serialization fails.
pub fn compile_extensions_allowed_bytes(catalog: &WorkspaceCatalog) -> VspResult<Vec<u8>> {
    let doc = compile_extensions_allowed_fragment(catalog);
    Ok(to_canonical_json_string(&doc)?.into_bytes())
}

/// Builds or previews (when `dry_run == true`) the full deterministic release distribution
/// in `out_dir`: all canonical `.code-profile` bundles + materialized legacy `.code-profile`
/// alias files + `LC_ALL=C` sorted `SHA256SUMS` + deterministic `extensions-allowed.json`
/// policy fragment (kept separate from `SHA256SUMS` and the 37 `.code-profile` bundles).
///
/// When `dry_run` is `true`, performs ZERO directory creations and ZERO file writes.
///
/// # Errors
///
/// Returns [`VspError`] if compilation, stale-file validation, or filesystem output fails.
pub fn build_dist_with_options(
    catalog: &WorkspaceCatalog,
    out_dir: &Path,
    dry_run: bool,
) -> VspResult<DistReport> {
    let report =
        export_profiles_with_options(catalog, &[], out_dir, true, &BTreeMap::new(), dry_run)?;
    if !dry_run {
        let allowed_bytes = compile_extensions_allowed_bytes(catalog)?;
        write_file_atomic(
            &out_dir.join(EXTENSIONS_ALLOWED_FILENAME),
            &allowed_bytes,
            0o644,
            false,
        )?;
    }
    Ok(report)
}

/// Builds the full deterministic release distribution in `out_dir`:
/// 15 canonical `.code-profile` bundles + 22 materialized legacy `.code-profile`
/// alias files + `LC_ALL=C` sorted `SHA256SUMS`.
///
/// # Errors
///
/// Returns [`VspError`] if compilation or filesystem output fails.
pub fn build_dist(catalog: &WorkspaceCatalog, out_dir: &Path) -> VspResult<DistReport> {
    build_dist_with_options(catalog, out_dir, false)
}

/// Repository-relative path to the canonical golden SHA-256 fixture.
pub const GOLDEN_FIXTURE_REL_PATH: &str = "crates/vsp/tests/fixtures/v2_1_golden_sha256.json";

/// Repository-relative path to the companion trusted resolved baseline snapshot used for
/// exact per-preset key-level diffs.
pub const GOLDEN_BASELINE_REL_PATH: &str = "crates/vsp/tests/fixtures/v2_1_golden_baseline.json";

const DEFAULT_GOLDEN_SOURCE_COMMIT: &str = "unknown";
const DEFAULT_GOLDEN_NOTE: &str =
    "Canonical SHA-256 golden oracle generated by vsp dev golden --write.";

/// Entry counts recorded in `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoldenOracleCounts {
    /// Number of canonical merged settings entries (`15`).
    pub merged_settings: usize,
    /// Number of canonical profile extension entries (`15`).
    pub profile_extensions: usize,
    /// Number of canonical `.code-profile` bundle entries (`15`).
    pub canonical_bundles: usize,
    /// Number of legacy alias bundle mappings (`22`).
    pub legacy_aliases: usize,
    /// Total number of `dist/SHA256SUMS` entries (`37` = 15 canonical + 22 aliases).
    pub dist_sha256sums: usize,
}

fn serialize_dot_json_ordered_map<S>(
    map: &BTreeMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeMap as _;
    let mut entries: Vec<(&String, &String)> = map.iter().collect();
    // Preserve legacy `_merged/<preset>.json` LC_ALL=C byte ordering where '-' (0x2d) precedes
    // '.' (0x2e), placing `ai-copilot` before `ai` and `general-minimal` before `general`.
    entries.sort_by(|(a, _), (b, _)| {
        a.as_bytes()
            .iter()
            .chain(b".json")
            .cmp(b.as_bytes().iter().chain(b".json"))
    });
    let mut ser_map = serializer.serialize_map(Some(entries.len()))?;
    for (key, value) in entries {
        ser_map.serialize_entry(key, value)?;
    }
    ser_map.end()
}

/// Serialized schema of `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`.
///
/// Field declaration order and map ordering match the tracked oracle fixture so
/// `vsp dev golden --write` reproduces `v2_1_golden_sha256.json` byte-for-byte on an
/// unchanged catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoldenOracleFixture {
    /// Fixture schema version (`1`).
    pub version: u32,
    /// Commit SHA recorded when the oracle was initially snapshotted.
    pub source_commit: String,
    /// Human-readable provenance note describing the fixture baseline.
    pub note: String,
    /// Expected entry counts across each golden section.
    pub counts: GoldenOracleCounts,
    /// SHA-256 digests of canonical `_merged/<preset>.json` outputs, serialized in `<preset>.json` byte order.
    #[serde(serialize_with = "serialize_dot_json_ordered_map")]
    pub merged_settings: BTreeMap<String, String>,
    /// SHA-256 digests of `profiles/<preset>/extensions.json` outputs in preset byte order.
    pub profile_extensions: BTreeMap<String, String>,
    /// SHA-256 digests of canonical `<preset>.code-profile` bundles.
    pub canonical_bundles: BTreeMap<String, String>,
    /// Mapping of legacy alias `.code-profile` filenames to their canonical target filename.
    pub legacy_aliases: BTreeMap<String, String>,
    /// SHA-256 digest of the 15-entry `exports/SHA256SUMS` file.
    pub exports_sha256sums_15_sha256: String,
    /// SHA-256 digest of the 37-entry `dist/SHA256SUMS` file.
    pub dist_sha256sums_sha256: String,
    /// Per-file SHA-256 digests across all 37 `dist/SHA256SUMS` entries.
    pub dist_sha256sums: BTreeMap<String, String>,
}

/// Deterministic compiled canonical snapshot for a single preset.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvedPresetSnapshot {
    /// Canonical UX-agnostic merged profile settings (`_merged/<preset>.json`).
    pub settings: Map<String, Value>,
    /// Ordered profile extension IDs (`profiles/<preset>/extensions.json` and bundle `extensions.enabled`).
    pub extensions: Vec<String>,
    /// Ordered managed profile keybindings (`bundle.keybindings`, omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keybindings: Vec<KeybindingEntry>,
}

impl ResolvedPresetSnapshot {
    /// Computes `(merged_settings_sha256, profile_extensions_sha256, canonical_bundle_sha256)`
    /// for `preset_name` using canonical JSON serialization.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::Operational`] if canonical JSON serialization fails.
    pub fn digests(&self, preset_name: &str) -> VspResult<(String, String, String)> {
        let settings_json = to_canonical_json_string(&self.settings)?;
        let ext_entries: Vec<VsCodeExtensionEntry> = self
            .extensions
            .iter()
            .map(|id| VsCodeExtensionEntry {
                identifier: VsCodeExtensionIdentifier { id: id.clone() },
            })
            .collect();
        let ext_json = to_canonical_json_string(&ext_entries)?;
        let bundle = CodeProfileBundle {
            name: preset_name.to_string(),
            settings: self.settings.clone(),
            extensions: BundleExtensions {
                enabled: self.extensions.clone(),
            },
            keybindings: self.keybindings.clone(),
        };
        let bundle_json = to_canonical_json_string(&bundle)?;
        Ok((
            sha256_hex(settings_json.as_bytes()),
            sha256_hex(ext_json.as_bytes()),
            sha256_hex(bundle_json.as_bytes()),
        ))
    }

    /// Returns `true` if all three computed SHA-256 digests for `preset_name` match the
    /// expected digests recorded in `oracle`.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::Operational`] if canonical JSON serialization fails.
    pub fn matches_oracle(
        &self,
        preset_name: &str,
        oracle: &GoldenOracleFixture,
    ) -> VspResult<bool> {
        let (settings_sha, ext_sha, bundle_sha) = self.digests(preset_name)?;
        let bundle_file = format!("{preset_name}.code-profile");
        Ok(
            oracle.merged_settings.get(preset_name) == Some(&settings_sha)
                && oracle.profile_extensions.get(preset_name) == Some(&ext_sha)
                && oracle.canonical_bundles.get(&bundle_file) == Some(&bundle_sha),
        )
    }
}

/// Companion trusted resolved baseline snapshot persisted alongside `v2_1_golden_sha256.json`
/// (`v2_1_golden_baseline.json`) so `vsp dev golden --check` and `--write` can report exact
/// per-preset key-level setting and extension diffs against verified prior bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoldenBaselineSnapshot {
    /// Snapshot schema version (`1`).
    pub version: u32,
    /// Resolved canonical settings and extensions keyed by canonical preset name.
    pub presets: BTreeMap<String, ResolvedPresetSnapshot>,
}

/// Complete in-memory golden compilation result for a [`WorkspaceCatalog`].
#[derive(Debug, Clone, PartialEq)]
pub struct GoldenCompilation {
    /// Regenerated SHA-256 golden oracle fixture structure.
    pub fixture: GoldenOracleFixture,
    /// Exact resolved canonical settings and extensions per preset.
    pub baseline: GoldenBaselineSnapshot,
}

/// Kind of key-level setting change detected between the trusted golden baseline and
/// the current catalog compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GoldenChangeKind {
    /// Setting key was added relative to the trusted baseline.
    Added,
    /// Setting key value changed relative to the trusted baseline.
    Changed,
    /// Setting key was removed relative to the trusted baseline.
    Removed,
}

/// Single setting key diff entry within a preset's canonical merged settings.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GoldenSettingDiff {
    /// New value in the current catalog (`None` for [`GoldenChangeKind::Removed`]).
    pub after: Option<Value>,
    /// Prior value from the trusted baseline (`None` for [`GoldenChangeKind::Added`]).
    pub before: Option<Value>,
    /// Dotted setting key path (for example `rust-analyzer.cargo.features` or `[rust].editor.tabSize`).
    pub key: String,
    /// Change kind (`added`, `changed`, or `removed`).
    pub kind: GoldenChangeKind,
}

/// Expected-vs-actual SHA-256 digest pair for a drifted golden artifact.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GoldenDigestPair {
    /// Newly computed SHA-256 digest (`None` if the artifact was removed).
    pub actual: Option<String>,
    /// Digest recorded in `v2_1_golden_sha256.json` (`None` if the artifact was added).
    pub expected: Option<String>,
}

/// Per-preset golden drift summary combining moved SHA-256 digests with exact setting
/// key and extension diffs against the cryptographically verified prior baseline.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GoldenPresetDiff {
    /// Legacy alias `.code-profile` filenames that point to this preset.
    pub affected_aliases: Vec<String>,
    /// Whether a cryptographically verified prior baseline was available to compute key diffs.
    pub baseline_verified: bool,
    /// Canonical `.code-profile` bundle digest delta, when changed.
    pub bundle_digest: Option<GoldenDigestPair>,
    /// Extension IDs added to this preset relative to the trusted baseline.
    pub extensions_added: Vec<String>,
    /// Profile extensions digest delta, when changed.
    pub extensions_digest: Option<GoldenDigestPair>,
    /// Extension IDs removed from this preset relative to the trusted baseline.
    pub extensions_removed: Vec<String>,
    /// `true` when surviving common extension IDs changed relative order.
    pub extensions_reordered: bool,
    /// Canonical preset name (for example `rust`).
    pub preset: String,
    /// Key-level setting changes computed against the trusted baseline.
    pub setting_diffs: Vec<GoldenSettingDiff>,
    /// Merged settings digest delta, when changed.
    pub settings_digest: Option<GoldenDigestPair>,
}

/// Aggregate `SHA256SUMS` digest drift (`exports_sha256sums_15_sha256` or `dist_sha256sums_sha256`).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GoldenAggregateDiff {
    /// Newly computed SHA-256 digest.
    pub actual: String,
    /// Digest recorded in the golden fixture.
    pub expected: String,
    /// Aggregate field name (`exports_sha256sums_15_sha256` or `dist_sha256sums_sha256`).
    pub name: String,
}

/// Structured comparison report between a recorded [`GoldenOracleFixture`] and a newly
/// compiled [`GoldenCompilation`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoldenDiffReport {
    /// Per-preset digest deltas paired with exact key-level setting and extension diffs.
    pub preset_diffs: Vec<GoldenPresetDiff>,
    /// Aggregate `SHA256SUMS` digest deltas.
    pub aggregate_diffs: Vec<GoldenAggregateDiff>,
    /// Additional structural, count, alias, or internal consistency drift diagnostics.
    pub drifts: Vec<String>,
}

impl GoldenDiffReport {
    /// Returns `true` when zero preset, aggregate, or structural drifts were detected.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.preset_diffs.is_empty() && self.aggregate_diffs.is_empty() && self.drifts.is_empty()
    }
}

/// Compiles all canonical presets and legacy aliases from `catalog` into a deterministic
/// [`GoldenCompilation`] containing both the [`GoldenOracleFixture`] digests and the
/// exact per-preset [`GoldenBaselineSnapshot`].
///
/// When `existing` is provided, preserves its `version`, `source_commit`, and `note` metadata
/// so regenerating on an unchanged catalog reproduces `v2_1_golden_sha256.json` byte-for-byte.
///
/// # Errors
///
/// Returns [`VspError::Operational`] or [`VspError::UsageOrConfig`] if any preset fails to
/// resolve/compile or if a legacy alias references an unknown canonical bundle.
pub fn compile_golden_snapshot(
    catalog: &WorkspaceCatalog,
    existing: Option<&GoldenOracleFixture>,
) -> VspResult<GoldenCompilation> {
    let mut merged_settings = BTreeMap::new();
    let mut profile_extensions = BTreeMap::new();
    let mut canonical_bundles = BTreeMap::new();
    let mut baseline_presets = BTreeMap::new();

    for profile_name in catalog.profiles.keys() {
        let bundle = compile_code_profile_bundle(catalog, profile_name)?;
        let snapshot = ResolvedPresetSnapshot {
            settings: bundle.settings,
            extensions: bundle.extensions.enabled,
            keybindings: bundle.keybindings,
        };
        let (settings_sha, ext_sha, bundle_sha) = snapshot.digests(profile_name)?;
        merged_settings.insert(profile_name.clone(), settings_sha);
        profile_extensions.insert(profile_name.clone(), ext_sha);
        canonical_bundles.insert(format!("{profile_name}.code-profile"), bundle_sha);
        baseline_presets.insert(profile_name.clone(), snapshot);
    }

    let mut legacy_aliases = BTreeMap::new();
    let mut dist_sha256sums = canonical_bundles.clone();
    for (alias_file, canonical_file) in catalog.bundle_alias_pairs() {
        let canonical_digest = canonical_bundles.get(&canonical_file).ok_or_else(|| {
            VspError::Operational(format!(
                "legacy alias '{alias_file}' targets unknown canonical bundle '{canonical_file}'"
            ))
        })?;
        legacy_aliases.insert(alias_file.clone(), canonical_file);
        dist_sha256sums.insert(alias_file, canonical_digest.clone());
    }

    let mut sums_15 = String::new();
    for (fname, digest) in &canonical_bundles {
        let _ = writeln!(sums_15, "{digest}  {fname}");
    }
    let exports_sha256sums_15_sha256 = sha256_hex(sums_15.as_bytes());

    let mut sums_dist = String::new();
    for (fname, digest) in &dist_sha256sums {
        let _ = writeln!(sums_dist, "{digest}  {fname}");
    }
    let dist_sha256sums_sha256 = sha256_hex(sums_dist.as_bytes());

    let counts = GoldenOracleCounts {
        merged_settings: merged_settings.len(),
        profile_extensions: profile_extensions.len(),
        canonical_bundles: canonical_bundles.len(),
        legacy_aliases: legacy_aliases.len(),
        dist_sha256sums: dist_sha256sums.len(),
    };

    let (version, source_commit, note) = match existing {
        Some(prev) => (prev.version, prev.source_commit.clone(), prev.note.clone()),
        None => (
            1,
            DEFAULT_GOLDEN_SOURCE_COMMIT.to_string(),
            DEFAULT_GOLDEN_NOTE.to_string(),
        ),
    };

    Ok(GoldenCompilation {
        fixture: GoldenOracleFixture {
            version,
            source_commit,
            note,
            counts,
            merged_settings,
            profile_extensions,
            canonical_bundles,
            legacy_aliases,
            exports_sha256sums_15_sha256,
            dist_sha256sums_sha256,
            dist_sha256sums,
        },
        baseline: GoldenBaselineSnapshot {
            version: 1,
            presets: baseline_presets,
        },
    })
}

/// Computes exact key-level setting diffs (recursing into nested JSON objects such as
/// `[language]` blocks and `files.exclude`) and extension list diffs between two
/// [`ResolvedPresetSnapshot`] values.
///
/// Returns `(setting_diffs, extensions_added, extensions_removed, extensions_reordered)`.
#[must_use]
pub fn diff_resolved_preset(
    before: &ResolvedPresetSnapshot,
    after: &ResolvedPresetSnapshot,
) -> (Vec<GoldenSettingDiff>, Vec<String>, Vec<String>, bool) {
    let mut setting_diffs = Vec::new();
    diff_setting_maps(None, &before.settings, &after.settings, &mut setting_diffs);
    let (extensions_added, extensions_removed, extensions_reordered) =
        diff_extension_lists(&before.extensions, &after.extensions);
    (
        setting_diffs,
        extensions_added,
        extensions_removed,
        extensions_reordered,
    )
}

fn diff_setting_maps(
    prefix: Option<&str>,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    out: &mut Vec<GoldenSettingDiff>,
) {
    let keys: BTreeSet<&str> = before
        .keys()
        .chain(after.keys())
        .map(String::as_str)
        .collect();
    for key in keys {
        let full_key = match prefix {
            Some(p) => format!("{p}.{key}"),
            None => key.to_string(),
        };
        match (before.get(key), after.get(key)) {
            (None, Some(after_val)) => {
                out.push(GoldenSettingDiff {
                    after: Some(after_val.clone()),
                    before: None,
                    key: full_key,
                    kind: GoldenChangeKind::Added,
                });
            }
            (Some(before_val), None) => {
                out.push(GoldenSettingDiff {
                    after: None,
                    before: Some(before_val.clone()),
                    key: full_key,
                    kind: GoldenChangeKind::Removed,
                });
            }
            (Some(before_val), Some(after_val)) if before_val != after_val => {
                if let (Some(b_obj), Some(a_obj)) = (before_val.as_object(), after_val.as_object())
                {
                    diff_setting_maps(Some(&full_key), b_obj, a_obj, out);
                } else {
                    out.push(GoldenSettingDiff {
                        after: Some(after_val.clone()),
                        before: Some(before_val.clone()),
                        key: full_key,
                        kind: GoldenChangeKind::Changed,
                    });
                }
            }
            (Some(_), Some(_)) | (None, None) => {}
        }
    }
}

fn diff_extension_lists(before: &[String], after: &[String]) -> (Vec<String>, Vec<String>, bool) {
    let before_set: BTreeSet<&str> = before.iter().map(String::as_str).collect();
    let after_set: BTreeSet<&str> = after.iter().map(String::as_str).collect();

    let added: Vec<String> = after
        .iter()
        .filter(|id| !before_set.contains(id.as_str()))
        .cloned()
        .collect();
    let removed: Vec<String> = before
        .iter()
        .filter(|id| !after_set.contains(id.as_str()))
        .cloned()
        .collect();

    let before_common: Vec<&str> = before
        .iter()
        .map(String::as_str)
        .filter(|id| after_set.contains(id))
        .collect();
    let after_common: Vec<&str> = after
        .iter()
        .map(String::as_str)
        .filter(|id| before_set.contains(id))
        .collect();
    let reordered = before_common != after_common;

    (added, removed, reordered)
}

fn verified_prior_snapshot<'a>(
    preset: &str,
    expected: &GoldenOracleFixture,
    trusted_baseline: Option<&'a GoldenBaselineSnapshot>,
    fallback_baseline: Option<&'a GoldenBaselineSnapshot>,
) -> VspResult<Option<&'a ResolvedPresetSnapshot>> {
    for candidate_source in [trusted_baseline, fallback_baseline].into_iter().flatten() {
        if let Some(snapshot) = candidate_source.presets.get(preset) {
            if snapshot.matches_oracle(preset, expected)? {
                return Ok(Some(snapshot));
            }
        }
    }
    Ok(None)
}

/// Compares a recorded [`GoldenOracleFixture`] against a newly compiled [`GoldenCompilation`],
/// computing per-preset digest deltas paired with key-level diffs against a cryptographically
/// verified prior baseline (`trusted_baseline` first, falling back to `fallback_baseline` if
/// absent or unverified).
///
/// # Errors
///
/// Returns [`VspError::Operational`] if canonical JSON serialization fails while verifying
/// baseline digests.
pub fn compare_golden_oracle(
    expected: &GoldenOracleFixture,
    actual: &GoldenCompilation,
    trusted_baseline: Option<&GoldenBaselineSnapshot>,
    fallback_baseline: Option<&GoldenBaselineSnapshot>,
) -> VspResult<GoldenDiffReport> {
    let mut report = GoldenDiffReport::default();

    // 1. Check counts metadata.
    for (field, exp, act) in [
        (
            "counts.merged_settings",
            expected.counts.merged_settings,
            actual.fixture.counts.merged_settings,
        ),
        (
            "counts.profile_extensions",
            expected.counts.profile_extensions,
            actual.fixture.counts.profile_extensions,
        ),
        (
            "counts.canonical_bundles",
            expected.counts.canonical_bundles,
            actual.fixture.counts.canonical_bundles,
        ),
        (
            "counts.legacy_aliases",
            expected.counts.legacy_aliases,
            actual.fixture.counts.legacy_aliases,
        ),
        (
            "counts.dist_sha256sums",
            expected.counts.dist_sha256sums,
            actual.fixture.counts.dist_sha256sums,
        ),
    ] {
        if exp != act {
            report
                .drifts
                .push(format!("{field} mismatch: expected {exp}, actual {act}"));
        }
    }

    // 2. Collect all preset names across expected and actual sections.
    let mut presets: BTreeSet<String> = BTreeSet::new();
    for k in expected
        .merged_settings
        .keys()
        .chain(expected.profile_extensions.keys())
        .chain(actual.fixture.merged_settings.keys())
        .chain(actual.fixture.profile_extensions.keys())
    {
        presets.insert(k.clone());
    }
    for fname in expected
        .canonical_bundles
        .keys()
        .chain(actual.fixture.canonical_bundles.keys())
    {
        if let Some(stem) = fname.strip_suffix(".code-profile") {
            presets.insert(stem.to_string());
        }
    }

    let mut moved_bundles: BTreeSet<String> = BTreeSet::new();
    let empty_snapshot = ResolvedPresetSnapshot::default();

    for preset in presets {
        let bundle_file = format!("{preset}.code-profile");
        let exp_settings = expected.merged_settings.get(&preset);
        let act_settings = actual.fixture.merged_settings.get(&preset);
        let exp_exts = expected.profile_extensions.get(&preset);
        let act_exts = actual.fixture.profile_extensions.get(&preset);
        let exp_bundle = expected.canonical_bundles.get(&bundle_file);
        let act_bundle = actual.fixture.canonical_bundles.get(&bundle_file);

        let settings_digest = (exp_settings != act_settings).then(|| GoldenDigestPair {
            actual: act_settings.cloned(),
            expected: exp_settings.cloned(),
        });
        let extensions_digest = (exp_exts != act_exts).then(|| GoldenDigestPair {
            actual: act_exts.cloned(),
            expected: exp_exts.cloned(),
        });
        let bundle_digest = (exp_bundle != act_bundle).then(|| GoldenDigestPair {
            actual: act_bundle.cloned(),
            expected: exp_bundle.cloned(),
        });

        if settings_digest.is_none() && extensions_digest.is_none() && bundle_digest.is_none() {
            continue;
        }
        if bundle_digest.is_some() {
            moved_bundles.insert(bundle_file.clone());
        }

        let affected_aliases: Vec<String> = expected
            .legacy_aliases
            .iter()
            .chain(actual.fixture.legacy_aliases.iter())
            .filter_map(|(alias, target)| (target == &bundle_file).then_some(alias.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let existed_in_oracle =
            exp_settings.is_some() || exp_exts.is_some() || exp_bundle.is_some();
        let actual_snapshot = actual
            .baseline
            .presets
            .get(&preset)
            .unwrap_or(&empty_snapshot);

        let (
            baseline_verified,
            setting_diffs,
            extensions_added,
            extensions_removed,
            extensions_reordered,
        ) = if !existed_in_oracle {
            let (s_diffs, e_add, e_rem, e_reord) =
                diff_resolved_preset(&empty_snapshot, actual_snapshot);
            (true, s_diffs, e_add, e_rem, e_reord)
        } else if let Some(prior) =
            verified_prior_snapshot(&preset, expected, trusted_baseline, fallback_baseline)?
        {
            let (s_diffs, e_add, e_rem, e_reord) = diff_resolved_preset(prior, actual_snapshot);
            (true, s_diffs, e_add, e_rem, e_reord)
        } else {
            (false, Vec::new(), Vec::new(), Vec::new(), false)
        };

        report.preset_diffs.push(GoldenPresetDiff {
            affected_aliases,
            baseline_verified,
            bundle_digest,
            extensions_added,
            extensions_digest,
            extensions_removed,
            extensions_reordered,
            preset,
            setting_diffs,
            settings_digest,
        });
    }

    // 3. Check legacy_aliases mappings.
    let alias_keys: BTreeSet<&str> = expected
        .legacy_aliases
        .keys()
        .chain(actual.fixture.legacy_aliases.keys())
        .map(String::as_str)
        .collect();
    for alias in alias_keys {
        match (
            expected.legacy_aliases.get(alias),
            actual.fixture.legacy_aliases.get(alias),
        ) {
            (Some(exp), Some(act)) if exp != act => {
                report.drifts.push(format!(
                    "legacy_aliases[{alias}] changed target: {exp} -> {act}"
                ));
            }
            (Some(exp), None) => {
                report
                    .drifts
                    .push(format!("legacy_aliases[{alias}] removed (was -> {exp})"));
            }
            (None, Some(act)) => {
                report
                    .drifts
                    .push(format!("legacy_aliases[{alias}] added (-> {act})"));
            }
            _ => {}
        }
    }

    // 4. Check aggregate SHA256SUMS digests.
    if expected.exports_sha256sums_15_sha256 != actual.fixture.exports_sha256sums_15_sha256 {
        report.aggregate_diffs.push(GoldenAggregateDiff {
            actual: actual.fixture.exports_sha256sums_15_sha256.clone(),
            expected: expected.exports_sha256sums_15_sha256.clone(),
            name: "exports_sha256sums_15_sha256".to_string(),
        });
    }
    if expected.dist_sha256sums_sha256 != actual.fixture.dist_sha256sums_sha256 {
        report.aggregate_diffs.push(GoldenAggregateDiff {
            actual: actual.fixture.dist_sha256sums_sha256.clone(),
            expected: expected.dist_sha256sums_sha256.clone(),
            name: "dist_sha256sums_sha256".to_string(),
        });
    }

    // 5. Check dist_sha256sums for any drift not already accounted for by a consistent
    // moved preset bundle + its aliases.
    let dist_keys: BTreeSet<&str> = expected
        .dist_sha256sums
        .keys()
        .chain(actual.fixture.dist_sha256sums.keys())
        .map(String::as_str)
        .collect();
    for fname in dist_keys {
        let exp = expected.dist_sha256sums.get(fname);
        let act = actual.fixture.dist_sha256sums.get(fname);
        if exp == act {
            continue;
        }
        let target_bundle = expected
            .legacy_aliases
            .get(fname)
            .map_or(fname, String::as_str);
        let accounted_by_preset = moved_bundles.contains(target_bundle)
            && expected.legacy_aliases.get(fname) == actual.fixture.legacy_aliases.get(fname)
            && exp == expected.canonical_bundles.get(target_bundle)
            && act == actual.fixture.canonical_bundles.get(target_bundle);
        if !accounted_by_preset {
            report.drifts.push(format!(
                "dist_sha256sums[{fname}] mismatch: expected {} vs actual {}",
                exp.map_or("<missing>", String::as_str),
                act.map_or("<missing>", String::as_str),
            ));
        }
    }

    Ok(report)
}

/// Lists the names of the regular `*.code-profile` files in `dir`, sorted in byte order.
fn list_code_profile_files(dir: &Path) -> VspResult<Vec<String>> {
    let entries = fs::read_dir(dir)
        .map_err(|err| VspError::Operational(format!("failed to list {}: {err}", dir.display())))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| {
            VspError::Operational(format!("failed to list {}: {err}", dir.display()))
        })?;
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        if name.ends_with(".code-profile") && entry.path().is_file() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn split_csv_items_borrowed(raw: &[String]) -> Vec<&str> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        if entry.contains([',', '\n']) {
            for part in entry.split([',', '\n']) {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed);
                }
            }
        } else {
            let trimmed = entry.trim();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
        }
    }
    out
}

fn push_unique_str<'a>(list: &mut Vec<&'a str>, item: &'a str) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|x| x == item) {
        list.push(item.to_string());
    }
}

fn pair_conflicts(catalog: &WorkspaceCatalog, a: &str, b: &str) -> bool {
    let a_conf = catalog
        .modules
        .get(a)
        .is_some_and(|m| m.manifest.conflicts.iter().any(|c| c == b));
    let b_conf = catalog
        .modules
        .get(b)
        .is_some_and(|m| m.manifest.conflicts.iter().any(|c| c == a));
    a_conf || b_conf
}

fn dfs_visit<'cat>(
    catalog: &'cat WorkspaceCatalog,
    id: &str,
    visiting: &mut Vec<&'cat str>,
    requester: Option<&str>,
    excluded: &[&str],
    visited: &mut Vec<&'cat str>,
) -> VspResult<()> {
    if !is_valid_module_id(id) {
        return Err(VspError::UsageOrConfig(format!("invalid module id '{id}'")));
    }
    if excluded.contains(&id) {
        if let Some(req) = requester {
            return Err(VspError::UsageOrConfig(format!(
                "module '{req}' requires excluded module '{id}'"
            )));
        }
        return Ok(());
    }
    if visiting.contains(&id) {
        return Err(VspError::UsageOrConfig(format!(
            "dependency cycle detected involving '{id}'"
        )));
    }
    if visited.contains(&id) {
        return Ok(());
    }

    let (canonical_id, def) = catalog
        .modules
        .get_key_value(id)
        .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{id}'")))?;
    let canonical_id = canonical_id.as_str();

    visiting.push(canonical_id);
    for req in &def.manifest.requires {
        dfs_visit(
            catalog,
            req,
            visiting,
            Some(canonical_id),
            excluded,
            visited,
        )?;
    }
    visiting.pop();
    visited.push(canonical_id);
    Ok(())
}

fn can_add_default_companion<'cat>(
    catalog: &'cat WorkspaceCatalog,
    candidate: &str,
    current_set: &[&'cat str],
    excluded: &[&str],
    visiting: &mut Vec<&'cat str>,
    closure: &mut Vec<&'cat str>,
) -> bool {
    if excluded.contains(&candidate) || current_set.contains(&candidate) {
        return false;
    }
    visiting.clear();
    closure.clear();
    if dfs_visit(catalog, candidate, visiting, None, excluded, closure).is_err() {
        return false;
    }
    for &c in closure.iter() {
        for &m in current_set {
            if pair_conflicts(catalog, c, m) {
                return false;
            }
        }
    }
    true
}

fn module_sort_key<'cat>(
    catalog: &'cat WorkspaceCatalog,
    id: &'cat str,
) -> VspResult<(u8, u32, &'cat str)> {
    let def = catalog
        .modules
        .get(id)
        .ok_or_else(|| VspError::UsageOrConfig(format!("unknown module '{id}'")))?;

    if id == "core-editor" {
        return Ok((0, 0, id));
    }
    if def.manifest.kind == ModuleKind::Ux {
        return Ok((40, 0, id));
    }
    if let Some(pos) = catalog.defaults.capabilities.iter().position(|d| d == id) {
        return Ok((1, u32::try_from(pos + 1).unwrap_or(u32::MAX), id));
    }
    if def.manifest.kind == ModuleKind::Toolchain {
        return match &def.manifest.detect {
            None => {
                if id.ends_with("-base") {
                    Ok((10, 0, id))
                } else {
                    Ok((25, 50, id))
                }
            }
            Some(det) => Ok((20, det.priority, id)),
        };
    }
    Ok((30, 0, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy_loader::load_legacy_catalog;
    use serde_json::json;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repo root")
            .to_path_buf()
    }

    #[test]
    fn order_extensions_by_group_follows_group_order() {
        let catalog = load_legacy_catalog(&repo_root()).expect("catalog");
        let input = vec![
            "editorconfig.editorconfig".to_string(), // General
            "rust-lang.rust-analyzer".to_string(),   // Rust
            "github.copilot-chat".to_string(),       // AI
            "enkia.tokyo-night".to_string(),         // Themes
        ];
        let ordered = order_extensions_by_group(&catalog, &input);
        assert_eq!(
            ordered,
            vec![
                "github.copilot-chat",
                "enkia.tokyo-night",
                "rust-lang.rust-analyzer",
                "editorconfig.editorconfig",
            ]
        );
    }

    #[test]
    fn compile_tasks_supports_plain_and_rtk_modes() {
        let catalog = load_legacy_catalog(&repo_root()).expect("catalog");
        let mods = vec!["rust".to_string()];

        let plain = compile_tasks(&catalog, RtkTaskMode::Plain, &mods)
            .expect("plain tasks")
            .expect("rust tasks");
        let rtk = compile_tasks(&catalog, RtkTaskMode::Rtk, &mods)
            .expect("rtk tasks")
            .expect("rust rtk tasks");

        let plain_cmd = plain["tasks"][0]["command"].as_str().expect("cmd");
        let rtk_cmd = rtk["tasks"][0]["command"].as_str().expect("rtk cmd");
        assert!(!plain_cmd.starts_with("rtk "));
        assert_eq!(rtk_cmd, format!("rtk {plain_cmd}"));
    }

    #[test]
    fn recursive_object_multiply_deep_merges_objects() {
        let mut lhs = Map::new();
        lhs.insert("a".to_string(), json!({"x": 1, "y": 2}));
        let mut rhs = Map::new();
        rhs.insert("a".to_string(), json!({"y": 3, "z": 4}));
        let out = recursive_object_multiply(&lhs, &rhs);
        assert_eq!(out["a"], json!({"x": 1, "y": 3, "z": 4}));
    }
}
