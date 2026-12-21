//! XDG state provenance manifests, bounded `0600` settings backups, atomic file writes,
//! and symlink-escape path containment guards.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::exit_codes::{VspError, VspResult};
use crate::model::{AiMode, KeybindingIdentity, UxPreset};
use crate::resolver::{sha256_hex, to_canonical_json_string};
use crate::settings::RuntimeSettings;
use crate::types::Rfc3339Timestamp;

/// Default maximum number of bounded `.bak` backups retained per file.
pub const DEFAULT_BACKUP_RETENTION: usize = 5;

/// Maximum symlink hops permitted during canonical path containment checks.
const MAX_SYMLINK_HOPS: usize = 40;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Persistent per-profile provenance record stored under
/// `${XDG_STATE_HOME:-~/.local/state}/vsp/profiles/<hash>.json`.
///
/// Intentionally forward-compatible (no `#[serde(deny_unknown_fields)]`) so newer provenance
/// fields written by a future `vsp` version never cause [`load_profile_provenance`] to drop
/// sticky `unlocked_bypass` or `managed_settings_keys` on downgrade.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileProvenance {
    /// Provenance schema version (`1`).
    #[serde(default = "default_version")]
    pub version: u32,
    /// Target VS Code profile name (`"default"` or named profile).
    pub profile: String,
    /// Canonical VS Code `User` directory backing this profile.
    pub user_dir: String,
    /// Optional preset/recipe name used during the last sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Ordered resolved module IDs applied during the last sync.
    #[serde(default)]
    pub resolved_modules: Vec<String>,
    /// Top-level settings keys managed by `vsp` in the profile's `settings.json`.
    #[serde(default)]
    pub managed_settings_keys: Vec<String>,
    /// Extension IDs managed by `vsp` in the profile.
    #[serde(default)]
    pub managed_extensions: Vec<String>,
    /// Keybinding identities `(key, command, when)` managed by `vsp` in the profile's
    /// `keybindings.json` (stored outside the keybindings file so user formatting never loses ownership).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_keybindings: Vec<KeybindingIdentity>,
    /// Effective UX preset applied during the last sync, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ux: Option<UxPreset>,
    /// Effective AI mode applied during the last sync, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_mode: Option<AiMode>,
    /// Whether VSIX pin verification was bypassed (`--allow-unlocked`) in this sync or in an
    /// earlier sync. The flag is sticky: only a `--repair-pins` run that re-verifies every
    /// managed extension clears it.
    #[serde(default)]
    pub unlocked_bypass: bool,
    /// Whether the publisher allowlist was bypassed with
    /// `ARTAGON_VSCODE_TRUST_UNKNOWN_PUBLISHER=1` in this sync or in an earlier sync.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub publisher_trust_bypass: bool,
    /// Whether `ARTAGON_VSCODE_PINS_FILE` overrode the catalog lockfile/pins manifest during
    /// this sync or an earlier sync.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pins_file_override: bool,
    /// Tier 2 extension IDs installed without a verified version pin during this sync.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tier2_unpinned: Vec<String>,
    /// RFC 3339 UTC timestamp of the last sync.
    pub last_sync_at: String,
}

/// Persistent per-workspace provenance record stored under
/// `${XDG_STATE_HOME:-~/.local/state}/vsp/workspaces/<hash>.json`.
///
/// Intentionally forward-compatible (no `#[serde(deny_unknown_fields)]`) so newer provenance
/// fields written by a future `vsp` version never cause [`load_workspace_provenance`] to drop
/// `managed_settings_keys` or `managed_recommendations` on downgrade.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceProvenance {
    /// Provenance schema version (`1`).
    #[serde(default = "default_version")]
    pub version: u32,
    /// Canonical workspace directory path.
    pub workspace: String,
    /// Path + inode generation fingerprint invalidating stale state if directory is recreated.
    pub workspace_fingerprint: String,
    /// Ordered resolved module IDs applied during the last sync.
    #[serde(default)]
    pub resolved_modules: Vec<String>,
    /// Top-level settings keys managed by `vsp` in `.vscode/settings.json`.
    #[serde(default)]
    pub managed_settings_keys: Vec<String>,
    /// Extension recommendations inserted/managed by `vsp` in `.vscode/extensions.json`.
    #[serde(default)]
    pub managed_recommendations: Vec<String>,
    /// Effective UX preset applied, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ux: Option<UxPreset>,
    /// Effective AI mode applied, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_mode: Option<AiMode>,
    /// RFC 3339 UTC timestamp of the last sync.
    pub last_sync_at: String,
}

