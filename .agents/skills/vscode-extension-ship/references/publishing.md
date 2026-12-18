# VS Code Extension Packaging & Publishing Reference

Verified against VS Code `1.151` Publishing Extensions guide (`https://code.visualstudio.com/api/working-with-extensions/publishing-extension`).

## Bundle & activation budgets

- Keep extension host bundle (`dist/extension.js`) small (< 1 MB preferred; audit unexpected growth with `vsce ls --tree`).
- Target activation time < 50 ms on the extension host thread; defer heavy I/O until command/view invocation.

## `.vscodeignore` baseline

```text
.vscode/**
.vscode-test/**
src/**
test/**
node_modules/**
tsconfig.json
esbuild.mjs
*.ts
*.map
.env*
```

## Publishing & OIDC Trusted Publishing

- **Visual Studio Marketplace:** `npx @vscode/vsce publish` (prefer GitHub Actions OIDC / Federated Credentials over long-lived PATs where supported).
- **Open VSX:** `npx ovsx publish <file>.vsix` (using `OVSX_PAT` secret in CI or OIDC).
- **Pre-release versions:** Use `--pre-release` with even/odd minor versioning (`0.2.0` stable, `0.3.0` pre-release) so Marketplace auto-updates cleanly.
- **Local-only extensions:** Do not publish internal or prototype VSIXs; distribute via local build or pinned release asset with SHA-256 verification.
