//! `vsp` — Typed domain model, embedded and disk `packs/` catalog loader, DAG module
//! resolver, security policy validator, unified `vsp-plan/v1` planner, lossless JSONC
//! CST merger, OS-locked `storage.json` CAS manager, SHA-256 VSIX verifier, mutating
//! `sync` engine, `open` launcher, and deterministic `.code-profile` bundle compiler.
//!
//! # Architecture
//!
//! - [`exit_codes`]: Canonical exit codes (`0..=7`), structured [`VspError`](exit_codes::VspError), and shared `BrokenPipe`-safe stdout writers.
//! - [`types`]: Validated domain newtypes (`nutype` + thin wrappers), [`SecretString`](types::SecretString) + URL userinfo redaction, RFC 3339 timestamps, and Draft 2020-12 JSON Schema support.
//! - [`validation`]: Path-indexed multi-error validation diagnostics bridging `serde_path_to_error` and `garde::Report` with `Safety(5) > Config(4) > Operational(1)` precedence.
//! - [`settings`]: Typed `envconfig`-backed [`RuntimeSettings`](settings::RuntimeSettings) consolidating all 21 runtime environment variables.
//! - [`marketplace`]: Typed forward-compatible Visual Studio Marketplace & Open VSX Registry API DTOs and registry preference logic.
//! - [`jsonc`]: Neutral strict JSONC and JSON parsing helpers shared across loaders, CST merging, and validators.
//! - [`keybindings`]: Declarative profile keybindings compilation, `(key, command, when)` ownership identity, toolchain scope validation, and conflict detection.
//! - [`model`]: Typed catalog, module, profile recipe, extension, and bundle structs.
//! - [`legacy_loader`]: Legacy pin-override loader (`ARTAGON_VSCODE_PINS_FILE`), retired v2 layout detection (D3 fail-closed), and neutral JSONC re-exports.
//! - [`schema_loader`]: Consolidated v2.2 schema loader supporting embedded build snapshots and explicit catalog directories.
//! - [`resolver`]: Topological DAG module resolver, deterministic settings/extensions/tasks compiler, `dev dist`, and golden snapshot/diff compiler.
//! - [`policy`]: Nested-safe autonomy deny-list, Marketplace VSIX URL/pin checks, scope checks, collision detection, and UX symmetry.
//! - [`detect`]: Strictly read-only data-driven workspace toolchain detector.
//! - [`vscode`]: VS Code store resolver, `storage.json` reader, and `code --list-extensions` observer.
//! - [`cst_merge`]: Lossless JSONC Concrete Syntax Tree (CST) settings, extensions, and tasks merger.
//! - [`provenance`]: XDG state provenance manifests, bounded `0600` backups, atomic file writes, and path containment guards.
//! - [`storage`]: OS advisory file locking (`fs4`), SHA-256 CAS `storage.json` writer, and macOS/Linux running-VS-Code guard.
//! - [`vsix`]: Fail-closed VSIX lock verifier, 4-worker bounded downloader with per-hop redirect validation, and `--repair-pins`.
//! - [`plan`]: Unified `vsp-plan/v1` read-only planner shared by `vsp diff` and `vsp sync --dry-run`.
//! - [`sync`]: Unified mutating `vsp sync` engine for profiles, workspaces, Default user settings, bundle imports, and emergency sweeps.
//! - [`open`]: Single-window `--user-data-dir`-aware `vsp open` (alias `use`) launcher with `--sync` convergence.
//! - [`doctor`]: Read-only environment, catalog, Default-profile security, provenance, user-config, and live VS Code auditor.
//! - [`dev_ops`]: Maintainer workflows (`dev pins`, `dev compat`, `dev docs`, `dev golden`, `dev inventory`, `dev audit`, `dev hooks`).
//! - [`user_config`]: Personal `${XDG_CONFIG_HOME:-~/.config}/vsp/config.jsonc` loader (defaults, custom profiles, exact-ID extra extensions) and `vsp init` starter writer.
//! - [`self_ops`]: `vsp self {path, install, uninstall, update}` symbolic-link installer and offline upgrade guidance.
//! - [`compat_vspcli`]: Legacy `vspcli` command-line translation with legacy exit codes.
//! - [`cli`]: `clap` Derive CLI definitions and command dispatch.

#![warn(missing_docs)]

pub mod cli;
pub mod compat_vspcli;
pub mod cst_merge;
pub mod detect;
pub mod dev_ops;
pub mod doctor;
pub mod exit_codes;
pub mod jsonc;
pub mod keybindings;
pub mod legacy_loader;
pub mod marketplace;
pub mod model;
pub mod open;
pub mod plan;
pub mod policy;
pub mod provenance;
pub mod resolver;
pub mod schema_loader;
pub mod self_ops;
pub mod settings;
pub mod storage;
pub mod sync;
pub mod types;
pub mod user_config;
pub mod validation;
pub mod vscode;
pub mod vsix;
