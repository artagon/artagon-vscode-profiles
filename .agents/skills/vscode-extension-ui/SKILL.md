---
name: vscode-extension-ui
description: Use when building VS Code extension UI surfaces including Webviews (CSP, nonce, localResourceRoots, postMessage), TreeView, Custom Editors, QuickPick/InputBox, StatusBar, Notebooks, or Walkthroughs. Do not use for manifest/activation/l10n setup (vscode-extension-core), LSP/language providers (vscode-extension-language), testing/VSIX publishing (vscode-extension-ship), AI/MCP APIs (vscode-extension-ai-mcp), or agent customization files (.prompt.md, .instructions.md, SKILL.md).
license: MIT
metadata:
  owner: artagon
  version: "1.0.0"
  verified: "2026-12-18"
  vscode_baseline: "1.151"
---

# VS Code Extension UI

This skill covers VS Code extension user interface surfaces and webview security. Verified against VS Code `1.151` Extension Guides.

## Choose the right UI surface

| Need | API | Notes |
| --- | --- | --- |
| Hierarchical sidebar or panel list | `TreeDataProvider` (`TreeView`) | Native theming, drag-and-drop, checkboxes, zero HTML overhead. |
| Single-step or multi-step selection/input | `createQuickPick` / `createInputBox` | Fast keyboard-first UX; avoid webviews for simple forms. |
| Ambient state or mode indicator | `createStatusBarItem` | Keep text short; attach `command` and `tooltip`. |
| Custom file format editor | `CustomTextEditorProvider` / `CustomEditorProvider` | Text-backed or binary custom editors with undo/redo & backup. |
| Interactive notebook kernel/serializer | `NotebookSerializer` + `NotebookController` | Cell execution, output renderers, and MIME types. |
| Onboarding checklist | `contributes.walkthroughs` | Declarative steps in `package.json` with completion events. |
| Rich custom canvas or diagram | `WebviewPanel` / `WebviewViewProvider` | Use only when native APIs cannot express the UI. |

## Webview security & messaging

Every webview MUST enforce strict isolation. Read [references/webview-csp.md](references/webview-csp.md) for the complete HTML template and typed message-passing pattern.

1. **Strict Content Security Policy (CSP):**
   - Include `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource}; script-src 'nonce-${nonce}'; img-src ${webview.cspSource} data:;">`.
   - Generate a fresh cryptographic `nonce` (`crypto.randomBytes(16).toString('base64')`) on every render.
   - Never use `'unsafe-inline'`, `'unsafe-eval'`, or remote `https://` script sources.
2. **Restricted `localResourceRoots`:**
   - Pass `localResourceRoots: [vscode.Uri.joinPath(context.extensionUri, 'media')]` (or `'dist'`) in `WebviewOptions`. Never leave `localResourceRoots` unset or point it at workspace root unnecessarily.
   - Convert local asset URIs with `webview.asWebviewUri(...)`.
3. **Typed message passing:**
   - Define a discriminated union for `ExtensionToWebviewMessage` and `WebviewToExtensionMessage`.
   - Validate incoming `webview.onDidReceiveMessage` payloads before acting on them.
   - Dispose message listeners and panel subscriptions via `context.subscriptions`.

## Webview CSP check script

Run the zero-dependency ESM webview policy checker on your extension source directory:

```bash
node skills/vscode-extension-ui/scripts/check_webview_csp.mjs src/
```

The script exits non-zero and names the offending file if a webview omits `Content-Security-Policy`, loads remote scripts, uses `'unsafe-inline'`/`'unsafe-eval'` in `script-src`, or omits `localResourceRoots`.

## Guardrails

- Never load remote scripts (`https://`, `http://`) in a webview.
- Never omit `localResourceRoots` or `Content-Security-Policy` when creating a webview.
- Never trust unvalidated messages from `webview.onDidReceiveMessage` to run commands or file writes.
