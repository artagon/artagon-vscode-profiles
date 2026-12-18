---
name: vscode-extension-ship
description: Use when testing, packaging, vetting, or publishing a VS Code extension using @vscode/test-cli, @vscode/test-electron, xvfb-run CI, vsce package/publish, ovsx, OIDC Trusted Publishing, or VSIX content checks. Do not use for manifest/activation setup (vscode-extension-core), Webview/TreeView UI (vscode-extension-ui), LSP/language providers (vscode-extension-language), AI/MCP APIs (vscode-extension-ai-mcp), or agent customization files (.prompt.md, .instructions.md, SKILL.md).
license: MIT
metadata:
  owner: artagon
  version: "1.0.0"
  verified: "2026-12-18"
  vscode_baseline: "1.151"
---

# VS Code Extension Testing, Packaging & Publishing

This skill covers automated extension testing, VSIX packaging, content/secret vetting, and registry publishing. Verified against VS Code `1.151` Testing and Publishing Extensions guides.

## Testing extensions

Read [references/testing.md](references/testing.md) for `@vscode/test-cli`, `.vscode-test.mjs`, `@vscode/test-electron`, and headless Linux `xvfb-run` CI configuration.

- Unit-test pure logic with Node's test runner or Mocha without launching VS Code.
- Run integration tests against the baseline VS Code binary (`1.151.x`) using `@vscode/test-cli`.
- On Linux CI, wrap the test command with `xvfb-run -a`.

## Packaging & publishing

Read [references/publishing.md](references/publishing.md) for `.vscodeignore`, `vsce package`, `ovsx`, OIDC Trusted Publishing, and bundle/activation budgets.

1. **Package locally first:**
   ```bash
   npx @vscode/vsce package --no-dependencies
   npx @vscode/vsce ls > .vsix-files.txt
   ```
2. **Check VSIX contents before any release:**
   ```bash
   node skills/vscode-extension-ship/scripts/check_vsix_contents.mjs --current .vsix-files.txt --previous .vsix-files.prev.txt
   ```
   The script exits non-zero and names any file matching secret patterns (`.env`, `*.pem`, `*.key`, `.npmrc`, `*credentials*`, `*secret*`), and reports added/removed files relative to the previous release.
3. **Verify locally in isolated profile:**
   - Install the `.vsix` into a disposable `--user-data-dir` / `--extensions-dir` before shipping.
   - Uninstall test VSIXs after verification.

## Guardrails

- **Never publish without an explicit request:** If the user says something ambiguous such as "get it out there", package the `.vsix` locally and ask for explicit confirmation before running `vsce publish` or `ovsx publish`.
- **Never ship proposed APIs:** Reject `enabledApiProposals` in any build intended for Marketplace or Open VSX.
- **Never send telemetry without consent:** Respect `vscode.env.isTelemetryEnabled` and use `@vscode/extension-telemetry`.
- **Never package secrets or `node_modules` bloat:** Exclude `.env*`, keys, source maps (unless intentional), and unbundled `node_modules/` via `.vscodeignore`.
