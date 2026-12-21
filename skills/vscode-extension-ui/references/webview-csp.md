# Webview CSP & Typed Messaging Reference

Verified against VS Code `1.151` Webview API (`https://code.visualstudio.com/api/extension-guides/webview`).

## Minimal secure webview setup

```ts
import * as crypto from 'node:crypto';
import * as vscode from 'vscode';

export function createSecureWebviewHtml(
  webview: vscode.Webview,
  extensionUri: vscode.Uri
): string {
  const nonce = crypto.randomBytes(16).toString('base64');
  const scriptUri = webview.asWebviewUri(
    vscode.Uri.joinPath(extensionUri, 'dist', 'webview.js')
  );
  const styleUri = webview.asWebviewUri(
    vscode.Uri.joinPath(extensionUri, 'media', 'webview.css')
  );

  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy"
    content="default-src 'none'; style-src ${webview.cspSource}; script-src 'nonce-${nonce}'; img-src ${webview.cspSource} data:;" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <link href="${styleUri}" rel="stylesheet" />
  <title>Panel</title>
</head>
<body>
  <div id="root"></div>
  <script nonce="${nonce}" src="${scriptUri}"></script>
</body>
</html>`;
}
```

## Restricting `localResourceRoots`

```ts
const panel = vscode.window.createWebviewPanel(
  'myExt.panel',
  'My Panel',
  vscode.ViewColumn.One,
  {
    enableScripts: true,
    localResourceRoots: [
      vscode.Uri.joinPath(context.extensionUri, 'dist'),
      vscode.Uri.joinPath(context.extensionUri, 'media'),
    ],
  }
);
```

## Typed message passing

```ts
type ToWebview = { type: 'update'; items: string[] };
type FromWebview = { type: 'select'; id: string };

panel.webview.onDidReceiveMessage(
  (msg: unknown) => {
    if (!msg || typeof msg !== 'object') return;
    const candidate = msg as Partial<FromWebview>;
    if (candidate.type === 'select' && typeof candidate.id === 'string') {
      // Handle validated message
    }
  },
  undefined,
  context.subscriptions
);
```
