---
name: vscode-extension-language
description: Use when building VS Code language extensions, vscode-languageclient LSP clients, TextMate grammars, semantic tokens, DiagnosticCollection, CodeActionProvider, InlayHintsProvider, or consuming rust-analyzer document symbols and Cargo metadata. Do not use for manifest/activation setup (vscode-extension-core), Webview/TreeView UI (vscode-extension-ui), testing/VSIX publishing (vscode-extension-ship), AI/MCP APIs (vscode-extension-ai-mcp), or agent customization files (.prompt.md, .instructions.md, SKILL.md).
license: MIT
metadata:
  owner: artagon
  version: "1.0.0"
  verified: "2026-12-18"
  vscode_baseline: "1.151"
---

# VS Code Extension Language Features

This skill covers declarative and programmatic language support in VS Code extensions, including Language Server Protocol (LSP) clients and Rust `cargo`/`rust-analyzer` integration. Verified against VS Code `1.151` Language Extensions documentation.

## Choose declarative vs programmatic

| Feature | Mechanism | Notes |
| --- | --- | --- |
| Syntax highlighting (lexical) | TextMate grammar (`contributes.grammars`) | Declarative `.tmLanguage.json`; zero runtime cost. |
| Brackets, comments, folding | Language configuration (`contributes.languages`) | Declarative `language-configuration.json`. |
| Semantic highlighting | `DocumentSemanticTokensProvider` (or LSP) | Layered on top of TextMate scopes. |
| Errors and warnings | `vscode.languages.createDiagnosticCollection` | Debounce updates; clear stale diagnostics on close. |
| Quick fixes & refactors | `CodeActionProvider` | Declare `providedCodeActionKinds` in metadata for menu filtering. |
| Inline parameter/type hints | `InlayHintsProvider` | Keep hints concise; honor editor inlay-hint settings. |
| Full multi-file language intelligence | `vscode-languageclient` (LSP) | Isolate heavy parsing in a separate server process. |

## `vscode-languageclient` LSP architecture

1. **Lazy activation:** Activate on `onLanguage:<id>` or `workspaceContains:**/<marker>` rather than `*`.
2. **Server transport:** Prefer `TransportKind.ipc` (Node) or `stdio` (native binary such as `rust-analyzer`).
3. **Lifecycle:** Start `LanguageClient` in `activate(context)` and push `client` (or `client.start()` disposable) onto `context.subscriptions`; call `client.stop()` in `deactivate()`.
4. **Workspace Trust:** Do not spawn project build tools or unbundled language servers in an untrusted workspace (`vscode.workspace.isTrusted`).

## Consuming symbols from another language server

Use VS Code built-in command providers instead of re-implementing a parser:

- Document symbols: `vscode.commands.executeCommand<vscode.DocumentSymbol[]>('vscode.executeDocumentSymbolProvider', uri)`
- Go to definition: `vscode.commands.executeCommand<(vscode.Location | vscode.LocationLink)[]>('vscode.executeDefinitionProvider', uri, position)`
- Workspace symbols: `vscode.commands.executeCommand<vscode.SymbolInformation[]>('vscode.executeWorkspaceSymbolProvider', query)`

## Rust Cargo & `rust-analyzer` appendix

For integrating with Cargo workspaces and `rust-analyzer` without spawning a duplicate language server, read [references/rust-integration.md](references/rust-integration.md).

## Guardrails

- Never ship a second parser or language server when an existing LSP (`rust-analyzer`) already exposes `vscode.executeDocumentSymbolProvider`.
- Never execute `cargo` or other workspace binaries when `vscode.workspace.isTrusted` is `false`.
- Never push unbounded diagnostics without clearing or scoping by document URI.