fn default_version() -> u32 {
    1
}

/// Resolves `${XDG_STATE_HOME:-~/.local/state}` per the XDG Base Directory Specification
/// (ignoring relative paths).
#[must_use]
pub fn resolve_xdg_state_home() -> PathBuf {
    RuntimeSettings::from_env().effective_xdg_state_home()
}

/// Resolves `${XDG_CACHE_HOME:-~/.cache}` per the XDG Base Directory Specification
/// (ignoring relative paths).
#[must_use]
pub fn resolve_xdg_cache_home() -> PathBuf {
    RuntimeSettings::from_env().effective_xdg_cache_home()
}

/// Returns the deterministic XDG provenance manifest path for a VS Code profile.
#[must_use]
pub fn profile_provenance_path(user_dir: &Path, profile_name: &str) -> PathBuf {
    let key = format!("{}|{}", user_dir.display(), profile_name);
    let hash = sha256_hex(key.as_bytes());
    resolve_xdg_state_home()
        .join("vsp/profiles")
        .join(format!("{hash}.json"))
}

/// Returns the deterministic XDG provenance manifest path for a canonical workspace directory.
#[must_use]
pub fn workspace_provenance_path(ws_canon: &Path) -> PathBuf {
    let hash = sha256_hex(ws_canon.to_string_lossy().as_bytes());
    resolve_xdg_state_home()
        .join("vsp/workspaces")
        .join(format!("{hash}.json"))
}

/// Computes a workspace generation fingerprint combining canonical path and directory inode
/// so recreating a checkout at the same path invalidates stale managed-key state.
#[must_use]
pub fn compute_workspace_fingerprint(ws_canon: &Path) -> String {
    let inode = directory_inode(ws_canon);
    let payload = format!("{}|{inode}", ws_canon.display());
    sha256_hex(payload.as_bytes())
}

#[cfg(unix)]
fn directory_inode(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map_or(0, |m| m.ino())
}

#[cfg(not(unix))]
fn directory_inode(_path: &Path) -> u64 {
    0
}

/// Loads a [`ProfileProvenance`] manifest if present and valid JSON; returns `None` when absent.
#[must_use]
pub fn load_profile_provenance(user_dir: &Path, profile_name: &str) -> Option<ProfileProvenance> {
    let path = profile_provenance_path(user_dir, profile_name);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Saves a [`ProfileProvenance`] manifest atomically with mode `0600` (never following symlinks).
///
/// # Errors
///
/// Returns [`VspError::Operational`] or [`VspError::SafetyRefusal`] if serialization or atomic
/// file publishing fails.
pub fn save_profile_provenance(prov: &ProfileProvenance) -> VspResult<PathBuf> {
    let path = profile_provenance_path(Path::new(&prov.user_dir), &prov.profile);
    let json = to_canonical_json_string(prov)?;
    write_file_atomic(&path, json.as_bytes(), 0o600, true)?;
    Ok(path)
}

/// Loads a [`WorkspaceProvenance`] manifest if present, valid JSON, and matching the current
/// workspace generation fingerprint.
#[must_use]
pub fn load_workspace_provenance(ws_canon: &Path) -> Option<WorkspaceProvenance> {
    let path = workspace_provenance_path(ws_canon);
    let raw = fs::read_to_string(path).ok()?;
    let prov: WorkspaceProvenance = serde_json::from_str(&raw).ok()?;
    let expected_fp = compute_workspace_fingerprint(ws_canon);
    if prov.workspace_fingerprint == expected_fp {
        Some(prov)
    } else {
        None
    }
}

/// Saves a [`WorkspaceProvenance`] manifest atomically with mode `0600` (never following symlinks).
///
/// # Errors
///
/// Returns [`VspError::Operational`] or [`VspError::SafetyRefusal`] if serialization or atomic
/// file publishing fails.
pub fn save_workspace_provenance(prov: &WorkspaceProvenance) -> VspResult<PathBuf> {
    let path = workspace_provenance_path(Path::new(&prov.workspace));
    let json = to_canonical_json_string(prov)?;
    write_file_atomic(&path, json.as_bytes(), 0o600, true)?;
    Ok(path)
}

/// Formats the current system wall clock as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn now_rfc3339_utc() -> String {
    Rfc3339Timestamp::now_utc().to_rfc3339_utc_secs()
}

