# Design: Rust semantic explorer prototype

## Context

Split out of `adopt-vscode-tweaks-skills-and-extension-vetting` (Decision D3). The extension provides a logical Rust workspace tree (workspace -> package -> target -> module -> type -> member) without duplicating rust-analyzer.

## Goals / Non-Goals

**Goals:**

- Present a lazy-loaded, cached logical tree over Rust workspaces using `cargo metadata` and the running rust-analyzer server.
- Respect Workspace Trust and activate only when a Cargo manifest exists or the view is opened.
- Keep the prototype excluded from the `vsp` binary, release archives, and Homebrew formula.

**Non-Goals:**

- Publishing the extension to the Marketplace or Open VSX.
- Spawning a second language server or invoking Cargo in untrusted workspaces.

## Decisions

### D1. The explorer is an in-repo prototype excluded from Rust/release artifacts

`extensions/rust-semantic-explorer/` holds the TypeScript project. The Cargo workspace, release archives, and Homebrew formula exclude it. It reuses this repository's vetting pipeline and `vscode-extension-core` manifest lint script for its own dependencies and manifest.

### D2. Explorer data comes from Cargo and rust-analyzer, never a second server

`cargo metadata --no-deps` supplies workspace, package, and target nodes. Module, type, and member nodes come from `vscode.executeDocumentSymbolProvider`. Module-file resolution uses `vscode.executeDefinitionProvider` if the validation spike confirms it handles `#[path]`, and falls back to path conventions otherwise. rustdoc JSON is an optional view that is off by default. The extension does not spawn Cargo in an untrusted workspace.

## Risks / Trade-offs

- [In-repo TypeScript project adds Node.js dev dependency] → Excluded from Cargo workspace, release archives, and Homebrew formula; can move to its own repository before any public release.
- [`#[path]` module resolution edge cases] → Gated by task 1.2 spike before committing to a resolution strategy.

## Open Questions

- Should the explorer move to its own repository before any public release?
