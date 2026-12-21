# Proposal: Adopt the December 2026 research on VS Code tweaks, extension-development skills and extension vetting

## Why

The policy catalog targets VS Code 1.147 while Stable has moved to 1.151 on a weekly release train, so packs now carry deprecated agent keys, the autonomy deny-list predates the agent-host, sandbox and MCP settings, and digest pinning alone no longer covers how extensions were compromised in 2026. The research stored under [`research/`](research/README.md) lists what to change; this change adopts all of it, gated by the evidence grade each recommendation carries. It also records the Rust symbol-navigation work that opened the same session and has already landed.

## What Changes

### Rust symbol navigation (landed in `dea1d11`)

- The `rust` pack hides re-exports from workspace symbol search, hides import sites from Find All References, omits a type's own derive impls from Go to Implementations, and analyses with all Cargo features.
- For the Rust preset only, Go to Implementations peeks when there are several results, Quick Open includes symbols, the Outline starts collapsed and breadcrumb symbols sort by type.
- The three workbench keys are registered as profile-scoped in both policy catalogs.
- The `rust` digests in the golden oracle were re-baselined by hand, which is what motivates the `vsp dev golden` command below.

Evidence: [`research/research-rust-symbol-navigation.md`](research/research-rust-symbol-navigation.md), [`reviews/review-rust-preset-navigation.md`](reviews/review-rust-preset-navigation.md) and [`snapshots/rust-symbol-navigation-implementation.md`](snapshots/rust-symbol-navigation-implementation.md).

### Policy catalog currency

- Raise the policy baseline from VS Code 1.147 to 1.151 and define how the baseline tracks the weekly release train.
- Forbid keys that were removed or tied to the deprecated Local harness: `chat.permissions.default`, `chat.agent.sandbox.fileSystem.mac`, `chat.agent.sandbox.fileSystem.linux`, `chat.agent.sandbox.retryWithAllowNetworkRequests`, `vscode.temporaryDefaultToLocalHarness`, `rust-analyzer.check.invocationLocation`, `rust-analyzer.cargo.buildScripts.invocationLocation`.
- Add a deprecated-key list with removal dates. **BREAKING**: `chat.detectParticipant.enabled` and `chat.useNestedAgentsMdFiles` leave the `ai-agents` and `ai-copilot` packs.
- Add value-level lints: legacy `extensions.autoUpdate` values, and pinned `diffEditor.diffAlgorithm` / `mergeEditor.diffAlgorithm`.
- **BREAKING**: the Default-profile expectation for `extensions.autoUpdate` changes from boolean `false` to `"off"`, with the legacy value accepted during migration.
- Add an inventory check so a key enters a pack only when the baseline VS Code or a pinned extension manifest declares it.
- Add a host support check to `vsp doctor` for operating systems the baseline VS Code no longer supports.

### Agent autonomy

- Extend the autonomy deny-list to the agent-host, sandbox-escape, plugin, MCP auto-start, browser-use, credential-forwarding and auto-accept settings named in the research.
- Add safe agent defaults to the AI packs in the profile layer: manual approvals, sandbox on, no unsandboxed commands, network off with an allow-list, no dev-tool cache access, no forwarded Git credentials, forced review of sensitive paths.
- Allow one narrow, value-aware exception so `chat.tools.edits.autoApprove` can carry `false`-only entries.
- Audit workspace files for deny-listed autonomy keys, since workspace settings override the profile.
- Keep cost-bearing and experimental agent features out of shared presets, and make AI-off composition set `chat.disableAIFeatures`.

### Rust toolchain settings

- Add the rust-analyzer refinements from the research: hover detail, inlay hints, completion filtering and `references.excludeTests` in the profile layer.
- Remove keys that equal the pinned rust-analyzer default, keeping a short pinned-by-intent list with reasons.
- Add packs for cargo-nextest runnables (opt-in or auto-detected via `.config/nextest.toml`) and for an opt-in "deep-dive" hint set.
- Document per-workspace overrides for large workspaces instead of baking them into the baseline.
- Add tab labels for `mod.rs`, `lib.rs` and `main.rs`, a coverage task, and the std source map for CodeLLDB once its key is verified.

### Editor experience and performance

- Add an opt-in pack for the experimental WASM tokenizer and GPU renderer.
- Add an opt-in pack for large repositories (Git detection, untracked-change grouping, watcher excludes).
- Evaluate the "not re-verified" workbench keys against the 1.151 inventory and adopt or reject each with a recorded reason.
- Report watcher limits on Linux in `vsp doctor`.

### Extension vetting