/// Formats a compact UTC backup timestamp (`YYYYMMDDTHHMMSSZ.<nanos>.<seq>`).
#[must_use]
pub fn now_compact_utc() -> String {
    let utc = OffsetDateTime::now_utc();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z.{:09}.{seq}",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        utc.nanosecond()
    )
}

/// Formats a Unix epoch second timestamp as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
///
/// Timestamps beyond year `9999` saturate at `9999-12-31T23:59:59Z`.
#[must_use]
pub fn format_unix_secs_rfc3339(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|s| Rfc3339Timestamp::from_unix_secs(s).ok())
        .map_or_else(
            || "9999-12-31T23:59:59Z".to_string(),
            |ts| ts.to_rfc3339_utc_secs(),
        )
}

/// Creates a bounded timestamped `0600` backup of `target` (if it exists as a regular file)
/// and prunes older `<name>.bak.*` files, retaining the newest `keep` backups.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if copying or setting permissions fails.
pub fn backup_file_bounded(target: &Path, keep: usize) -> VspResult<Option<PathBuf>> {
    let parent = target.parent().ok_or_else(|| {
        VspError::Operational(format!(
            "cannot determine parent directory for backup of {}",
            target.display()
        ))
    })?;
    backup_file_bounded_in(target, parent, keep)
}

/// Same as [`backup_file_bounded`], but the backup is written to `backup_dir` and not next
/// to `target`.
///
/// Use this for a file in a directory that the user shares or tracks (for example a
/// workspace `.vscode/` directory), so no `*.bak.*` file appears there.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if copying or setting permissions fails.
pub fn backup_file_bounded_in(
    target: &Path,
    backup_dir: &Path,
    keep: usize,
) -> VspResult<Option<PathBuf>> {
    if !target.is_file() {
        return Ok(None);
    }
    let base = target.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        VspError::Operational(format!("non-UTF-8 filename: {}", target.display()))
    })?;

    let stamp = now_compact_utc();
    let pid = std::process::id();
    let backup_path = backup_dir.join(format!("{base}.bak.{stamp}.{pid}"));

    let data = fs::read(target).map_err(|err| {
        VspError::Operational(format!(
            "failed to read {} for backup: {err}",
            target.display()
        ))
    })?;
    write_file_atomic(&backup_path, &data, 0o600, true)?;
    prune_backups_in(backup_dir, base, keep)?;
    Ok(Some(backup_path))
}

/// Returns the private backup directory for workspace `ws_canon`:
/// `${XDG_STATE_HOME:-~/.local/state}/vsp/backups/workspaces/<sha256 of the canonical path>`.
///
/// Workspace backups live here, not in the workspace `.vscode/` directory, so they never
/// appear in a team repository.
#[must_use]
pub fn workspace_backup_dir(ws_canon: &Path) -> PathBuf {
    let hash = crate::resolver::sha256_hex(ws_canon.to_string_lossy().as_bytes());
    resolve_xdg_state_home()
        .join("vsp/backups/workspaces")
        .join(hash)
}

