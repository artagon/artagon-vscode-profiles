# Research: Rust symbol navigation, VS Code tweaks, extension-development skills, extension picks

This directory holds the research behind the `adopt-vscode-tweaks-skills-and-extension-vetting` change. The proposal, design, specs and tasks cite it by section. The change grew out of one working session, and every research artifact from that session is stored here or in the sibling `reviews/` and `snapshots/` directories.

## Contents

In the order the session produced them:

| Date | Artifact | What it is |
|---|---|---|
| before 2026-12-16 | [`inputs/vscode-rust-semantic-explorer-writeup.txt`](./inputs/vscode-rust-semantic-explorer-writeup.txt) | The write-up the maintainer brought to the session, from an earlier assistant conversation. Stored byte for byte. Its claims are not endorsed here; the next file records what was checked |
| 2026-12-16 | [`research-rust-symbol-navigation.md`](./research-rust-symbol-navigation.md) | First research pass: the write-up's configuration checked against primary sources, and the settings that do change navigation |
| 2026-12-16 | [`../reviews/review-rust-preset-navigation.md`](../reviews/review-rust-preset-navigation.md) | Review of the `rust` preset against those findings, with the disposition of each finding |
| 2026-12-17 | [`../snapshots/rust-symbol-navigation-implementation.md`](../snapshots/rust-symbol-navigation-implementation.md) | What landed in commit `dea1d11`, the digests that moved and the verification results |
| 2026-12-17 | [`prompts/deep-research-vscode-tweaks-skills-extensions-prompt.md`](./prompts/deep-research-vscode-tweaks-skills-extensions-prompt.md) | The request, the scoping answers and the prompt for the second research pass |
| 2026-12-17 | [`research-vscode-tweaks-skills-extension-picks.md`](./research-vscode-tweaks-skills-extension-picks.md) | Second research pass: the Claude Research report, stored as delivered, with its 87 sources |

The two research passes overlap on one point: `xCORViSx.cargUI` showed 198 installs when its Marketplace page was read on 2026-12-16, and the second report gives 137. Both are snapshots; neither changes the conclusion that it is not adopted.

The rest of this file is about the second report.

## How to read the report

The report grades its own evidence. This change keeps that grading and turns it into gates:

| Report label | Meaning | How this change treats it |
|---|---|---|
| Checked against a primary source | The key or fact was read from official docs, release notes or a manifest | Adopt, after the inventory check in `settings-policy-currency` confirms the key for the pinned versions |
| "Worth testing" | Plausible, but behaviour was not exercised | Adopt behind a validation task that records the result |
| "Not verified" / "not re-verified" | Named from memory or secondary coverage | Verify first; adopt only if the check passes, otherwise record the rejection |
| "Avoid" | Recommended against | Encode as policy, an unwanted-extension entry or a non-goal |

Nothing in the report was executed against a VS Code 1.151 install or against this repository. Every setting key therefore passes through the inventory check before it enters a pack.

## Where the report and this repository differ

The report was written from a description of the project, not from the tree. These points were checked against the repository at `20176d3` (`main`) plus the `feat/rust-symbol-navigation` commit, and they change how the recommendations are adopted.

| # | Report says | Repository state | Consequence in this change |
|---|---|---|---|
| 1 | Replace `tamasfe.even-better-toml` "in the `rust` pack" | It lives in `packs/core-editor.jsonc` (universal), is the `[toml]` default formatter, and is listed under `tier1Privileged` in `catalog/policy.jsonc` | The Tombi swap touches all 15 presets, the formatter mapping and the privileged-tier list |
| 2 | "Also forbid" `rust-analyzer.inlayHints.reborrowHints.enable` | Already in `forbiddenKeys` | No action |
| 3 | `search.followSymlinks: false`, `diffEditor.experimental.showMoves`, `diffEditor.hideUnchangedRegions.enabled`, terminal sticky scroll and terminal suggest are candidates | All already set in `core-editor` | No action; `git.autofetch: false` is also already set |
| 4 | Stop pinning `diffEditor.diffAlgorithm` / `mergeEditor.diffAlgorithm` | Neither is pinned | Lint only, to keep it that way |
| 5 | `chat.detectParticipant.enabled` and `chat.useNestedAgentsMdFiles` configure only the deprecated Local harness | Both are set to `true` in `ai-agents` and `ai-copilot` | Remove from both packs and add to the deprecated-key list |
| 6 | `extensions.autoUpdate` accepts only `"on"` / `"off"` since 1.125 | `defaultProfileExpectations` and the built-in security floor in `policy.rs` both expect boolean `false` | The expectation must accept `"off"`, and the floor needs a migration path |
| 7 | AI safety defaults belong in the workspace layer | AI packs write only the profile layer, and "zero AI leakage into workspace files" is a tested invariant | AI defaults stay in the profile layer; workspace files are audited instead |
| 8 | Set `chat.tools.edits.autoApprove` to a map of `false` entries for sensitive paths | The deny-list rejects any `chat.tools.*autoApprov*` key by presence, through a hard-coded matcher | Needs a narrow, value-aware exception for that one key |
| 9 | Put the experimental renderer settings "in the retina pack" | `crisp` and `retina` must carry the same 15 keys (`check-ux-symmetry.sh`) | They go in a new opt-in pack instead |
| 10 | Add `diagnostics.experimental.enable: false`; `cargo.extraEnv` example | `diagnostics.experimental.enable: false` and an empty `cargo.extraEnv` are already set | The first becomes a pinned-by-intent key; the second is revisited under the redundancy rule |
| 11 | Baseline is VS Code 1.147+ | `catalog/policy.jsonc` declares `vscodeVersion: "1.147.0"`; the report dates Stable at 1.151 | The baseline bump is part of this change |
| 12 | Add keys to packs | Merged settings and bundles are pinned by SHA-256 in `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`, and the legacy `modules/` tree must stay byte-identical to the packs | Every pack edit re-baselines digests; `core-editor` edits move all 15 presets |
| 13 | rust-analyzer commands listed "have no default bindings" | The extension manifest binds `rust-analyzer.parentModule` (`ctrl+shift+u`) and `rust-analyzer.joinLines` (`ctrl+shift+j`), as read from its `package.json` on 2026-12-16 | Those two are excluded from the managed keybinding set |
| 14 | Add `procMacro.processes: 2`, and separately delete keys that equal their defaults | The two recommendations conflict: `2` is the default | Resolved by the redundancy rule in `rust-toolchain-settings`: default-valued keys are documented overrides, not baseline keys |
| 15 | `chat.disableAIFeatures: true` is the switch for an "ai-off" preset | `general-minimal` already sets it through a preset override | The requirement extends it to every AI-off composition, including `--ai off` |

## Claims the report flags as unverified

These must be checked before the related tasks close. Each has a task in `tasks.md`.

