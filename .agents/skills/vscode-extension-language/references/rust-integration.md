# Rust Cargo & rust-analyzer Integration Appendix

Verified against VS Code `1.151` Extension API (`https://code.visualstudio.com/api/language-extensions/programmatic-language-features`).

## Architecture: reuse `rust-analyzer`, do not duplicate it

1. **Workspace & crate graph:** Run `cargo metadata --no-deps --format-version 1` (only after verifying `vscode.workspace.isTrusted === true`) to discover workspace root, packages, and targets (`lib`, `bin`, `test`, `example`).
2. **Module, type, and member symbols:** Query `vscode.executeDocumentSymbolProvider` on `.rs` URIs instead of parsing Rust ASTs in TypeScript.
3. **Module file resolution (`#[path]`):** Query `vscode.executeDefinitionProvider` on `mod foo;` declarations to resolve `#[path = "..."]` targets accurately, falling back to `foo.rs` / `foo/mod.rs` when `rust-analyzer` has not indexed the file yet.
4. **Diagnostics & code actions:** Subscribe to `vscode.languages.onDidChangeDiagnostics` rather than re-running `cargo check` in a tight loop when `rust-analyzer` is already active.

## Trust & process safety

- Declare `capabilities.untrustedWorkspaces: { "supported": "limited" }` (or `false`).
- Always pass an explicit `cwd` and `execFile('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd, timeout: 15000 })` — never invoke a shell (`shell: true`) with workspace paths.
