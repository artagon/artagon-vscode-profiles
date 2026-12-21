//! `vsp open` (hidden alias `use`) — Single-window `--user-data-dir`-aware VS Code launcher
//! with optional `--sync` pre-convergence.

use std::path::{Path, PathBuf};
use std::process::Command;

use garde::Validate;
use serde::Serialize;

use crate::exit_codes::{write_stdout, write_stdout_line, ExitCode, VspError, VspResult};
use crate::model::{AiMode, UxPreset, WorkspaceCatalog};
use crate::plan::validate_non_empty_path;
use crate::resolver::to_canonical_json_string;
use crate::sync::{run_validated_sync, SyncTarget, ValidatedSyncRequest};
use crate::types::ProfileName;
use crate::user_config::UserOverlay;
use crate::validation::{ErrorClass, ValidationAccumulator, ValidationCode};
use crate::vscode::{find_code_binary, resolve_vscode_store};

/// Input options for [`run_open`], [`run_open_report`], and [`run_use`].
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    /// Optional workspace path to open.
    pub path: Option<PathBuf>,
    /// Optional named VS Code profile to activate (`-p/--profile`).
    pub profile: Option<String>,
    /// Converge target via [`crate::sync::run_sync`] before launching VS Code; aborts launch on failure.
    pub sync_first: bool,
    /// Preview actions without mutating files or launching VS Code.
    pub dry_run: bool,
    /// Emit machine-readable JSON output.
    pub json: bool,
    /// Suppress non-essential stdout output.
    pub quiet: bool,
    /// Optional `--vscode-data-dir` override.
    pub vscode_data_dir: Option<PathBuf>,
    /// Assume yes for sync confirmations (`-y/--yes`).
    pub yes: bool,
    /// Allow storage mutation when VS Code is running during `--sync`.
    pub force: bool,
    /// Resolved user-profile data, so `--sync` applies `extraExtensions` and last-layer
    /// `overrides` of a custom user profile exactly as `vsp sync -p <name>` does.
    pub user_overlay: UserOverlay,
    /// Effective UX preset for the profile sync (personal `defaults.ux`, if it applies).
    pub ux: Option<UxPreset>,
    /// Effective AI mode for the profile sync (personal `defaults.ai`).
    pub ai: Option<AiMode>,
    /// Extra pack IDs for the profile sync (personal `defaults.rtkTerminal = true`).
    pub with_modules: Vec<String>,
    /// Skip RTK wrapper installation (personal `defaults.rtkTerminal = false`).
    pub no_rtk: bool,
}

/// Validated discriminated target for [`ValidatedOpenRequest`].
///
/// Guarantees that at least one of `profile` or `path` is present and that any profile name has
/// already passed [`ProfileName`] validation (exit `5` on unsafe names).
#[derive(Debug, Clone, PartialEq, Eq, Validate)]
pub enum OpenTarget {
    /// Profile-first launch (`vsp use <PROFILE> [PATH]` or `vsp open -p <PROFILE>`).
    ProfileFirst {
        /// Validated VS Code profile display name safe for `--profile=<name>`.
        #[garde(skip)]
        profile: ProfileName,
        /// Optional workspace path to open in the same window.
        #[garde(inner(custom(validate_non_empty_path)))]
        path: Option<PathBuf>,
    },
    /// Workspace-first launch (`vsp open <PATH> [-p <PROFILE>]`).
    WorkspaceFirst {
        /// Workspace path to open.
        #[garde(custom(validate_non_empty_path))]
        path: PathBuf,
        /// Optional validated VS Code profile display name.
        #[garde(skip)]
        profile: Option<ProfileName>,
    },
}

impl OpenTarget {
    /// Returns the validated [`ProfileName`] if this target selects a named profile.
    #[must_use]
    pub const fn profile(&self) -> Option<&ProfileName> {
        match self {
            Self::ProfileFirst { profile, .. } => Some(profile),
            Self::WorkspaceFirst { profile, .. } => profile.as_ref(),
        }
    }

    /// Returns the target workspace path if present.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::ProfileFirst { path, .. } => path.as_deref(),
            Self::WorkspaceFirst { path, .. } => Some(path.as_path()),
        }
    }
}