/// Backs up a workspace file under [`workspace_backup_dir`] (mode `0600`, newest `keep`
/// files, directory mode `0700`). No path component beneath the XDG state root may be a
/// symbolic link.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) for a symlinked backup directory
/// component, or [`VspError::Operational`] if the backup cannot be written.
pub fn backup_workspace_file(
    ws_canon: &Path,
    target: &Path,
    keep: usize,
) -> VspResult<Option<PathBuf>> {
    if !target.is_file() {
        return Ok(None);
    }
    let state_home = resolve_xdg_state_home();
    let backup_dir = workspace_backup_dir(ws_canon);
    ensure_no_symlink_components(&state_home, &backup_dir)?;
    fs::create_dir_all(&backup_dir).map_err(|err| {
        VspError::Operational(format!(
            "failed to create backup directory {}: {err}",
            backup_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o700));
    }
    backup_file_bounded_in(target, &backup_dir, keep)
}

/// Removes older `<name>.bak.*` backups alongside `target`, retaining the newest `keep` files.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if the backup directory cannot be read.
pub fn prune_backups(target: &Path, keep: usize) -> VspResult<()> {
    let Some(parent) = target.parent() else {
        return Ok(());
    };
    let Some(base) = target.file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    prune_backups_in(parent, base, keep)
}

/// Removes older `<base>.bak.*` files in `parent`, retaining the newest `keep` files.
fn prune_backups_in(parent: &Path, base: &str, keep: usize) -> VspResult<()> {
    if !parent.is_dir() {
        return Ok(());
    }
    let prefix = format!("{base}.bak.");
    let mut backups: Vec<PathBuf> = fs::read_dir(parent)
        .map_err(|err| {
            VspError::Operational(format!(
                "failed to scan backups in {}: {err}",
                parent.display()
            ))
        })?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    backups.sort();
    if backups.len() <= keep {
        return Ok(());
    }
    let drop_count = backups.len() - keep;
    for old in backups.into_iter().take(drop_count) {
        let _ = fs::remove_file(old);
    }
    Ok(())
}

/// Atomically writes `bytes` to `dest` via a sibling temporary file and `rename`.
///
/// - When `no_follow` is `true`, refuses to write through a symlink at `dest` (exit `5`).
/// - Opens the sibling staging file with `create_new(true)` outside the cleanup scope so an
///   `EEXIST` collision never unlinks a pre-existing file this process did not create.
/// - Sets file permissions to `mode` (e.g. `0o600` or `0o644`) on the open file handle before
///   syncing and renaming on Unix.
/// - Cleans up owned temporary staging files on any post-creation error.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] if `no_follow` is set and `dest` is a symlink,
/// or [`VspError::Operational`] on filesystem errors.
pub fn write_file_atomic(dest: &Path, bytes: &[u8], mode: u32, no_follow: bool) -> VspResult<()> {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    write_file_atomic_with_seq(dest, bytes, mode, no_follow, seq)
}

struct OwnedTempCleanup<'a> {
    path: &'a Path,
    owned: bool,
}

impl Drop for OwnedTempCleanup<'_> {
    fn drop(&mut self) {
        if self.owned {
            let _ = fs::remove_file(self.path);
        }
    }
}

fn write_file_atomic_with_seq(
    dest: &Path,
    bytes: &[u8],
    mode: u32,
    no_follow: bool,
    seq: u64,
) -> VspResult<()> {
    if no_follow && dest.is_symlink() {
        return Err(VspError::SafetyRefusal(format!(
            "refusing to write through symlink: {}",
            dest.display()
        )));
    }

    let write_path = if !no_follow && dest.is_symlink() {
        resolve_canonical_path(dest)?
    } else {
        dest.to_path_buf()
    };

    let dir = write_path.parent().ok_or_else(|| {
        VspError::Operational(format!(
            "cannot determine parent directory for {}",
            write_path.display()
        ))
    })?;
    fs::create_dir_all(dir).map_err(|err| {
        VspError::Operational(format!(
            "failed to create directory {}: {err}",
            dir.display()
        ))
    })?;

    let pid = std::process::id();
    let tmp_path = dir.join(format!(".vsp.tmp.{pid}.{seq}"));

    // Declared before `file` so `file` always drops first, while `owned` remains `false`
    // until `OpenOptions::create_new` succeeds so `EEXIST` never unlinks pre-existing files.
    let mut cleanup = OwnedTempCleanup {
        path: &tmp_path,
        owned: false,
    };

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;

    let mut file = opts.open(&tmp_path).map_err(|err| {
        VspError::Operational(format!(
            "failed to stage atomic write for {}: {err}",
            write_path.display()
        ))
    })?;
    cleanup.owned = true;

    let stage_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = stage_res {
        return Err(VspError::Operational(format!(
            "failed to stage atomic write for {}: {err}",
            write_path.display()
        )));
    }

    if let Err(err) = fs::rename(&tmp_path, &write_path) {
        return Err(VspError::Operational(format!(
            "failed to publish atomic write to {}: {err}",
            write_path.display()
        )));
    }

    cleanup.owned = false;
    Ok(())
}

