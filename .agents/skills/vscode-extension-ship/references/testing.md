# VS Code Extension Testing Reference

Verified against VS Code `1.151` Testing Extensions guide (`https://code.visualstudio.com/api/working-with-extensions/testing-extension`).

## `@vscode/test-cli` configuration (`.vscode-test.mjs`)

```js
import { defineConfig } from '@vscode/test-cli';

export default defineConfig({
  files: 'out/test/**/*.test.js',
  version: '1.151.0',
  workspaceFolder: './test-fixtures/workspace',
  mocha: {
    ui: 'tdd',
    timeout: 20000,
  },
});
```

## Headless Linux CI (`xvfb-run`)

VS Code's Electron host requires an X display on Linux CI runners:

```yaml
- name: Run VS Code extension tests
  run: xvfb-run -a npm test
```

On macOS and Windows runners, run `npm test` directly. Always pass `--disable-extensions` (or isolate `--extensions-dir`) in `launchArgs` when testing deterministic behavior so host extensions do not interfere.