/// Validated, `garde`-backed request model for [`run_validated_open_report`].
#[derive(Debug, Clone, Validate)]
pub struct ValidatedOpenRequest {
    /// Discriminated launch target (`ProfileFirst` or `WorkspaceFirst`).
    #[garde(dive)]
    pub target: OpenTarget,
    /// Converge target via sync before launching VS Code; aborts launch on failure.
    #[garde(skip)]
    pub sync_first: bool,
    /// Preview actions without mutating files or launching VS Code.
    #[garde(skip)]
    pub dry_run: bool,
    /// Emit machine-readable JSON output.
    #[garde(skip)]
    pub json: bool,
    /// Suppress non-essential stdout output.
    #[garde(skip)]
    pub quiet: bool,
    /// Optional `--vscode-data-dir` override.
    #[garde(skip)]
    pub vscode_data_dir: Option<PathBuf>,
    /// Assume yes for sync confirmations (`-y/--yes`).
    #[garde(skip)]
    pub yes: bool,
    /// Allow storage mutation when VS Code is running during `--sync`.
    #[garde(skip)]
    pub force: bool,
    /// Resolved user-profile overlay forwarded to `--sync`.
    #[garde(skip)]
    pub user_overlay: UserOverlay,
    /// Effective UX preset forwarded to `--sync`.
    #[garde(skip)]
    pub ux: Option<UxPreset>,
    /// Effective AI mode forwarded to `--sync`.
    #[garde(skip)]
    pub ai: Option<AiMode>,
    /// Extra pack IDs forwarded to `--sync`.
    #[garde(skip)]
    pub with_modules: Vec<String>,
    /// Skip RTK wrapper installation during `--sync`.
    #[garde(skip)]
    pub no_rtk: bool,
}

impl ValidatedOpenRequest {
    /// Constructs a [`ValidatedOpenRequest`] for `vsp use <PROFILE> [PATH]`, always classifying
    /// the target as [`OpenTarget::ProfileFirst`].
    ///
    /// # Errors
    ///
    /// - [`VspError::SafetyRefusal`] (exit `5`): `profile` is empty or unsafe for `code`.
    /// - [`VspError::UsageOrConfig`] (exit `4`): `path` is `Some("")`.
    pub fn from_use(profile: &str, path: Option<&Path>, opts: &OpenOptions) -> VspResult<Self> {
        let validated_profile = ProfileName::try_new(profile)?;
        let req = Self {
            target: OpenTarget::ProfileFirst {
                profile: validated_profile,
                path: path.map(Path::to_path_buf),
            },
            sync_first: opts.sync_first,
            dry_run: opts.dry_run,
            json: opts.json,
            quiet: opts.quiet,
            vscode_data_dir: opts.vscode_data_dir.clone(),
            yes: opts.yes,
            force: opts.force,
            user_overlay: opts.user_overlay.clone(),
            ux: opts.ux,
            ai: opts.ai,
            with_modules: opts.with_modules.clone(),
            no_rtk: opts.no_rtk,
        };
        req.validate_model()?;
        Ok(req)
    }

    fn validate_model(&self) -> VspResult<()> {
        if let Err(report) = self.validate() {
            let mut acc = ValidationAccumulator::new("open");
            acc.extend_garde(report, ValidationCode::ValueConstraint, ErrorClass::Config);
            acc.finish_vsp()?;
        }
        Ok(())
    }
}

impl TryFrom<&OpenOptions> for ValidatedOpenRequest {
    type Error = VspError;

    fn try_from(opts: &OpenOptions) -> Result<Self, Self::Error> {
        let target = match (&opts.path, &opts.profile) {
            (None, None) => {
                return Err(VspError::UsageOrConfig(
                    "vsp open requires -p/--profile <NAME> or <PATH>".to_string(),
                ));
            }
            (None, Some(raw_profile)) => OpenTarget::ProfileFirst {
                profile: ProfileName::try_new(raw_profile)?,
                path: None,
            },
            (Some(path), maybe_profile) => {
                let profile = maybe_profile
                    .as_deref()
                    .map(ProfileName::try_new)
                    .transpose()?;
                OpenTarget::WorkspaceFirst {
                    path: path.clone(),
                    profile,
                }
            }
        };
        let req = Self {
            target,
            sync_first: opts.sync_first,
            dry_run: opts.dry_run,
            json: opts.json,
            quiet: opts.quiet,
            vscode_data_dir: opts.vscode_data_dir.clone(),
            yes: opts.yes,
            force: opts.force,
            user_overlay: opts.user_overlay.clone(),
            ux: opts.ux,
            ai: opts.ai,
            with_modules: opts.with_modules.clone(),
            no_rtk: opts.no_rtk,
        };
        req.validate_model()?;
        Ok(req)
    }
}

/// Structured launch (or dry-run preview) report returned by [`run_use`] and
/// [`run_open_report`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenReport {
    /// `true` when VS Code was not launched and no files were mutated.
    pub dry_run: bool,
    /// Resolved canonical VS Code profile name, when targeting a named profile.
    pub profile: Option<String>,
    /// Workspace path passed to VS Code, when specified.
    pub path: Option<String>,
    /// Whether `--sync` pre-convergence was requested.
    pub sync_first: bool,
    /// Exact command line executed (or planned during `--dry-run`).
    pub command: Vec<String>,
}