/// Resolves a path canonically even when trailing segments do not exist yet, following
/// existing and dangling symlinks with a 40-hop loop guard and collapsing lexical `.` / `..`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if a symlink loop exceeds 40 hops or
/// resolution fails.
pub fn resolve_canonical_path(path: &Path) -> VspResult<PathBuf> {
    resolve_canonical_inner(path, 0)
}

fn resolve_canonical_inner(path: &Path, hops: usize) -> VspResult<PathBuf> {
    if hops > MAX_SYMLINK_HOPS {
        return Err(VspError::SafetyRefusal(format!(
            "symlink loop detected (exceeded {MAX_SYMLINK_HOPS} hops): {}",
            path.display()
        )));
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let cwd = env::current_dir().map_err(|err| {
            VspError::Operational(format!("cannot read current directory: {err}"))
        })?;
        cwd.join(path)
    };

    // Walk components incrementally so intermediate symlinks (including dangling ones)
    // and lexical `..` segments are resolved in strict POSIX order.
    let mut current = PathBuf::new();
    let comps: Vec<Component<'_>> = abs.components().collect();
    let mut idx = 0usize;
    let mut cur_hops = hops;

    while idx < comps.len() {
        match comps[idx] {
            Component::RootDir => {
                current.push(Path::new("/"));
            }
            Component::Prefix(p) => {
                current.push(p.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                current.pop();
            }
            Component::Normal(part) => {
                current.push(part);
                if let Ok(meta) = fs::symlink_metadata(&current) {
                    if meta.file_type().is_symlink() {
                        cur_hops += 1;
                        if cur_hops > MAX_SYMLINK_HOPS {
                            return Err(VspError::SafetyRefusal(format!(
                                "symlink loop detected (exceeded {MAX_SYMLINK_HOPS} hops): {}",
                                path.display()
                            )));
                        }
                        let link_target = fs::read_link(&current).map_err(|err| {
                            VspError::SafetyRefusal(format!(
                                "failed to read symlink {}: {err}",
                                current.display()
                            ))
                        })?;
                        let base_dir = current.parent().unwrap_or_else(|| Path::new("/"));
                        let mut next_path = if link_target.is_absolute() {
                            link_target
                        } else {
                            base_dir.join(link_target)
                        };
                        for rem in &comps[idx + 1..] {
                            next_path.push(rem.as_os_str());
                        }
                        return resolve_canonical_inner(&next_path, cur_hops);
                    }
                }
            }
        }
        idx += 1;
    }

    Ok(current)
}

/// Verifies that `target` (after resolving all existing/dangling symlinks and `..`) remains
/// strictly contained within `root_canon`.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) if `target` escapes `root_canon` or hits a
/// symlink loop.
pub fn check_path_contained(root_canon: &Path, target: &Path) -> VspResult<PathBuf> {
    let root_resolved = resolve_canonical_path(root_canon)?;
    let target_resolved = resolve_canonical_path(target)?;

    if target_resolved == root_resolved || target_resolved.starts_with(&root_resolved) {
        Ok(target_resolved)
    } else {
        Err(VspError::SafetyRefusal(format!(
            "path escapes boundary '{}': {} -> {}",
            root_resolved.display(),
            target.display(),
            target_resolved.display()
        )))
    }
}

/// Rejects a symbolic link at any existing path component of `target` beneath
/// `trusted_root`.
///
/// [`write_file_atomic`] checks only the final component. A symlinked ancestor directory
/// would let `create_dir_all`, `chmod`, or a file write land outside the intended tree, so
/// callers run this check first. `trusted_root` itself is not examined. Components that do
/// not exist yet are accepted, because they will be created as real directories.
///
/// # Errors
///
/// Returns [`VspError::SafetyRefusal`] (exit `5`) when `target` is not beneath
/// `trusted_root`, contains a `..` component, or has a symlinked component.
pub fn ensure_no_symlink_components(trusted_root: &Path, target: &Path) -> VspResult<()> {
    let rel = target.strip_prefix(trusted_root).map_err(|_| {
        VspError::SafetyRefusal(format!(
            "path {} is not beneath trusted root {}",
            target.display(),
            trusted_root.display()
        ))
    })?;
    let mut current = trusted_root.to_path_buf();
    for component in rel.components() {
        let std::path::Component::Normal(part) = component else {
            return Err(VspError::SafetyRefusal(format!(
                "path {} has a non-normal component beneath {}",
                target.display(),
                trusted_root.display()
            )));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(VspError::SafetyRefusal(format!(
                    "refusing to write through symlinked path component: {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(VspError::SafetyRefusal(format!(
                    "cannot examine path component {}: {err}",
                    current.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Astra A21: a symlinked ancestor beneath the trusted root is refused.
    #[cfg(unix)]
    #[test]
    fn ensure_no_symlink_components_rejects_linked_ancestors() {
        let outer = TempDir::new().expect("outer");
        let root = outer.path().join("config");
        let outside = outer.path().join("outside");
        fs::create_dir_all(root.join("real/sub")).expect("mkdir real");
        fs::create_dir_all(&outside).expect("mkdir outside");
        std::os::unix::fs::symlink(&outside, root.join("linked")).expect("symlink");

        assert!(ensure_no_symlink_components(&root, &root.join("real/sub/file")).is_ok());
        assert!(ensure_no_symlink_components(&root, &root.join("new/dir/file")).is_ok());
        for bad in [
            root.join("linked"),
            root.join("linked/rtk/zsh/.zshrc"),
            root.join("real/../linked/x"),
            outer.path().join("elsewhere"),
        ] {
            let err = ensure_no_symlink_components(&root, &bad).expect_err("must refuse");
            assert_eq!(err.exit_code().as_i32(), 5, "{}", bad.display());
        }
    }

    #[test]
    fn backup_retention_keeps_only_newest_five_with_0600_mode() {
        let tmp = TempDir::new().expect("tmp");
        let target = tmp.path().join("settings.json");
        fs::write(&target, "{\"a\": 1}\n").expect("write");

        for i in 0..8 {
            fs::write(&target, format!("{{\"a\": {i}}}\n")).expect("update");
            backup_file_bounded(&target, 5).expect("backup");
        }

        let backups: Vec<_> = fs::read_dir(tmp.path())
            .expect("ls")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("settings.json.bak."))
            })
            .collect();
        assert_eq!(backups.len(), 5);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for b in backups {
                let mode = fs::metadata(&b).expect("meta").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "backup {} must be 0600", b.display());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn check_path_contained_blocks_symlink_escape_with_exit_5() {
        let outer = TempDir::new().expect("outer");
        let root = outer.path().join("workspace");
        let outside = outer.path().join("outside");
        fs::create_dir_all(&root).expect("mkdir root");
        fs::create_dir_all(&outside).expect("mkdir outside");

        let escape_link = root.join(".vscode");
        std::os::unix::fs::symlink(&outside, &escape_link).expect("symlink");

        let err = check_path_contained(&root, &root.join(".vscode/settings.json"))
            .expect_err("must reject symlink escape");
        assert_eq!(err.exit_code().as_i32(), 5);
    }

    #[test]
    fn rfc3339_timestamp_formats_known_epoch() {
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_rfc3339(1_700_000_000),
            "2023-11-14T22:13:20Z"
        );
    }

    #[test]
    fn write_file_atomic_preserves_preexisting_temp_file_on_eexist() {
        let tmp = TempDir::new().expect("tmp");
        let dest = tmp.path().join("settings.json");
        fs::write(&dest, b"original-dest").expect("write original dest");

        let seq = 900_000_001_u64;
        let pid = std::process::id();
        let colliding_tmp = tmp.path().join(format!(".vsp.tmp.{pid}.{seq}"));
        fs::write(&colliding_tmp, b"pre-existing-sentinel").expect("pre-create temp file");

        let err = write_file_atomic_with_seq(&dest, b"new-payload", 0o600, true, seq)
            .expect_err("pre-existing staging path must fail with EEXIST");
        assert_eq!(err.exit_code().as_i32(), 1);
        assert!(
            colliding_tmp.exists(),
            "EEXIST failure must never unlink pre-existing file {}",
            colliding_tmp.display()
        );
        assert_eq!(
            fs::read(&colliding_tmp).expect("read surviving temp file"),
            b"pre-existing-sentinel"
        );
        assert_eq!(
            fs::read(&dest).expect("read untouched dest"),
            b"original-dest"
        );

        #[cfg(unix)]
        {
            let victim = tmp.path().join("victim.txt");
            fs::write(&victim, b"victim-data").expect("write victim");
            let seq_link = 900_000_002_u64;
            let colliding_link = tmp.path().join(format!(".vsp.tmp.{pid}.{seq_link}"));
            std::os::unix::fs::symlink(&victim, &colliding_link).expect("symlink colliding temp");

            let err_link = write_file_atomic_with_seq(&dest, b"overwrite", 0o600, true, seq_link)
                .expect_err("symlink at staging path must fail with EEXIST");
            assert_eq!(err_link.exit_code().as_i32(), 1);
            assert!(fs::symlink_metadata(&colliding_link)
                .expect("symlink must survive")
                .file_type()
                .is_symlink());
            assert_eq!(fs::read(&victim).expect("read victim"), b"victim-data");
        }
    }

    #[test]
    fn write_file_atomic_applies_handle_permissions_and_cleans_owned_temp_on_failure() {
        let tmp = TempDir::new().expect("tmp");

        for (name, mode, payload) in [
            ("secret.json", 0o600_u32, b"secret-bytes".as_slice()),
            ("public.json", 0o644_u32, b"public-bytes".as_slice()),
            ("group.json", 0o664_u32, b"group-bytes".as_slice()),
        ] {
            let dest = tmp.path().join(name);
            write_file_atomic(&dest, payload, mode, true).expect("atomic write");
            assert_eq!(fs::read(&dest).expect("read dest"), payload);

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let actual_mode = fs::metadata(&dest).expect("meta").permissions().mode() & 0o777;
                assert_eq!(
                    actual_mode, mode,
                    "handle fchmod must set exact mode {mode:#o} for {name}"
                );
            }
        }

        // Verify post-open cleanup removes owned temp file when rename fails.
        let dir_dest = tmp.path().join("existing-dir");
        fs::create_dir(&dir_dest).expect("mkdir dest");
        let seq_fail = 900_000_003_u64;
        let pid = std::process::id();
        let owned_tmp = tmp.path().join(format!(".vsp.tmp.{pid}.{seq_fail}"));

        let err = write_file_atomic_with_seq(&dir_dest, b"payload", 0o600, true, seq_fail)
            .expect_err("renaming regular file over directory must fail");
        assert_eq!(err.exit_code().as_i32(), 1);
        assert!(dir_dest.is_dir());
        assert!(
            !owned_tmp.exists(),
            "owned temp file {} must be cleaned up on post-open failure",
            owned_tmp.display()
        );

        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .expect("ls")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".vsp.tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no staging files should remain: {leftovers:?}"
        );
    }
}