- **BREAKING**: replace `tamasfe.even-better-toml` with `tombi-toml.tombi` across all presets after a validation task passes; never ship both.
- Diff the extension manifest on every pin bump and fail on new `extensionPack` or `extensionDependencies` entries.
- Verify the Marketplace signature in addition to the SHA-256 pin.
- Manage `extensions.autoUpdateDelay` and report trusted-publisher extensions, which are exempt from it.
- Generate an `extensions.allowed` policy fragment from the publisher allowlist.
- Support version-scoped compromise records and add the 2026 incident IDs after confirming each against its primary advisory.
- Add a metadata audit that reads install counts, release dates and registry availability from the registries instead of hand-curating them.
- Flag extensions that activate on `*` or `onStartupFinished`, and extensions made redundant by built-in features.

### Keybindings management

- Add a `keybindings` section to packs and manage `keybindings.json` per profile: merge by `(key, command, when)`, remove only what vsp wrote, report conflicts, never override silently.
- Ship an initial set for rust-analyzer commands that have no default binding.

### Extension-development skills

- Add a canonical 7-skill tree under `skills/`: 5 extension-development skills (`vscode-extension-core`, `vscode-extension-ui`, `vscode-extension-language`, `vscode-extension-ship`, `vscode-extension-ai-mcp`, with testing remaining in `ship`) packaged in a local 5-skill `chatSkills` VSIX, plus 2 repo-contributor skills outside the VSIX (a trimmed recovery of `5eeed49` `vscode-config` with an explicit coverage map calling `vsp dev validate` / `vsp diff`, and `vsp-profile-authoring`), with lint scripts, guardrails, an evaluation set, and `scripts/sync-skills.sh --check` mirroring only the 7 owned names.

## Capabilities

### New Capabilities

- `settings-policy-currency`: baseline version tracking, forbidden and deprecated keys, value-level lints, the settings inventory check, and host support reporting.
- `agent-autonomy-policy`: which agent settings are denied at every layer, which safe defaults the AI packs carry, and how workspace files are audited.
- `rust-toolchain-settings`: what the `rust` pack and its opt-in companions configure, including symbol navigation, and the rule against default-valued keys.
- `editor-experience-settings`: opt-in experimental rendering and large-repository packs, and the adopt-or-reject record for evaluated workbench keys.
- `extension-vetting`: manifest diffing, signature verification, update cooldown, allow-list generation, version-scoped compromise records, the metadata audit and activation audit.
- `keybindings-management`: declarative, per-profile keybinding management with provenance and conflict reporting.
- `extension-dev-skills`: the agent skill suite for building VS Code extensions and repo-contributor workflows, its guardrails, mirror contract and evaluation contract.

### Modified Capabilities

None. The specs under `openspec/specs/` describe the retired shell tooling; the v3 capabilities introduced by `unify-vsp-cli-and-composition` are not archived yet, so this change adds requirements under new capabilities rather than delta-editing theirs.

## Impact

- **Already landed:** commit `dea1d11` on `feat/rust-symbol-navigation` changed `packs/rust.jsonc`, its legacy mirror, both policy catalogs, the golden fixture and the changelog. Group 0 of `tasks.md` records it as done.
- **Catalog and packs:** `catalog/policy.jsonc`, `catalog/setting-scopes.json`, `catalog/extensions.jsonc`, `vsp.lock.json`, `packs/rust.jsonc`, `packs/core-editor.jsonc`, `packs/ai-agents.jsonc`, `packs/ai-copilot.jsonc`, and new packs (`rust-nextest`, `rust-deep-dive`, `perf-experimental`, `large-repo`). Existing 15 presets keep `modules/` / `profiles/` mirrors through this change, while new Groups 7–8 packs (`rust-nextest`, `rust-deep-dive`, `perf-experimental`, `large-repo`, keybindings) are Rust-only with zero new `modules/` directories.
- **Engine:** `crates/vsp/` policy checks, the pack schema (new `keybindings` section), `sync` and the `vsp-plan/v1` planner, `doctor` categories, and `dev` subcommands for pins, audit and golden digests.
- **Golden digests:** every pack edit re-baselines `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`. Edits to `core-editor` and the AI packs move all 15 presets and the 22 legacy aliases. This ends the "frozen v2.1 checksums" guarantee recorded in the changelog and replaces it with a regenerated oracle.
- **New trees:** a `skills/` directory for the seven canonical skills (five packaged in the local `chatSkills` VSIX, two repo-contributor skills outside it) and their evaluation set.
- **Dependencies:** network access to the Marketplace gallery and Open VSX APIs for the metadata audit (maintainer command only; offline runs report incomplete observation with exit `7`). Node.js for the skill lint scripts, at development time only.
- **Users:** presets change behaviour for agent sessions (sandbox on, network off by default), TOML editing (Tombi), and Rust hovers and hints. `vsp doctor` gains findings that may fail `--strict` on existing installs until `extensions.autoUpdate` is migrated.
- **Related changes:** `harden-extension-supply-chain` is superseded and its remaining tasks are not picked up here. `unify-vsp-cli-and-composition` owns the lock tiers this change extends. `add-rust-semantic-explorer` holds the split-out Rust semantic explorer prototype (former Group 10).
