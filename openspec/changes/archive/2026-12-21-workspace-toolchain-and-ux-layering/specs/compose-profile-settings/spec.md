## ADDED Requirements

### Requirement: Workspace UX overrides

The system SHALL accept `--ux=crisp|retina` and raw-override flags (`--font <family>`, `--font-size <n>`, `--theme <id>`, `--icon-theme <id>`) to overlay UX settings onto `.vscode/settings.json` (JSONC-tolerant, key-level merge, raw flags last) without removing unrelated user keys. On write-back, the leading comment block is preserved; if interior comments existed on first write, a `<file>.bak` sibling SHALL be created before writing.

#### Scenario: Backup written for first comment-bearing merge

- **WHEN** existing `.vscode/settings.json` contains interior comments
  AND the user runs `vspcli --ux=crisp` (any merge invocation)
- **THEN** the system writes `.vscode/settings.json.bak` containing the
  pre-merge contents (comments intact) before writing the new merged
  file.

#### Scenario: Leading comment block preserved

- **WHEN** existing `.vscode/settings.json` starts with `// Workspace
  settings — owner: SRE\n` followed by JSON
- **THEN** the post-merge file's first line is still `// Workspace
  settings — owner: SRE`.

#### Scenario: Named preset writes UX keys

- **WHEN** the user runs `vspcli --ux=crisp` in a workspace with no
  `.vscode/settings.json`
- **THEN** the file is created containing the keys from
  `_shared/ux/crisp.jsonc` only.

#### Scenario: Raw flag overrides preset

- **WHEN** the user runs `vspcli --ux=crisp --theme="GitHub Light"` and
  `_shared/ux/crisp.jsonc` sets `"workbench.colorTheme": "Tokyo Night"`
- **THEN** the resulting file contains `"workbench.colorTheme": "GitHub Light"`,
  with all other crisp.jsonc keys untouched.

#### Scenario: Existing user keys preserved

- **WHEN** `.vscode/settings.json` already contains
  `{"editor.fontSize": 16, "files.autoSave": "onFocusChange"}` and the
  user runs `vspcli --ux=retina` (which sets `editor.fontSize: 14` and
  `editor.fontFamily: "..."`)
- **THEN** the resulting file has `editor.fontSize: 14` (preset wins,
  per Decision 1 of design.md), `editor.fontFamily` set, and
  `files.autoSave` unchanged.

#### Scenario: Raw flag without preset

- **WHEN** the user runs `vspcli --font="JetBrains Mono"` without
  `--ux`
- **THEN** only `editor.fontFamily` is set; no other keys are touched.

### Requirement: Rust toolchain settings emission

Whenever the rust toolchain is in scope (detected or via `--toolchain rust`), the system SHALL emit the seven `docs/rust.md` §2 keys to `.vscode/settings.json`: `rust-analyzer.hover.actions.enable` (`true`), `rust-analyzer.hover.documentation.enable` (`true`), `rust-analyzer.hover.links.enable` (`true`), `rust-analyzer.signatureInfo.documentation.enable` (`true`), `editor.hover.enabled` (`true`), `editor.hover.delay` (`300`), and `editor.parameterHints.enabled` (`true`).

#### Scenario: Rust workspace gets hover settings

- **WHEN** the user runs `vspcli --detect` in a rust workspace
- **THEN** `.vscode/settings.json` contains all seven keys from
  `docs/rust.md` §2 with the values defined in that file.

#### Scenario: Non-rust workspace omits hover settings

- **WHEN** the user runs `vspcli --detect` in an astro-only workspace
- **THEN** `.vscode/settings.json` does NOT contain any
  `rust-analyzer.*` keys.

#### Scenario: UX preset does not strip rust hover settings

- **WHEN** a rust workspace has the seven hover keys set, and the user
  runs `vspcli --ux=crisp`
- **THEN** the seven hover keys remain unchanged after the UX overlay.

### Requirement: Rust toolchain task emission

When the rust toolchain is in scope, the system SHALL write two tasks
to the workspace's `.vscode/tasks.json`:

```jsonc
{ "label": "rust: doc",
  "type": "shell",
  "command": "rtk cargo doc --workspace --all-features --no-deps",
  "problemMatcher": "$rustc" }

{ "label": "rust: doc strict",
  "type": "shell",
  "command": "rtk env RUSTDOCFLAGS='-D warnings' cargo doc --workspace --all-features --no-deps",
  "problemMatcher": "$rustc" }