/// Unambiguously opens VS Code with the named `profile` (and optional workspace `path`)
/// for `vsp use <PROFILE> [PATH]`.
///
/// Unlike [`run_open`], the first argument is always treated as the VS Code profile name
/// even when a same-named directory (such as `shell/` or `python/`) exists in the current
/// working directory.
///
/// # Errors
///
/// - [`VspError::TargetMissing`] (exit `2`): `path` was provided and does not exist.
/// - [`VspError::UsageOrConfig`] (exit `4`): `VSCODE_USER_DIR` cannot be represented as a
///   `code --user-data-dir` root.
/// - [`VspError::SafetyRefusal`] (exit `5`): `profile` is empty or unsafe for `code`.
/// - Any [`VspError`] from [`crate::sync::run_sync`] when `opts.sync_first` is `true`.
/// - [`VspError::Operational`] (exit `1`): `code` CLI missing or returned non-zero.
pub fn run_use(
    catalog: &WorkspaceCatalog,
    profile: &str,
    path: Option<&Path>,
    opts: &OpenOptions,
) -> VspResult<OpenReport> {
    let req = ValidatedOpenRequest::from_use(profile, path, opts)?;
    run_validated_open_report(catalog, &req)
}

/// Launches VS Code targeting `opts.path` and/or `opts.profile` in a single window while
/// forwarding `--user-data-dir` whenever a custom store is active.
///
/// When `opts.sync_first` is `true`, runs [`crate::sync::run_sync`] before invoking `code` and
/// aborts launch immediately if synchronization fails.
///
/// # Errors
///
/// - [`VspError::UsageOrConfig`] (exit `4`): neither `path` nor `profile` was provided.
/// - [`VspError::TargetMissing`] (exit `2`): `path` does not exist.
/// - [`VspError::UsageOrConfig`] (exit `4`): `VSCODE_USER_DIR` cannot be represented as a
///   `code --user-data-dir` root. This is checked before any sync or launch.
/// - [`VspError::SafetyRefusal`] (exit `5`): unsafe profile name.
/// - Any [`VspError`] from [`crate::sync::run_sync`] when `--sync` fails (launch is aborted).
/// - [`VspError::Operational`] (exit `1`): `code` CLI missing or returned non-zero.
pub fn run_open(catalog: &WorkspaceCatalog, opts: &OpenOptions) -> VspResult<ExitCode> {
    run_open_report(catalog, opts).map(|_| ExitCode::Ok)
}

/// Launches VS Code (or computes a dry-run preview) and returns the structured [`OpenReport`].
///
/// If `opts.profile` is `None` and `opts.path` does not exist on disk but matches a catalog
/// preset, legacy alias, implicit toolchain preset, or user profile, the returned
/// [`VspError::TargetMissing`] error explicitly suggests `vsp use <name>` or
/// `vsp open -p <name>`.
///
/// # Errors
///
/// See [`run_open`].
pub fn run_open_report(catalog: &WorkspaceCatalog, opts: &OpenOptions) -> VspResult<OpenReport> {
    let req = ValidatedOpenRequest::try_from(opts)?;
    run_validated_open_report(catalog, &req)
}

