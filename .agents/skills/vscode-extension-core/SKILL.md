---
name: vscode-extension-core
description: Use when authoring a VS Code extension package.json manifest, lazy activationEvents, contributes (commands, menus, configuration scopes, when-clauses), ExtensionContext/Disposable lifecycle, Workspace Trust, esbuild bundling, or 3-surface localization (l10n). Do not use for Webview/TreeView UI (vscode-extension-ui), LSP/language providers (vscode-extension-language), testing/VSIX publishing (vscode-extension-ship), AI/MCP APIs (vscode-extension-ai-mcp), or agent customization files (.prompt.md, .instructions.md, SKILL.md).
license: MIT
metadata:
  owner: artagon
  version: "1.0.0"
  verified: "2026-12-18"
  vscode_baseline: "1.151"
---

# VS Code Extension Core

This skill covers extension architecture, manifest design, lifecycle management, security boundaries, bundling, and localization. Verified against VS Code `1.151` Extension API documentation.

## Manifest & activation discipline

1. **Never activate on every startup:**
   - Do not use `"*"` or `"onStartupFinished"` in `activationEvents`.
   - Use narrow events (`onCommand:...`, `onLanguage:...`, `workspaceContains:...`, `onView:...`).
   - Modern VS Code (`>=1.74`) implicitly activates on `contributes.commands`, `views`, `languages`, and `customEditors`; omit redundant `activationEvents` for those.
2. **Engine compatibility:**
   - Set `engines.vscode` to the lowest version that provides every API and contribution point you use (for example, `^1.95.0` for `languageModelTools`, `^1.99.0` for `mcpServerDefinitionProviders`).
3. **Configuration scopes:**
   - Every property under `contributes.configuration.properties` MUST declare an explicit `scope`: `application`, `machine`, `machine-overridable`, `window`, `resource`, or `language-overridable`.
4. **Commands & `when`-clauses:**
   - Every entry in `contributes.commands` MUST declare both `title` and `category`.
   - Gate menus and keybindings with explicit `when`-clauses (`editorTextFocus`, `editorLangId == rust`, `workspaceFolderCount > 0`) so commands do not clutter unrelated contexts.

## Lifecycle & Workspace Trust

- **Disposables:** Push every subscription (`registerCommand`, event listeners, `FileSystemWatcher`, `OutputChannel`, `StatusBarItem`) onto `context.subscriptions` in `activate(context)`.
- **Workspace Trust:** Declare `capabilities.untrustedWorkspaces` in `package.json`:
  - `"supported": false` if the extension spawns tools, reads arbitrary binaries, or runs code.
  - `"supported": "limited"` with `restrictedConfigurations` if safe read-only features can run in Restricted Mode.
  - Check `vscode.workspace.isTrusted` and listen to `vscode.workspace.onDidGrantWorkspaceTrust` before running build tools or Cargo/Node processes.

## Bundling with `esbuild`

- Bundle the extension entry point with `esbuild` into a single `dist/extension.js` (`--bundle --platform=node --format=cjs --external:vscode`).
- Keep `main` in `package.json` pointing to `./dist/extension.js`.
- Exclude `node_modules/` in `.vscodeignore` when bundled; ship only `dist/`, `package.json`, `package.nls*.json`, `l10n/`, and assets.

## Localization (3-surface l10n)

Read [references/l10n.md](references/l10n.md) before adding user-facing strings. It covers `package.nls.json`, `@vscode/l10n` runtime strings, and `l10n/bundle.l10n.*.json`.

## Manifest lint script

Run the zero-dependency ESM manifest linter before committing manifest edits:

```bash
node skills/vscode-extension-core/scripts/lint_manifest.mjs path/to/package.json
```

The script exits non-zero if `package.json` activates on startup (`*` or `onStartupFinished`), omits a setting `scope`, omits a command `title` or `category`, adds `extensionPack` or `extensionDependencies` without `--allow-dependencies`, or sets `engines.vscode` older than a used contribution point.

## Guardrails

- Never add an `extensionDependencies` or `extensionPack` entry without explicit user approval.
- Never send telemetry without honoring `vscode.env.isTelemetryEnabled` (use `@vscode/extension-telemetry`).
- Never use `enabledApiProposals` in a build intended for a public registry.
- Never spawn external processes in an untrusted workspace.