```

The `rtk` and `rtk env` prefixes are required (not the bare-`cargo`
form quoted in `docs/rust.md` §11) because tasks bypass the rtk
shell-init aliases. Existing tasks with the same `label` SHALL be
overwritten in place; tasks with other labels SHALL be preserved
verbatim.

#### Scenario: Rust workspace gets doc tasks

- **WHEN** the user runs `vspcli --detect` in a rust workspace
- **THEN** `.vscode/tasks.json` contains both tasks above with the
  `rtk`-prefixed `command` fields.

#### Scenario: Existing user tasks preserved

- **WHEN** `.vscode/tasks.json` already contains a task with
  `"label": "my-build"` and the user runs `vspcli --detect` in a rust
  workspace
- **THEN** the resulting tasks.json contains the my-build task
  unchanged plus the two rust doc tasks.

#### Scenario: Doc task labels are stable

- **WHEN** `.vscode/tasks.json` contains an existing `rust: doc` task
  with a different `command`, and the user runs `vspcli --detect`
- **THEN** the existing `rust: doc` task is replaced with the canonical
  `rtk cargo doc ...` form (overwrite-by-label).

### Requirement: rtk terminal profile emission

When `--target=workspace` is in effect (default for `vspcli --detect`), the system SHALL emit `rtk-fish` and `rtk-bash` terminal profiles (using `command -v` resolved paths, never hardcoded paths) plus `defaultProfile.{osx,linux}` and `automationProfile.osx` to `.vscode/settings.json`, and create `_shared/rtk/rtk-init.{fish,bash}` only if absent. `--no-rtk` SHALL suppress all rtk profile and script emission.

#### Scenario: Workspace gets rtk profile (default)

- **WHEN** the user runs `vspcli --detect --target=workspace` AND
  `command -v fish` resolves to `/opt/homebrew/bin/fish` AND
  `command -v bash` resolves to `/bin/bash`
- **THEN** `.vscode/settings.json`'s
  `terminal.integrated.profiles.osx.rtk-fish.path` is
  `"/opt/homebrew/bin/fish"`, `.rtk-bash.path` is `"/bin/bash"`, and
  `terminal.integrated.defaultProfile.osx` is `"rtk-fish"`.

#### Scenario: Linux fish path detected

- **WHEN** the user runs the same command on Linux where `command -v
  fish` resolves to `/usr/bin/fish`
- **THEN** `.vscode/settings.json` contains
  `terminal.integrated.profiles.linux.rtk-fish.path: "/usr/bin/fish"`
  and `terminal.integrated.defaultProfile.linux: "rtk-fish"`.

#### Scenario: Fish absent — fall back to bash

- **WHEN** `command -v fish` returns nothing (fish not installed) AND
  `command -v bash` resolves
- **THEN** `terminal.integrated.profiles.{osx,linux}.rtk-fish` is
  omitted entirely; `defaultProfile.{osx,linux}` is set to
  `"rtk-bash"`; a stderr notice explains the omission.

#### Scenario: --no-rtk suppresses entirely

- **WHEN** the user runs `vspcli --detect --target=workspace --no-rtk`
- **THEN** `.vscode/settings.json` contains no
  `terminal.integrated.profiles.*` keys and no
  `defaultProfile.*` keys related to rtk; `_shared/rtk/rtk-init.{fish,
  bash}` files are not created if they don't already exist.

#### Scenario: Existing init script not overwritten

- **WHEN** `_shared/rtk/rtk-init.fish` already exists and the user runs
  `vspcli --detect`
- **THEN** the file is not modified.

#### Scenario: User-authored rtk-fish key preserved on conflict

- **WHEN** the user has manually authored
  `terminal.integrated.profiles.osx.rtk-fish.args` with custom values
  AND runs `vspcli --detect --target=workspace`
- **THEN** the CLI overwrites only the `.path` key (with the resolved
  binary) and any keys it manages explicitly (`--init-command` source
  argument); it does NOT overwrite user-authored keys it doesn't
  manage. (Implementation note: the merge is at the level of the
  `rtk-fish` object's known managed keys, not a wholesale replacement.)

## MODIFIED Requirements

### Requirement: Base selection by profile name

The system SHALL select `_shared/editor-retina.jsonc` when a legacy `*-crisp`/`*-retina` profile name contains `retina` (otherwise `_shared/editor-crisp.jsonc`) on the legacy compose path (`--compose`), and on the workspace path (`--detect` or `--ux=<preset>`) SHALL overlay `_shared/ux/<preset>.jsonc` only when `--ux=<preset>` is supplied.

#### Scenario: Retina profile uses retina base
- **WHEN** compose runs for `rust-profile-retina`
- **THEN** it uses `_shared/editor-retina.jsonc` as the base.

#### Scenario: Crisp profile uses crisp base
- **WHEN** compose runs for `rust-profile-crisp`
- **THEN** it uses `_shared/editor-crisp.jsonc` as the base.

#### Scenario: Retina profile uses retina base (legacy)

- **WHEN** compose runs for `rust-profile-retina` via the legacy path
- **THEN** it uses `_shared/editor-retina.jsonc` as the base.

#### Scenario: Crisp profile uses crisp base (legacy)

- **WHEN** compose runs for `rust-profile-crisp` via the legacy path
- **THEN** it uses `_shared/editor-crisp.jsonc` as the base.

#### Scenario: Workspace path with --ux=crisp

- **WHEN** the user runs `vspcli --detect --ux=crisp`
- **THEN** `_shared/ux/crisp.jsonc` is overlaid on
  `.vscode/settings.json`.

#### Scenario: Workspace path without --ux

- **WHEN** the user runs `vspcli --detect` with no `--ux` flag
- **THEN** no UX preset is overlaid; the resulting `.vscode/settings.json`
  contains only the toolchain-derived keys (e.g., rust-analyzer.\* for a
  rust workspace) plus existing user-authored keys.