/// Executes a pre-validated [`ValidatedOpenRequest`] and returns the structured [`OpenReport`].
///
/// # Errors
///
/// See [`run_open`].
pub fn run_validated_open_report(
    catalog: &WorkspaceCatalog,
    req: &ValidatedOpenRequest,
) -> VspResult<OpenReport> {
    let target_path = req.target.path();
    let target_profile = req.target.profile();

    if let Some(p) = target_path {
        if !p.exists() {
            if matches!(req.target, OpenTarget::WorkspaceFirst { profile: None, .. }) {
                if let Some(candidate) = p.to_str() {
                    let matches_profile = catalog.profiles.contains_key(candidate)
                        || catalog.resolve_alias(candidate).is_some()
                        || catalog.implicit_toolchain_recipe(candidate).is_some()
                        || req.user_overlay.is_user_profile(candidate);
                    if matches_profile {
                        return Err(VspError::TargetMissing(format!(
                            "path does not exist: {} (did you mean profile '{candidate}'? Run 'vsp use {candidate}' or 'vsp open -p {candidate}')",
                            p.display()
                        )));
                    }
                }
            }
            return Err(VspError::TargetMissing(format!(
                "path does not exist: {}",
                p.display()
            )));
        }
    }

    let (resolved_profile, legacy_ux): (Option<ProfileName>, Option<UxPreset>) =
        match target_profile {
            Some(validated) => match catalog.resolve_alias(validated.as_str()) {
                Some((canon, ux)) => (Some(ProfileName::try_new(canon)?), Some(ux)),
                None => (Some(validated.clone()), None),
            },
            None => (None, None),
        };

    // Pre-flight, before any sync or launch:
    // - `resolved_profile` is already a validated `ProfileName` (safe for `code`);
    // - the VS Code store must be representable as `--user-data-dir`. A `VSCODE_USER_DIR`
    //   that does not end in `/User` cannot be passed to `code`, and a silent launch against
    //   the default data root would open (and sync) a different store.
    let store = resolve_vscode_store(req.vscode_data_dir.as_deref(), true)?;
    let launch_args = build_code_open_args(
        store.data_root.as_deref(),
        resolved_profile.as_ref().map(ProfileName::as_str),
        target_path,
    );

    if req.dry_run {
        let mut full_cmd = vec!["code".to_string()];
        full_cmd.extend(launch_args);
        let report = OpenReport {
            dry_run: true,
            profile: resolved_profile.map(ProfileName::into_inner),
            path: target_path.map(|p| p.display().to_string()),
            sync_first: req.sync_first,
            command: full_cmd,
        };
        if req.json {
            write_stdout(&to_canonical_json_string(&report)?)?;
        } else if !req.quiet {
            write_stdout_line(&format!("DRY-RUN: {}", report.command.join(" ")))?;
        }
        return Ok(report);
    }

    // Converge target BEFORE launching VS Code when `--sync` is requested.
    if req.sync_first {
        if let Some(ws_path) = target_path {
            let ws_req = ValidatedSyncRequest {
                target: SyncTarget::Workspace {
                    path: ws_path.to_path_buf(),
                    preset: None,
                },
                with_modules: Vec::new(),
                without_modules: Vec::new(),
                ux: None,
                ai: None,
                prune: None,
                repair_pins: false,
                allow_unlocked: false,
                allow_unsafe_settings: false,
                force: req.force,
                yes: req.yes,
                no_batch: false,
                no_rtk: false,
                strict: false,
                vscode_data_dir: req.vscode_data_dir.clone(),
                user_overlay: UserOverlay::default(),
            };
            let _ = run_validated_sync(catalog, &ws_req)?;
        }
        if let Some(ref prof_name) = resolved_profile {
            let prof_req = ValidatedSyncRequest {
                target: SyncTarget::Profile {
                    name: prof_name.clone(),
                    preset: None,
                    extensions_only: false,
                    compromised_only: false,
                },
                with_modules: req.with_modules.clone(),
                without_modules: Vec::new(),
                // A legacy alias name selects its own UX preset; otherwise use the caller's.
                ux: legacy_ux.or(req.ux),
                ai: req.ai,
                prune: None,
                repair_pins: false,
                allow_unlocked: false,
                allow_unsafe_settings: false,
                force: req.force,
                yes: req.yes,
                no_batch: false,
                no_rtk: req.no_rtk,
                strict: false,
                vscode_data_dir: req.vscode_data_dir.clone(),
                user_overlay: req.user_overlay.clone(),
            };
            let _ = run_validated_sync(catalog, &prof_req)?;
        }
    }

    let code_bin = find_code_binary()
        .ok_or_else(|| VspError::Operational("VS Code 'code' CLI not found on PATH".to_string()))?;

    let status = Command::new(&code_bin)
        .args(&launch_args)
        .status()
        .map_err(|err| {
            VspError::Operational(format!("failed to launch {}: {err}", code_bin.display()))
        })?;

    if !status.success() {
        let code = status
            .code()
            .map_or_else(|| "signal".to_string(), |c| c.to_string());
        return Err(VspError::Operational(format!(
            "VS Code exited with status {code}"
        )));
    }

    let mut full_cmd = vec![code_bin.display().to_string()];
    full_cmd.extend(launch_args);
    let report = OpenReport {
        dry_run: false,
        profile: resolved_profile.map(ProfileName::into_inner),
        path: target_path.map(|p| p.display().to_string()),
        sync_first: req.sync_first,
        command: full_cmd,
    };
    if req.json {
        write_stdout(&to_canonical_json_string(&report)?)?;
    }

    Ok(report)
}

/// Builds the exact argument vector passed to `code` for single-window opening.
#[must_use]
pub fn build_code_open_args(
    data_root: Option<&Path>,
    profile: Option<&str>,
    workspace_path: Option<&Path>,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(root) = data_root {
        args.push("--user-data-dir".to_string());
        args.push(root.display().to_string());
    }
    if let Some(prof) = profile {
        if prof != "default" {
            // One argument: the name can never be parsed as a separate `code` option.
            args.push(format!("--profile={prof}"));
        }
    }
    if let Some(path) = workspace_path {
        args.push("--".to_string());
        args.push(path.display().to_string());
    }
    args
}