- Whether `chat.tools.autoApprove` was renamed to `chat.tools.global.autoApprove` (secondary source only).
- Whether `chat.agentHost.mcpSkills.enabled` exists and defaults to on (third-party coverage only).
- The default of `chat.agent.sandbox.network.allowLocalNetwork` (sources disagree).
- The default of `extensions.autoUpdateDelay` (2 hours per the 1.125 notes, 12 hours per a third-party glossary).
- Whether `extensions.allowed` covers VSIX sideloads (sources disagree; treated as not covered).
- Client-only rust-analyzer keys (`testExplorer`, `debug.engine`, `restartServerOnConfigChange`, `statusBar.*`) and CodeLLDB's `lldb.launch.sourceMap`.
- The long-standing workbench keys listed in Part 1(b) as "not re-verified".
- Whether cargo-nextest accepts every libtest flag rust-analyzer passes through.
- Whether `executeDefinitionProvider` resolves `mod foo;` declarations, including `#[path]`.
- Install counts, verified-publisher status and Open VSX availability for every extension listed.
- The compromised extension IDs and versions, which must be confirmed against the primary advisories before any ID is added to the Tier 0 list.

---

## Group 6 Empirical Validation Matrix (VS Code `1.151.0`, 2026-12-21)

Executed on `2026-12-21` against live macOS Apple Silicon VS Code `1.151.0` using strictly isolated temporary `--user-data-dir` and `--extensions-dir` directories (the host user's VS Code configuration and profiles were never modified).

### Test Environment & Linux Matrix Status

- **Host OS & CPU:** macOS `27.3` (Build `26C62`, Darwin `27.3.0`, `arm64`), Apple M2 Pro.
- **VS Code Baseline:** `1.151.0` (commit `b0a88f1ae0e77a6c2f8c67a67ff4f514ab307a97`, `darwin-arm64`, Electron `43.8.13`, Node `v24.22.3`, V8 `15.0.245.31-electron.0`).
- **Rust Toolchain & Test Runner:** `rustc 1.96.0` (`ac68faa20c58cbccd01ee7208bf3b6e93a7d7f96`, `2026-05-25`), `cargo 1.96.0`, `cargo-nextest 0.9.154`, `rust-src` installed in `$SYSROOT/lib/rustlib/src/rust`.
- **Locked Extensions Inspected:** `rust-lang.rust-analyzer@0.4.3134` (`darwin-arm64`, plus `0.4.3161` regression check), `vadimcn.vscode-lldb@1.12.3` (`darwin-arm64`), `tamasfe.even-better-toml@0.21.2` (`universal`), `editorconfig.editorconfig@0.18.2` (`universal`).
- **Candidate Extension Tested:** `tombi-toml.tombi@1.12.1` (`darwin-arm64`).
- **Linux Matrix Status:** **Linux: not checked on macOS host.** Container runtime availability check on this host:
  - `docker`: CLI installed (`/usr/local/bin/docker`), daemon not running (`Cannot connect to the Docker daemon`).
  - `podman`: CLI installed (`/opt/homebrew/bin/podman`), `0` VMs configured (`podman machine list` empty).
  - `limactl`: CLI installed, `0` instances (`No instance found`).
  - `colima`, `orb`/`orbctl`: not installed.
  - Because the Linux half of Task `6.7` could not be executed here, Task `6.7` remains unchecked (`[ ]`) in `tasks.md`; exact Linux runner commands are recorded under §6.7 below.

### Group 7 (`T3.2`) Decision Summary

| Task | Target | Empirical Status | Group 7 Verdict | Action for `T3.2` |
|---|---|---|---|---|
| **6.1** | `tombi-toml.tombi@1.12.1` vs `tamasfe.even-better-toml@0.21.2` | **PASS** (macOS) | **ACCEPT** | Execute `7.1`: swap TOML extension, `[toml]` formatter, `tier1Privileged`, platform-specific lock pin (`universal: false`), and add `tamasfe.even-better-toml` to `unwanted`. |
| **6.2** | `rust-analyzer.runnables.test.overrideCommand` + `cargo-nextest` | **FAIL (Debug lens blocker)** | **DEFER** | Do **not** auto-apply `rust-nextest` via `.config/nextest.toml` detection in `7.2` while RA `0.4.3134` (and latest `0.4.3161`) rewrites `⚙︎ Debug` test lenses to `kind: "shell"` and silently breaks `rust-analyzer.debugSingle`. Re-test after upstream RA keeps `kind: "cargo"` on debug lenses (or gate strictly behind explicit `--with rust-nextest` opt-in with documented Debug-lens caveat). |
| **6.3** | `completion.termSearch.enable` | **FAIL** | **REJECT** | Keep out of `packs/rust.jsonc` (`5.1×–7.0×` cold latency spike ~166 ms; low-signal self-recursive suggestions). |
| **6.3** | `typing.triggerChars: "=.{(<>"` | **FAIL** | **REJECT** | Keep default `"=."` (`<` before existing type `Vec<\|i32;` produces broken `Vec<>i32;`; `{`/`(` overlaps ambiguously with VS Code `autoClosingPairs`). |
| **6.3** | `rust-analyzer.testExplorer` | **PASS** | **ACCEPT** | Add `"rust-analyzer.testExplorer": true` to `packs/rust.jsonc` profile layer in `7.4` (official replacement for retired `swellaby.vscode-rust-test-adapter`; `2.4 ms` lazy discovery on `crates/vsp`; note window-reload requirement). |
| **6.4** | Stdlib source map without absolute host path | **PASS (via RA `"auto"`)** | **ACCEPT** (`rust-analyzer.debug.sourceFileMap: "auto"`), **REJECT** (`lldb.launch.sourceMap`) | Add `"rust-analyzer.debug.sourceFileMap": "auto"` to `packs/rust.jsonc` workspace layer in `7.4` (path-free; dynamically maps `/rustc/<commit-hash>` → `<sysroot>/lib/rustlib/src/rust` into CodeLLDB). Do not set `lldb.launch.sourceMap`. |
| **6.5** | `sessions.changes.testFilePatterns` for Rust | **PASS (2 narrow gaps)** | **ACCEPT** (minimal additive) | Add `"sessions.changes.testFilePatterns": { "**/tests.rs": true, "**/*_tests.rs": true }` to `packs/rust.jsonc` workspace layer in `7.4` (and classify `workspace` scope in policy/setting-scopes); do not duplicate built-in `**/tests/**` or `*_test.rs`. |
| **6.6** | 11 `editor-experience-settings` candidates + Group 0 promotion | **PASS** (`11/11` in baseline) | **1 ACCEPT** (`sessions.changes.testFilePatterns` in `rust`), **10 REJECT**, **Group 0 promotion REJECT** | Keep all 4 Group 0 workbench navigation keys in `packs/rust.jsonc` per `rust-toolchain-settings/spec.md`; record all 11 candidate decisions + baseline `1.151.0`. |
| **6.7** | `editor.textMateWebAssembly` + `editor.experimentalGpuAcceleration` + GPU fallback | **PASS on macOS Apple Silicon**; **Linux: not checked** | **ACCEPT** (opt-in `--with perf-experimental` only) | Implement `7.5` strictly as opt-in `--with perf-experimental` with reload notice; require Linux matrix verification on a Linux host before ever promoting out of opt-in. |
| **6.8** | Registry signature verification outside VS Code | **PASS** (Marketplace `vsce-sign`; Open VSX `openssl` Ed25519) | **ACCEPT** | Complete `7.8` with `vsce-sign` for Marketplace pins (`verified`/`failed`/`unverified` lock status + `vsp doctor` reporting); defer Open VSX Ed25519 trust-anchor pinning until Open VSX pins exist. |
| **6.9** | `extensions.experimental.affinity` + Experimental Settings Register | **PASS** (still experimental in `1.151.0`) | **ACCEPT** | Keep `extensions.experimental.affinity` in `packs/rust.jsonc` profile layer and encode the Experimental Settings Register below in `7.7` with baseline-bump re-check validation. |

---

### 6.1 `tombi-toml.tombi@1.12.1` vs `tamasfe.even-better-toml@0.21.2`

**Verdict: `PASS` → `ACCEPT` swap for Group 7 (`7.1`).**

#### Registry & Package Metadata (queried `2026-12-21`)

| Field | `tombi-toml.tombi@1.12.1` | `tamasfe.even-better-toml@0.21.2` (locked) |
|---|---|---|
| Marketplace last updated | `2026-12-19` (`1.12.1`) | `2024-12-20` (`0.21.2`, stale 2 years) |
| Marketplace installs / flags | `67,791` / `validated, public` | `5,186,726` / `validated, public, preview` |
| Marketplace domain verified | `false` (`domain: null`) | `false` (`domain: null`) |
| Open VSX version / downloads / namespace verified | `1.12.1` / `625,089` / `verified: true` | `0.21.2` / `772,616` / `verified: true` |
| License | `MIT` | `SEE LICENSE IN LICENSE.md` |
| Target packaging | Platform-specific (`universal: false`: `darwin-{arm64,x64}`, `linux-{x64,arm64,armhf}`, `win32-{x64,arm64}`) | Universal (`universal: true`) |
| VSIX size / server payload | `9.45 MB` (`19.8 MB` native Rust binary `extension/server/tombi`) | `21.01 MB` (`35.7 MB` `server.js` + `35.7 MB` `server-worker.js`) |
| `extensionDependencies` / `extensionPack` | `null` / `null` | `null` / `null` |
| `activationEvents` | `["onLanguage:cargoLock", "workspaceContains:**/*.toml"]` (lazy, no `*`) | Lazy (no `*`) |
| Marketplace `.sigzip` (`vsce-sign verify`) | **PASS** (exit `0`, `925.5 ms`) | **PASS** (exit `0`, `750.0 ms`) |
| Isolated VS Code `1.151.0` `--install-extension` | **PASS** (exit `0`, `708.0 ms`) | **PASS** (exit `0`, `798.6 ms`) |

Note: Marketplace and Open VSX VSIXs for `tombi-toml.tombi@1.12.1` (`darwin-arm64`) are byte-identical (`sha256: 10975a580e068d0ed6d7636d5cf83f6c80f79945ece57c2d48dbf01b342948df`).

#### Live LSP Head-to-Head (`tombi lsp` vs Even Better TOML `dist/server.js` via Node IPC)

Tested against all 5 repository TOML files (`Cargo.toml`, `crates/vsp/Cargo.toml`, `.cargo/config.toml`, `.config/nextest.toml`, `.rtk/filters.toml`) and a synthetic Cargo workspace:

| Metric | `tombi-toml.tombi@1.12.1` (`tombi lsp --offline` + local catalog test) | `tamasfe.even-better-toml@0.21.2` (bundled Taplo WASM) |
|---|---|---|
| LSP `initialize` latency | **`0.8 ms`** | `922.1 ms` |
| LSP capabilities | Completion, Formatting, Hover, CodeAction, SemanticTokens, InlayHint, Definition, References, DocumentLink | Completion, Formatting, Hover, SemanticTokens, DocumentLink (no CodeAction/InlayHint/Definition/References) |
| Live Dec 2026 SchemaStore `catalog.json` (`593 KB`) | **Parses cleanly (`rc=0`)** | **CRASHES deserialization** (`error decoding response body: data did not match any variant of untagged enum SchemaCatalog`) |
| Offline embedded `Cargo.toml` schema | **Built-in** (`tombi://www.schemastore.org/cargo.json`) | **None** (`0` completions, `null` hover, `0` schema diagnostics when catalog fetch fails) |
| `Cargo.toml` `[package]` completions | **`26` items (`1.8 ms`)** (`authors`, `edition`, `rust-version`, `description`, `repository`, ...) | `0` items (`8.8 ms`) |
| `Cargo.toml` `edition = "\|"` enum completions | **`4` items (`0.7 ms`)**: `"2015"`, `"2018"`, `"2021"`, `"2024"` | `0` items (`1.1 ms`) |
| `Cargo.toml` `[profile.release]` completions | **`14` items (`0.9 ms`)** (`inherits`, `opt-level`, `debug`, `strip`, `lto`, `codegen-units`, ...) | `0` items (`1.2 ms`) |
| `Cargo.toml` `[workspace]` / inline dep completions | **`8` (`0.5 ms`) / `15` (`1.4 ms`)** (`workspace = true`, `features`, `default-features`, ...) | `0` / `0` |
| `Cargo.toml` `edition` hover | Rich Markdown docs + schema link (`0.9 ms`) | `null` (`7.9 ms`) |
| Non-embedded schemas (`rust-toolchain.toml`, `.cargo/config.toml`, `.config/nextest.toml`) | **PASS** when configured via SchemaStore catalog (flags unknown keys with clear diagnostics) | Broken against live SchemaStore catalog |
| Diagnostics: syntax error / duplicate key | Caught (`expected ']'`, `duplicate key: name`) | Caught (`unexpected EOF`, `conflicting keys`) |
| Diagnostics: invalid `edition = "9999"` / unknown key | **Caught** (`the value must be one of ["2015", "2018", "2021", "2024"]`; `"bogus_unknown_field" is not allowed`) | **Missed (`0` diagnostics)** due to SchemaCatalog parse crash |
| Formatting on 5 repo TOMLs | `Cargo.toml` (`6.8 ms`) & `crates/vsp/Cargo.toml` (`7.4 ms`): canonical Cargo key/table order, **100% idempotent**, **all comments preserved**; `.cargo/config.toml`, `.config/nextest.toml`, `.rtk/filters.toml`: **0 diffs** (`0.5–1.0 ms`) | `Cargo.toml` (`18.0 ms`): changed; others: 0 diffs (`1.8–3.8 ms`), idempotent, comments preserved |

**Caveats for `T3.2` (`7.1`):**
1. Unlike universal `tamasfe.even-better-toml`, `tombi-toml.tombi` is **platform-specific** (`universal: false`); `vsp.lock.json` must record per-platform targets.
2. Offline mode (`tombi --offline`) emits 2 severity-2 warnings on `Cargo.toml` `[workspace.lints]` because embedded `tombi://www.schemastore.org/cargo.json` references remote `cargo-lints-{rust,clippy}.json`; this is non-fatal and absent when `schemastore.org` is reachable.
3. The October 2025 mise-vscode schema-completion caveat is resolved in `tombi@1.12.1`; conversely, unmaintained `tamasfe.even-better-toml@0.21.2` is now actively broken against live December 2026 SchemaStore.

---

### 6.2 `rust-analyzer.runnables.test.overrideCommand` with `cargo-nextest 0.9.154`

**Verdict: `FAIL` (blocking `⚙︎ Debug` lens regression) → `DEFER` auto-detected `rust-nextest` (`7.2`).**

Tested live by querying locked `rust-lang.rust-analyzer@0.4.3134` (and re-checking latest `0.4.3161`) via LSP `experimental/runnables` and `textDocument/codeLens` on a Cargo workspace fixture (`ra_probe`, with doctest, `tests::test_foo`, substring-colliding `tests::test_foo_bar`, `#[ignore] tests::test_ignored_case`, and `tests/integration_test.rs` including `#[ignore] integration_ignored`), then executing every emitted runnable command directly via `cargo-nextest 0.9.154` and auditing `extension/out/main.js`.

#### Verified Command Behavior (`▶︎ Run Test` / `▶︎ Run Tests` / `▶︎ Run Doctest`)

1. **Research candidate command FAILS on ignored tests:**
   ```json
   ["cargo", "nextest", "run", "--package", "${package}", "${target_arg}", "${target}", "--", "${test_name}", "${exact}"]
   ```
   - Single unit test (`tests::test_foo`): `rc=0` (`1 test run: 1 passed, 2 skipped`; `--exact` prevents running `test_foo_bar`).
   - Test module (`mod tests`): `rc=0` (empty `${exact}` cleanly elided).
   - Doctest (`add`): `rc=0` (RA keeps doctests as `kind: "cargo"` `cargo test --doc`, bypassing nextest).
   - **Ignored unit test (`tests::test_ignored_case`) & ignored integration test (`integration_ignored`): `rc=4` (`error: no tests to run`, `3 tests skipped`)** because `${include_ignored}` was omitted!
2. **Corrected Run command PASSES all Run lenses:**
   ```json
   ["cargo", "nextest", "run", "--package", "${package}", "${target_arg}", "${target}", "--", "${executable_args}"]
   ```
   (or explicit `["cargo", "nextest", "run", "--package", "${package}", "${target_arg}", "${target}", "--", "${test_name}", "${exact}", "${include_ignored}"]`; using `${executable_args}` also forwards `rust-analyzer.runnables.extraTestBinaryArgs`, including `--nocapture`, which `cargo-nextest 0.9.154` natively emulates after `--` along with `--exact`, `--ignored`, and `--include-ignored`).
   - `tests::test_foo`: `rc=0`, `Summary [0.092s] 1 test run: 1 passed, 2 skipped`.
   - `tests::test_ignored_case`: `rc=0`, `Summary [0.128s] 1 test run: 1 passed, 2 skipped`.
   - `integration_ignored`: `rc=0`, `Summary [0.148s] 1 test run: 1 passed, 1 skipped`.
   - `test-mod tests`: `rc=0`.
   - `doctest add`: `rc=0` (`cargo test --doc`).

#### Blocking Failure: `⚙︎ Debug` Lenses Silently No-Op

- Under `default` (`overrideCommand: null`), `textDocument/codeLens` emits `⚙︎ Debug` (`rust-analyzer.debugSingle`) with `kind: "cargo"` and `args: { cargoArgs, executableArgs, ... }`.
- Under **every** non-null `rust-analyzer.runnables.test.overrideCommand`, locked `rust-analyzer@0.4.3134` emits `⚙︎ Debug` (`rust-analyzer.debugSingle`) with **`kind: "shell"`** and `args: { program: "cargo", args: ["nextest", ...], cwd, environment }` — **omitting `cargoArgs` and `executableArgs`**.
- In `extension/out/main.js`, `debugSingle` (`wP` → `ec` → `ix`) immediately exits on `if (!Ga(e.args)) return;` where `function Ga(t) { return t.executableArgs !== void 0; }`.
- Result: **clicking `⚙︎ Debug` on any unit or integration test silently returns `undefined` with zero error UI** (`copyRunCommandLine` and `askBeforeUpdateTest` also fail the same `Ga()` guard).
- **Upstream regression check (`rust-lang.rust-analyzer@0.4.3161`, released `2026-12-21`):** Confirmed identical breakage (`executableArgs!==void 0` guard still present; `Debug` lens still emits `kind: "shell"`, `has_executableArgs: false`).
- **Recommendation for `T3.2`:** Per `tasks.md` `7.2` ("If 6.2 passed..."), **DEFER** auto-detected `rust-nextest` (since this repository itself contains `.config/nextest.toml`, auto-detecting `rust-nextest` would silently break test debugging in VS Code). If `rust-nextest` is later wanted before upstream RA fixes `debugSingle`, ship it strictly as manual `--with rust-nextest` (never auto-detected) with the `${executable_args}` command and an explicit Debug-lens warning.

---

### 6.3 `rust-analyzer.completion.termSearch.enable`, `typing.triggerChars`, and `testExplorer`

All three keys were verified in locked `rust-lang.rust-analyzer@0.4.3134/package.json` (`219` total settings) and exercised live against both `ra_probe` and this repository (`crates/vsp`).

| Key | Locked `0.4.3134` Schema & Default | Empirical Findings | Verdict |
|---|---|---|---|
| `rust-analyzer.completion.termSearch.enable` | `boolean`, default `false` (bounded by `completion.termSearch.fuel`, `integer`, default `1000`) | Cold completion latency spiked **`7.0×`** on `ra_probe` (`24.16 ms` → `169.0 ms`; warm `3.62–4.02 ms` vs `3.23–3.48 ms`) and **`5.1×`** on real workspace `crates/vsp/src/exit_codes.rs` (`32.25 ms` → `165.73 ms`; warm `3.79–4.02 ms` → `4.36–4.96 ms`). Added only `+2` items (`151` → `153`) and suggested infinite self-recursion (`_probe_ts(s)`) instead of `Some(s.len())`. | **REJECT** (keep out of `packs/rust.jsonc`) |
| `rust-analyzer.typing.triggerChars` | `null \| string`, default `"=."` | Tested `"=.{(<>"` via live `textDocument/onTypeFormatting` across 11 Rust contexts. Both VS Code `1.151.0` `rust/language-configuration.json` and RA `0.4.3134` omit `<`/`>` from `autoClosingPairs` (they auto-close `{`, `[`, `(`, `"`, `` ` ``). While `Vec<` (empty), `Vec::<`, `->{}`, and `use std::fmt::{Display;` worked cleanly and `a < b` / `a > b` / format strings returned `None`, typing `<` in front of an existing type (`let v: Vec<\|i32;`) inserted `>` **before** `i32` producing invalid **`let v: Vec<>i32;`**, and `{`/`(` overlaps ambiguously with VS Code's built-in `autoClosingPairs`. | **REJECT** (keep default `"=."`) |
| `rust-analyzer.testExplorer` | `boolean`, default `false` (`requiresWindowReloadOpts: ["rust-analyzer.testExplorer"]`) | Registers native VS Code `TestController` (`rustAnalyzerTestController`) with both Run (`experimental/runTest`) and Debug profiles, directly replacing retired `swellaby.vscode-rust-test-adapter`. Live `experimental/discoverTest` succeeded cleanly on `ra_probe` (`12` discovery notifications) and took only **`2.4 ms`** lazily on `crates/vsp` (`28` top-level package/integration targets with `canResolveChildren: true`, zero upfront `cargo test --list` stall). Caveat: requires a window reload when toggled. | **ACCEPT** (`7.4`: add `"rust-analyzer.testExplorer": true` in `packs/rust.jsonc` profile layer) |

**Other client-only rust-analyzer keys flagged in "Claims the report flags as unverified" (checked against locked `0.4.3134/package.json`):**
- `rust-analyzer.debug.engine`: exists (`string`, enum `["auto","llvm-vs-code-extensions.lldb-dap","vadimcn.vscode-lldb","ms-vscode.cpptools","webfreak.debug"]`, default `"auto"`).
- `rust-analyzer.restartServerOnConfigChange`: exists (`boolean`, default `false`).
- `rust-analyzer.statusBar.clickAction`: exists (`string`, enum `["stopServer","openLogs"]`, default `"openLogs"`).
- `rust-analyzer.statusBar.showStatusBar`: exists (`"always" | "never" | { documentSelector: [...] }`, default document selector for `rust`, `Cargo.toml`, `Cargo.lock`, RA output).
- `rust-analyzer.statusBar.documentSelector`: **does not exist** as a standalone key (it is a nested field inside `rust-analyzer.statusBar.showStatusBar`).

---

### 6.4 CodeLLDB (`vadimcn.vscode-lldb@1.12.3`) Standard Library Source Mapping

**Verdict: `PASS` via `"rust-analyzer.debug.sourceFileMap": "auto"` → `ACCEPT` for Group 7 (`7.4`); `REJECT` `lldb.launch.sourceMap`.**

1. **CodeLLDB (`vadimcn.vscode-lldb@1.12.3`) alone has no path-free stdlib mapping mechanism:**
   - `lldb.launch.sourceMap` (`package.json:495-505`, `scope: resource`) is a static `object` of `remotePrefix -> localPath` pairs passed verbatim to LLDB `target.source-map` in `adapter/codelldb`.
   - `lang_support/rust.py` runs `rustc --print=sysroot` solely to load `$SYSROOT/lib/rustlib/etc/lldb_lookup.py` and `lldb_commands` data formatters and sets `target.process.thread.step-avoid-regexp` to `^<?(std|core|alloc)::`; it does **not** run `settings set target.source-map`.
   - Setting `lldb.launch.sourceMap` in `packs/rust.jsonc` would require an absolute host path and violate `rust-toolchain-settings/spec.md`.
2. **Locked `rust-lang.rust-analyzer@0.4.3134` provides an official path-free mechanism (`"rust-analyzer.debug.sourceFileMap": "auto"`):**
   - In `0.4.3134/package.json`, `rust-analyzer.debug.sourceFileMap` declares `type: ["object", "string"], const: "auto"`, while its **default** is a broken Windows-style placeholder object `{"/rustc/<id>": "${env:USERPROFILE}/.rustup/toolchains/<toolchain-id>/lib/rustlib/src/rust"}`.
   - Verified in `0.4.3134/out/main.js` (`ix()` → `l2()`): when `rust-analyzer.debug.sourceFileMap === "auto"`, RA reads `RUSTC_TOOLCHAIN` from the runnable environment (verified live: `rust-analyzer@0.4.3134` populates `environment.RUSTC_TOOLCHAIN` on every runnable), runs `rustc -V -v`, extracts `commit-hash`, computes `path.normalize(RUSTC_TOOLCHAIN + "/lib/rustlib/src/rust")`, and injects `sourceMap: { "/rustc/<commit-hash>": "<sysroot>/lib/rustlib/src/rust" }` plus `sourceLanguages: ["rust"]` into CodeLLDB's launch configuration.
   - Verified locally on `rustc 1.96.0`: `commit-hash` `ac68faa20c58cbccd01ee7208bf3b6e93a7d7f96` matches the exact DWARF paths embedded in `libstd-*.rlib` (`/rustc/ac68faa20c58cbccd01ee7208bf3b6e93a7d7f96/library/...`), `$SYSROOT/lib/rustlib/src/rust/library/core/src/option.rs` exists, and CodeLLDB's bundled `lldb` accepts `settings set target.source-map /rustc/<hash> <sysroot>/lib/rustlib/src/rust`.
   - **Limitations:** Applies to debug sessions launched from rust-analyzer `⚙︎ Debug` lenses (not hand-written `.vscode/launch.json` configs) and requires `rustup component add rust-src` on the host. Zero absolute host path enters any pack or compiled setting.

---

### 6.5 Default `sessions.changes.testFilePatterns` vs Rust Test Layouts

**Verdict: `PASS` (mostly covered, 2 narrow Rust gaps) → `ACCEPT` minimal additive override in `packs/rust.jsonc` (`7.4`).**

Extracted verbatim from live VS Code `1.151.0` (`out/vs/workbench/workbench.desktop.main.js` `hTs` and `out/vs/sessions/sessions.desktop.main.js` `wRo`; `scope: 5` = `resource`):

```json
{
  "**/{test,tests,__tests__,Tests}/**": true,
  "**/*.{test,spec}.*": true,
  "**/{test_*,*_test,conftest}.py": true,
  "**/*_test.{go,rs,c,cc,cpp}": true,
  "**/*_{spec,test}.rb": true,
  "**/*.Tests/**": true,
  "**/*{Test,Tests}.{cs,java,kt,php,swift}": true
}
```

- **Already covered by VS Code `1.151.0` defaults:** `tests/**/*.rs`, `crates/*/tests/**/*.rs`, `src/tests/**/*.rs`, `src/foo/tests/bar.rs` (via `**/{test,tests,__tests__,Tests}/**`), and `*_test.rs` (via `**/*_test.{go,rs,c,cc,cpp}`).
- **Missed Rust test layouts:**
  - `**/tests.rs` (idiomatic Rust sibling test file for `#[cfg(test)] mod tests;` in `src/foo/tests.rs` or `src/tests.rs`).
  - `**/*_tests.rs` (plural test module file suffix).
  - Inline `#[cfg(test)] mod tests` inside regular `.rs` files cannot be separated by path-based globs.
- **Action for `7.4`:** Add `"sessions.changes.testFilePatterns": { "**/tests.rs": true, "**/*_tests.rs": true }` to `packs/rust.jsonc` workspace layer (and register `sessions.changes.testFilePatterns` as `scope: "workspace"` in `catalog/policy.jsonc` and `catalog/setting-scopes.json`). Do not duplicate `**/tests/**/*.rs` or `**/*_test.rs`.

---

### 6.6 `editor-experience-settings` Candidate Decisions & Group 0 Promotion

All 11 candidates from `specs/editor-experience-settings/spec.md`, all 4 Group 0 workbench navigation keys, and all 5 other Part 1(b) long-standing keys were checked against `catalog/settings-inventory.json` and live VS Code `1.151.0` (`b0a88f1ae0e77a6c2f8c67a67ff4f514ab307a97`). **Every candidate (`11/11`) is declared in the `1.151.0` baseline** (`0` missing).

#### 11 `editor-experience-settings` Candidates

| # | Key | Baseline `1.151.0` Declaration (Inventory + Live JS) | Decision | Reason |
|---|---|---|---|---|
| 1 | `workbench.editor.navigationScope` | Declared (`core`), `string`, enum `["default","editorGroup","editor"]`, default `"default"`, stable | **REJECT** | Default `"default"` preserves cross-split Go-Back/Go-Forward after Go-to-Definition; narrowing breaks multi-pane navigation. |
| 2 | `references.preferredLocation` | Declared (`builtin:references-view`), `string`, enum `["peek","view"]`, default `"peek"`, stable | **REJECT** | Already defaults to `"peek"` in `1.151.0`; setting it would be a redundant default. |
| 3 | `workbench.editor.wrapTabs` | Declared (`core`), `boolean`, default `false`, stable | **REJECT** | Personal viewport trade-off (multi-row tabs reduce vertical editor height on laptops); leave to `user.jsonc`. |
| 4 | `workbench.editor.pinnedTabsOnSeparateRow` | Declared (`core`), `boolean`, default `false`, stable | **REJECT** | Personal tab-bar layout choice (consumes an extra vertical row whenever any tab is pinned); leave to `user.jsonc`. |
| 5 | `workbench.settings.applyToAllProfiles` | Declared (`core`), `array`, default `[]`, **`scope: "application"` (`scope: 1`)** | **REJECT** | Application-scoped in VS Code `1.151.0`; cannot be managed by profile or workspace packs. |
| 6 | `workbench.editor.newTabButton` | Declared (`core`, const alias `cii`), `boolean`, default `false`, `tags: ["experimental","onExp"]` | **REJECT** | Experimental A/B rollout flag whose baseline default is already `false`; avoids experimental churn in `core-editor`. |
| 7 | `workbench.editor.experimental.emptyEditorHintActions` | Declared (`core`), `boolean`, default `true`, `tags: ["experimental","onExp"]` | **REJECT** | Experimental cosmetic empty-tab hint (only active when `workbench.editor.empty.hint == "text"`); no pack value. |
| 8 | `comments.thread.experimental.style` | Declared (`core`, const alias `yJ`), `string`, enum `["inline","floating"]`, default `"inline"`, `tags: ["experimental"]` | **REJECT** | Experimental UI widget; default `"inline"` avoids occluding code and avoids carrying an experimental key. |
| 9 | `keyboard.waylandKeymap` | Declared (`core`, const alias `STi`), `boolean`, default `true`, **`scope: "application"` (`scope: 1`)**, `tags: ["experimental"]`, Linux-only (`included: isLinux`), restart required | **REJECT** | Application-scoped, Linux-only, experimental, and already defaults to `true` in `1.151.0`. |
| 10 | `workbench.browser.userAgent` | Declared (`core`, const alias `PBo`), `string`, `scope: "window"` (`scope: 4`), dynamic Chromium/VS Code default | **REJECT** | Environment/project-specific override; a global UA override risks breaking OAuth/SSO or browser capability checks. |
| 11 | `sessions.changes.testFilePatterns` | Declared (`core`, const alias `syi`), `object`, `scope: "resource"` (`scope: 5`), default map covers `**/tests/**` and `*_test.rs` | **ACCEPT** (`packs/rust.jsonc` workspace only) | Add narrow Rust patterns `{"**/tests.rs": true, "**/*_tests.rs": true}` in `7.4` (see §6.5); do not add to `core-editor`. |

#### Group 0 Workbench Navigation Keys — Promotion to `core-editor`

| Key | `1.151.0` Default & Scope | Current Location | Promotion Decision | Reason |
|---|---|---|---|---|
| `editor.gotoLocation.multipleImplementations` | `"peek"` (`core`; `core-editor` sets `"goto"`, `rust` overrides `"peek"`) | `packs/rust.jsonc` profile | **REJECT promotion (keep in `rust`)** | `specs/rust-toolchain-settings/spec.md` explicitly mandates these four keys apply to presets including `rust` and **SHALL NOT change any other preset** (`general` invariant). Also, `search.quickOpen.includeSymbols: true` invokes workspace-wide LSP symbol searches on every `⌘P` keystroke, adding latency on large non-Rust monorepos, while `"goto"` remains intentional for single-impl OOP languages in `core-editor`. |
| `search.quickOpen.includeSymbols` | `false` (`core`, `boolean`) | `packs/rust.jsonc` profile | **REJECT promotion (keep in `rust`)** | Same as above; baseline default `false` confirmed against `1.151.0` inventory (also confirms Task `4.11`). |
| `outline.collapseItems` | `"alwaysExpand"` (`core`, `scope: language-overridable`, enum `["alwaysCollapse","alwaysExpand"]`) | `packs/rust.jsonc` profile | **REJECT promotion (keep in `rust`)** | Same as above; baseline default `"alwaysExpand"` confirmed against `1.151.0` inventory (also confirms Task `4.11`). |
| `breadcrumbs.symbolSortOrder` | `"position"` (`core`, `scope: language-overridable`, enum `["position","name","type"]`) | `packs/rust.jsonc` profile | **REJECT promotion (keep in `rust`)** | Same as above; baseline default `"position"` confirmed against `1.151.0` inventory. |

#### Other Part 1(b) Long-Standing Keys Verified Against `1.151.0` Inventory

All 5 additional long-standing keys flagged in Part 1(b) are confirmed declared in VS Code `1.151.0` (`catalog/settings-inventory.json` + live JS):
- `workbench.editor.customLabels.patterns`: `object`, default `{}` (already adopted in `packs/rust.jsonc` in `T2.2`).
- `diffEditor.hideUnchangedRegions.enabled`: `boolean` (already set in `packs/core-editor.jsonc`).
- `terminal.integrated.stickyScroll.enabled`: `boolean`, default `true` (already set in `packs/core-editor.jsonc`).
- `terminal.integrated.suggest.enabled`: `boolean`, default `true`, `restricted: true` (already set in `packs/core-editor.jsonc`).
- `search.followSymlinks`: `boolean`, default `true` (already set to `false` in `packs/core-editor.jsonc`).

---

### 6.7 Experimental TextMate WASM Tokenizer & GPU Renderer Measurements + GPU Fallback

**Verdict: `PASS` on macOS Apple Silicon (M2 Pro, macOS `27.3`, VS Code `1.151.0`); `Linux: not checked on macOS host` → `ACCEPT` strictly as opt-in `--with perf-experimental` (`7.5`), keep Task `6.7` unchecked until Linux run completes.**

#### VS Code `1.151.0` Schema Confirmation

- `editor.textMateWebAssembly`: `boolean`, default `false`, `scope: "window"`, `tags: ["experimental"]`, `experiment: { mode: "startup" }` ("Requires a window reload"). Switches the TextMate background worker from JS `vscode-textmate` + `onig.wasm` to `node_modules.asar.unpacked/vscode-textmate/release/wasm/vscode-textmate.wasm` (`752.3 KB`).
- `editor.experimentalGpuAcceleration`: `string`, enum `["off", "on", "editorView"]`, default `"off"`, `tags: ["experimental"]`. Activates `@vscode/editor-view` (`editor_view_wasm_bg-BfJ-4b5R.wasm`, `2.5 MB`) rendering onto `canvas.editorView-experimental-canvas`.

#### Local macOS Apple Silicon TextMate Tokenizer Benchmark (`ELECTRON_RUN_AS_NODE=1` on VS Code `1.151.0` Electron `43.8.13` / V8 `15.0`)

Warmup + 5 timed iterations using VS Code `1.151.0`'s bundled TextMate grammars and real repository corpora:

| Corpus | Lines | Tokens | JS `vscode-textmate` Median | WASM `vscode-textmate.wasm` Median | Local Speedup | 500-Line Token Parity |
|---|---:|---:|---:|---:|---:|---|
| Rust (`cli.rs`, `sync.rs`, `dev_ops.rs`, `policy.rs`) | `16,434` | `21,455` | `561.59 ms` | `166.23 ms` | **`3.38×`** | Exact (`7e97882ec2486117`) |
| JSON (`catalog/settings-inventory.json`) | `37,406` | `121,398` | `169.88 ms` | `99.85 ms` | **`1.70×`** | Exact (`cbe4b3fa637f33a7`) |
| Shell (`46` `.sh`/`.bats` files in `scripts/`) | `12,417` | `33,459` | `430.50 ms` | `137.12 ms` | **`3.14×`** | Exact (`e4c4128976a371f2`) |

Isolated line-state retention memory (`--expose-gc`, `53,840` retained `RuleStack` states across Rust + JSON):
- **JS:** JS heap delta `+3.91 MB` (`8.12 → 12.02 MB`); process RSS delta `+48.91 MB` (`82.25 → 131.16 MB`).
- **WASM:** JS heap delta `+1.50 MB` (`6.69 → 8.19 MB`, **`-61.6%`**); process RSS delta `+33.36 MB` (`80.28 → 113.64 MB`, **`-31.8%`**).

#### Live Isolated VS Code `1.151.0` Renderer & GPU Failure Fallback Tests (`crates/vsp/src/cli.rs`)

Each run launched an isolated `/Applications/Visual Studio Code.app/Contents/MacOS/Code --user-data-dir <tmp> --extensions-dir <tmp> --new-window --disable-extensions --remote-debugging-port=<port>` window and scrolled 59 animation frames via CDP:

| Profile | WebGPU Adapter | GPU Renderer Active | DOM `.view-line` Count | Median / p95 Frame Time | Avg FPS | `usedJSHeap` | Renderer Log & Health |
|---|---|---|---|---|---:|---:|---|
| Baseline (`textMateWasm: false`, `gpu: "off"`) | `apple / metal-3` | `false` | `39` | `16.7 / 17.5 ms` | `60.0` | `141.75 MB` | Clean DOM render (`alive: true`) |
| WASM tokenizer (`textMateWasm: true`, `gpu: "off"`) | `apple / metal-3` | `false` | `39` | `16.7 / 17.6 ms` | `59.9` | `215.44 MB` | Logged `[TextMate] using the WebAssembly build of vscode-textmate` (`alive: true`) |
| GPU on (`textMateWasm: true`, `gpu: "on"`) | `apple / metal-3` | **`true`** (`editor-view-gpu`, `canvas.editorView-experimental-canvas` `846×1017`) | **`1`** | **`8.3 / 17.3 ms`** | **`78.7`** (120 Hz cadence) | `204.43 MB` | Active Metal-3 GPU canvas + WASM tokenizer (`alive: true`) |
| **GPU failure fallback** (`gpu: "on"` + `--disable-gpu`) | `unavailable` (`requestAdapter returned null`) | `false` | **`39`** (full DOM fallback) | `8.3 / 16.7 ms` | `108.9` | `247.48 MB` | Logged `Error: create_surface failed: Failed to create surface for any enabled backend` in `@vscode/editor-view`, caught cleanly with **automatic DOM fallback** (`cli.rs` rendered intact, zero crash, `alive: true`) |

#### Linux Matrix Gap & Exact Linux Runner Commands

**Linux: not checked on macOS host** (no running Docker/Podman/Lima VM on this host). To complete Task `6.7` on a Linux x86_64/arm64 runner with VS Code `1.151.0` installed (e.g. `/usr/share/code`):

```bash
# 1. TextMate JS vs WASM tokenizer benchmark under VS Code 1.151.0 Electron Node:
ELECTRON_RUN_AS_NODE=1 /usr/share/code/code bench_67_textmate.cjs
ELECTRON_RUN_AS_NODE=1 /usr/share/code/code --expose-gc bench_67_mem.cjs js
ELECTRON_RUN_AS_NODE=1 /usr/share/code/code --expose-gc bench_67_mem.cjs wasm

# 2. Isolated live GPU renderer test (real X11/Wayland GPU session) and GPU failure fallback (xvfb-run + --disable-gpu):
TMPDIR_ISO=$(mktemp -d /tmp/vsp67_linux.XXXXXX)
mkdir -p "$TMPDIR_ISO/u/User" "$TMPDIR_ISO/e"
cat > "$TMPDIR_ISO/u/User/settings.json" <<'JSON'
{"editor.textMateWebAssembly":true,"editor.experimentalGpuAcceleration":"on","workbench.startupEditor":"none","security.workspace.trust.enabled":false}
JSON
# GPU-enabled run (on host with Vulkan/OpenGL/Wayland display):
/usr/share/code/code --user-data-dir "$TMPDIR_ISO/u" --extensions-dir "$TMPDIR_ISO/e" --new-window --disable-extensions --remote-debugging-port=19223 crates/vsp/src/cli.rs
# GPU-failure fallback run (headless CI via xvfb-run + --disable-gpu):
xvfb-run -a /usr/share/code/code --user-data-dir "$TMPDIR_ISO/u" --extensions-dir "$TMPDIR_ISO/e" --new-window --disable-extensions --disable-gpu --remote-debugging-port=19224 crates/vsp/src/cli.rs
# Inspect "$TMPDIR_ISO/u/logs/*/window1/renderer.log" for "[TextMate] using the WebAssembly build" and DOM fallback after create_surface failure, then rm -rf "$TMPDIR_ISO".
```

---

### 6.8 Registry Signature Verification Outside VS Code

**Verdict: `PASS` → `ACCEPT` for Group 7 (`7.8`).**

1. **Visual Studio Marketplace (`Microsoft.VisualStudio.Services.VsixSignature` `.sigzip`):**
   - **Usable standalone verifier:** Microsoft's native `vsce-sign` binary (`@vscode/vsce-sign@2.1.1`, native binary `2.0.8` covering 9 targets: `darwin-{arm64,x64}`, `win32-{arm64,x64}`, `linux-{x64,arm64,arm}`, `alpine-{x64,arm64}`), bundled in VS Code installations at `<app>/node_modules.asar.unpacked/@vscode/vsce-sign/bin/vsce-sign` and distributed on npm as `@vscode/vsce-sign`.
   - `otool -L` confirms `vsce-sign` links strictly against OS frameworks (`Security`, `CryptoKit`, `Foundation`, `libSystem`) with **zero dependency on a running VS Code or Electron process**.
   - **Live standalone verification results (`vsce-sign verify --package <vsix> --signaturearchive <sigzip> --verbose`):**
     - `tombi-toml.tombi@1.12.1` (`darwin-arm64`): **exit `0`** (`925.5 ms`) — all 10 policies succeeded (`ManifestPackageIntegrityPolicy`, primary + timestamp integrity/validity/X.509 trust, `RepositoryCountersignaturePolicy`).
     - `tamasfe.even-better-toml@0.21.2` (`universal`): **exit `0`** (`750.0 ms`).
     - `rust-lang.rust-analyzer@0.4.3134` (`darwin-arm64`): **exit `0`** (`404.5 ms`).
     - `editorconfig.editorconfig@0.18.2` (`universal`): **exit `0`** (`397.7 ms`).
     - **Negative test — 1-byte tampered VSIX (`editorconfig@0.18.2`):** **exit `30`** (`230.7 ms`, rejected).
     - **Negative test — cross-extension signature mismatch:** **exit `30`** (`192.0 ms`, rejected).
   - **Limitation:** `@vscode/vsce-sign` carries a proprietary Microsoft license (`SEE LICENSE IN LICENSE.txt`) and cannot be vendored into `vsp`. When `vsce-sign` is not installed on the host/CI runner, `vsp` must fall back to recording `signatureStatus: "unverified"` and reporting it in `vsp doctor`.
2. **Open VSX (`files.signature` `.sigzip` + `files.publicKey`):**
   - Open VSX `.sigzip` archives contain `.signature.manifest`, a 64-byte raw **Ed25519** signature (`.signature.sig`) over the VSIX bytes, and a 0-byte `.signature.p7s`.
   - `vsce-sign` rejects Open VSX `.sigzip` with **exit `6`** (`SignatureIsEmpty`, because `.signature.p7s` is 0 bytes).
   - Verified standalone outside VS Code via standard OpenSSL: `openssl pkeyutl -verify -pubin -inkey ovx-pubkey.pem -rawin -in tombi-1.12.1-darwin-arm64.ovx.vsix -sigfile .signature.sig` → **exit `0` (`Signature Verified Successfully`)**.
   - **Trust-anchor caveat:** Verifying Open VSX signatures safely requires pinning the Open VSX public key (not fetching `files.publicKey` unpinned from the same download channel). Defer Open VSX Ed25519 verification until `vsp` pins extensions from Open VSX; use `vsce-sign` for Marketplace pins in `7.8`.

---

### 6.9 Status of `extensions.experimental.affinity` & Experimental Settings Register

**Verdict: `PASS` → `ACCEPT` keeping `extensions.experimental.affinity` in `packs/rust.jsonc` and encoding the Experimental Settings Register in Group 7 (`7.7`).**

- **`extensions.experimental.affinity` on VS Code `1.151.0`:** Confirmed in `catalog/settings-inventory.json` and `workbench.desktop.main.js` — **still experimental** (key name unchanged, not graduated to a stable key, not deprecated). Schema: `type: "object"`, `default: {}`, `patternProperties: { "([a-z0-9A-Z][a-z0-9-A-Z]*)\\.([a-z0-9A-Z][a-z0-9-A-Z]*)$": { "type": "integer", "default": 1 } }`, `additionalProperties: false`, description: `"Configure an extension to execute in a different extension host process."`. Currently set in `packs/rust.jsonc` profile layer to `{"rust-lang.rust-analyzer": 1}` (isolates rust-analyzer into a dedicated extension host process).

#### Experimental Settings Register (Baseline `1.151.0`, `2026-12-21`)

All experimental or preview settings carried by shipped packs (plus the opt-in `perf-experimental` pack planned for `7.5`), audited against VS Code `1.151.0` (`b0a88f1ae0e77a6c2f8c67a67ff4f514ab307a97`) and locked extension manifests, graded per `specs/editor-experience-settings/spec.md` (`measured by the vendor`, `measured locally`, or `anecdotal`):

| Setting Key | Pack & Layer | Value | VS Code `1.151.0` Status | Baseline Checked | Evidence Grade | Rationale |
|---|---|---|---|---|---|---|
| `extensions.experimental.affinity` | `rust` (`profile`) | `{"rust-lang.rust-analyzer": 1}` | Experimental (not graduated; unchanged in `1.151.0`) | `1.151.0` | `anecdotal` | Isolates `rust-lang.rust-analyzer` in a dedicated extension host process so heavy LSP traffic does not stall other extensions. |
| `diffEditor.experimental.showMoves` | `core-editor` (`profile`) | `true` | Experimental key name (unchanged in `1.151.0`, no deprecation) | `1.151.0` | `anecdotal` | Highlights moved code blocks in diffs instead of separate delete+insert hunks. |
| `chat.agentHost.mcpSkills.enabled` | `ai-agents`, `ai-copilot` (`profile`) | `false` | `tags: ["experimental", "advanced"]` | `1.151.0` | `anecdotal` | Explicitly disables experimental MCP-loaded skills by default for agent autonomy safety. |
| `chat.mcp.discovery.enabled` | `ai-agents`, `ai-copilot` (`profile`) | `false` | `tags: ["experimental"]` | `1.151.0` | `anecdotal` | Prevents auto-importing third-party MCP server configs from other installed applications. |
| `chat.tools.compressOutput.enabled` | `ai-agents`, `ai-copilot` (`profile`) | `true` | `tags: ["preview"]` | `1.151.0` | `anecdotal` | Compresses large tool output payloads in chat agent turns. |
| `rust-analyzer.diagnostics.experimental.enable` | `rust` (`workspace`, `pinnedByIntent`) | `false` | Experimental RA diagnostics (`default: false` in `0.4.3134`) | `1.151.0` | `anecdotal` | Explicitly pinned `false` by intent to prevent false-positive experimental diagnostics if upstream flips the default. |
| `editor.textMateWebAssembly` | `perf-experimental` (`profile`, opt-in `--with` in `7.5`) | `true` | `tags: ["experimental"]`, `experiment: { mode: "startup" }` | `1.151.0` | `measured locally` | Measured locally on macOS Apple Silicon (M2 Pro, `1.151.0`): `3.38×` faster Rust, `1.70×` JSON, `3.14×` Shell, `-61.6%` JS heap delta, exact token parity; vendor-measured `2–3×`. Linux pending. |
| `editor.experimentalGpuAcceleration` | `perf-experimental` (`profile`, opt-in `--with` in `7.5`) | `"on"` | `tags: ["experimental"]`, enum `["off","on","editorView"]` | `1.151.0` | `measured locally` | Measured locally on macOS Apple Silicon (Metal-3, `1.151.0`): `editor-view-gpu` drops DOM lines `39 → 1`, median scroll frame time `16.7 → 8.3 ms` (`120 Hz` cadence), clean DOM fallback on `--disable-gpu`; vendor-measured 115 vs 68 fps on 5K. Linux pending. |
