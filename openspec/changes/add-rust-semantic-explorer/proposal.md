# Proposal: Add Rust semantic explorer prototype

## Why

No existing VS Code extension provides a workspace -> package -> target -> module -> type -> member tree for Rust workspaces (as documented in [`2026-12-21-adopt-vscode-tweaks-skills-and-extension-vetting/research/research-rust-symbol-navigation.md`](../archive/2026-12-21-adopt-vscode-tweaks-skills-and-extension-vetting/research/research-rust-symbol-navigation.md)). This change splits the prototype out of `adopt-vscode-tweaks-skills-and-extension-vetting` so it can be designed, built, and optionally moved to its own repository without blocking the v3.1.0/v3.2.0 profile and policy releases.

## What Changes

- Add a prototype VS Code extension under `extensions/rust-semantic-explorer/` that shows workspace -> package -> target -> module -> type -> member, built on `cargo metadata` and rust-analyzer document symbols.
- Exclude `extensions/rust-semantic-explorer/` from the Cargo workspace, release archives, and Homebrew formula.
- Reuse this repository's vetting pipeline (and `vscode-extension-core` manifest lint script) for the extension's own dependencies and manifest.

## Capabilities

### New Capabilities

- `rust-semantic-explorer`: the tree view extension's data sources, tree shape, refresh behaviour and safety limits.

### Modified Capabilities

None.

## Impact

- **New trees:** an `extensions/rust-semantic-explorer/` TypeScript project that the Rust workspace, release archives, and Homebrew formula exclude.
- **Dependencies:** Node.js for the extension prototype at development/build time only.
- **Related changes:** split out from `adopt-vscode-tweaks-skills-and-extension-vetting` (former Group 10).
