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
