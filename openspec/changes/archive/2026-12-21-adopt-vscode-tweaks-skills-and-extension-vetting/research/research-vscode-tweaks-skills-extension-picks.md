<!--
Provenance: Claude Research report, generated 2026-12-17 for this change.
Prompt: prompts/deep-research-vscode-tweaks-skills-extensions-prompt.md
The report text below is stored as delivered; the only edit is that tracking
query strings were removed from two source links ([12] and [41]). Bracketed
numbers refer to the Sources list at the end of this file. Where the report and
this repository disagree, research/README.md records the difference; the report
itself is not corrected.
-->

# VS Code Tweaks, Agent Skills for Extension Development, and Extension Picks for vsp (December 2026)

The highest-value next step for vsp is no longer more editor polish. Make three changes: (1) track the weekly VS Code release train (1.147 to 1.151 shipped between 18 November and 15 December 2026) for value-level changes and deprecations, (2) extend the autonomy deny-list to the new agent-host, sandbox and MCP settings, several of which default to permissive values, and (3) treat extension manifests (`extensionPack`/`extensionDependencies`) and publisher-account compromise as first-class supply-chain risks. On the Rust side, a dozen newer rust-analyzer settings are worth adding, and some of your current keys now just restate defaults. No existing extension gives you the "Rust semantic explorer" you want, so it is worth building, and no high-quality public Agent Skill for VS Code extension development exists yet either.

## TL;DR

- **Tweaks:** VS Code now ships weekly. Latest Stable is 1.151 (15 Dec 2026), and 1.152 is in Insiders. Adopt `editor.textMateWebAssembly` and `editor.experimentalGpuAcceleration` as opt-in "retina/perf" UX settings. Stop pinning `diffEditor.diffAlgorithm`, because the WASM diff became the default in 1.151. Migrate from `chat.permissions.default` to `chat.defaultConfiguration` before the Local harness is removed in February 2027. For Rust, add `procMacro.processes`, `references.excludeTests`, `completion.hideDeprecated`, `diagnostics.warningsAsHint`, `runnables.test.overrideCommand` (for nextest) and a short list of inlay-hint and hover refinements, and delete keys that now equal their defaults.
- **Agent skills:** The public skills for VS Code extension development are fragmentary. awesome-copilot's `vscode-ext-commands` covers only commands, community packs are unvetted, and Microsoft's own built-in `agent-customization` skill says "DO NOT USE FOR … VS Code extension development." Build a small suite (core, tree/webview UI, LSP/language features, test-and-publish) and ship it both as `.github/skills/` folders and through the `chatSkills` contribution point. Note that Claude Code's VS Code integration does not read `chatSkills`. For the Rust explorer, use `cargo metadata` for the workspace/crate/target layer plus rust-analyzer document symbols through `vscode.executeDocumentSymbolProvider`. Keep rustdoc JSON as an optional nightly-only "public API" view, because it is still unstable.
- **Extension picks and supply chain:** Replace `tamasfe.even-better-toml` (Taplo is unmaintained per its own issue #715, opened December 2024) with `tombi-toml.tombi` after testing. Keep the existing core picks, add publisher-plus-version allow-listing, and diff `extensionPack`/`extensionDependencies` between pinned versions. The 2026 incidents (GlassWorm's transitive-dependency waves on Open VSX, and the Nx Console 18.95.0 compromise that led to the GitHub internal-repo breach) show that pinning digests alone is not enough. You also need manifest-diffing, an update cooldown, and an alert when trusted-publisher extensions change, because those are exempt from VS Code's auto-update delay.

---

## Part 1 — More VS Code tweaks

### Version context you need for the forbidden-keys list

VS Code moved to a weekly cadence in 2026 (1.115 shipped 8 April and 1.116 on 15 April).[1] Recent Stable releases: 1.147 (18 Nov), 1.148 (25 Nov), 1.149 (2 Dec, patched in 1.149.1 for security issues), 1.150, and 1.151 (15 Dec).[2][3][4][5] Because releases are small, most changes ship behind experimental settings, so "value-level" deprecations matter as much as removed keys.[6]

**Deprecations, renames and value changes to encode (1.123 → 1.151):**

| Key / value | Status | Since | Action for vsp |
|---|---|---|---|
| `chat.permissions.default` | Local-harness only; the Local harness is deprecated and will be removed in February 2027 | deprecated 1.146 | Forbid.[7] Use `chat.defaultConfiguration` (`{ "mode": "interactive", "approvals": "manual" }`)[7] |
| `chat.detectParticipant.enabled`, `chat.useNestedAgentsMdFiles`, `chat.subagents.allowInvocationsFromSubagents` | Configure only the Local harness | 1.146 | Mark deprecated; becomes dead config in Feb 2027 |
| `vscode.temporaryDefaultToLocalHarness` (enterprise override) | Ends with the Local harness, Feb 2027 | 1.146 | Forbid in profile/workspace[8] |
| `chat.agent.sandbox.fileSystem.mac`, `chat.agent.sandbox.fileSystem.linux` | Deprecated platform-specific settings | ~1.141 | Forbid. Use `chat.agent.sandbox.fileSystem.userConfiguredPaths`[9] |
| `chat.agent.sandbox.retryWithAllowNetworkRequests` | Preview, deprecated, Local harness only | ~1.141 | Forbid[7] |
| `chat.tools.autoApprove` | Renamed to `chat.tools.global.autoApprove` with no migration (per a DeepWiki summary of vscode-docs; not confirmed in release notes) | 2025 | Keep **both** names on the autonomy deny-list[10][11] |
| `extensions.autoUpdate` values `true`, `false`, `onlyEnabledExtensions`, `delayed` | Setting now accepts only `on`/`off`; legacy values are migrated | 1.125 | Value-level lint[12] |
| `diffEditor.diffAlgorithm` / `mergeEditor.diffAlgorithm` | The Rust/WASM algorithm (`@vscode/diff`) is the default | experimental 1.148 → default 1.151 | Don't pin `"advanced"`; that now opts *out* of the faster engine[13][14] |
| `ChatAgentSandboxEnabled` device policy | Sets only a default users can override; no longer enforces for Agent Host (per WindowsForum's 1.141 coverage) | 1.141 | Use managed settings `"sandbox": { "enabled": true, "allowBypass": false }` instead[15] |
| macOS Ventura/Sonoma, 32-bit ARM Linux | Desktop deprecated in 1.147; FAQ names 1.150 as the last supported release | 1.147 | Add a host check to `vsp doctor`, since your Apple Silicon users on Sonoma are affected[16][5] |

The 1.148 and 1.151 release notes list "None" under new deprecations.[14]

### (a) Rust and rust-analyzer

Every server-side key below was checked against the current rust-analyzer configuration book, which is generated from `config.rs`. Server settings go in the **workspace** layer (they are team-shareable tool semantics) unless noted. All are stable config unless the docs say "experimental".

**Remove (now equal to the default):** `cachePriming.numThreads: "physical"` (default is `"physical"`), `inlayHints.genericParameterHints.const.enable: true` (default `true`), `hover.dropGlue.enable: true` (default `true`), `cargo.allTargets` if you set it (default `true`), and `imports.granularity.group: "crate"` / `imports.prefix: "crate"` (both default to `"crate"`).[17] Keeping them is harmless, but it hides real intent in your diffs.

**Also forbid:** `rust-analyzer.check.invocationLocation` and `rust-analyzer.cargo.buildScripts.invocationLocation`. They no longer appear in the configuration reference. Also forbid `rust-analyzer.inlayHints.reborrowHints.enable`, which is documented as deprecated in favour of `inlayHints.expressionAdjustmentHints.enable`.[17]

**Add — workspace layer**

| Key | Value | Default | What it does / why | Downside |
|---|---|---|---|---|
| `rust-analyzer.procMacro.processes` | `2` (raise to 3–4 on proc-macro-heavy monorepos) | `2` | Number of parallel `proc-macro-srv` processes. New in the July 2026 changelog (v0.3.2971 shares proc-macro servers across workspaces using two processes; v0.3.2989 respawns them after they stop) | Each process costs memory[18][19] |
| `rust-analyzer.references.excludeTests` | `true` (profile if personal) | `false` | Excludes tests from find-all-references **and call hierarchy**; big signal-to-noise win in large crates | Hides test call sites[17] |
| `rust-analyzer.check.ignore` | e.g. `["dead_code"]` during refactors | `[]` | Suppress specific flycheck diagnostics | Can mask real issues; keep empty in baseline |
| `rust-analyzer.diagnostics.warningsAsHint` | e.g. `["unused_variables"]` | `[]` | Downgrades noisy warnings to faded hints (out of the Problems panel) | Team policy decision |
| `rust-analyzer.diagnostics.experimental.enable` | `false` (explicit) | `false` | Keep off: "more false positives than usual" | — |
| `rust-analyzer.cargo.extraEnv` / `check.extraEnv` | e.g. `{ "CARGO_PROFILE_DEV_DEBUG": "line-tables-only" }` | `{}` | Smaller RA target dir and faster checks | Affects RA's builds only (with `targetDir: true`) |
| `rust-analyzer.cargo.cfgs` | keep default `["debug_assertions","miri"]`, append project cfgs | as shown | Lets RA analyze cfg-gated code paths; `!name` disables | Wrong cfgs make code invisible |
| `rust-analyzer.cargo.configPath` / `cargo.metadataExtraArgs` | only when needed | `null` / `[]` | Newer keys: pass a consistent `.cargo/config.toml` to every RA cargo call, or flags only to `cargo metadata` | — |
| `rust-analyzer.check.targets` | e.g. `["aarch64-apple-darwin","x86_64-unknown-linux-gnu"]` for cross-platform crates | `null` | Flycheck for several targets | Multiplies check time; use per repo, not in the baseline |
| `rust-analyzer.check.overrideCommand` + `check.invocationStrategy: "once"` | only for huge workspaces / non-Cargo builds | `null` / `per_workspace` | `invocationStrategy` **only takes effect with overrideCommand**; supports `{saved_file}` and `{label}` (the latter behaves like `check.workspace: false`) | Custom command must emit JSON[20][17] |
| `rust-analyzer.files.exclude` | e.g. `["vendor","third_party/big"]` | `[]` | Removes paths from RA's VFS (relative paths, **no globs**); pair with `files.watcherExclude` | —[17] |
| `rust-analyzer.vfs.extraIncludes` | generated-code dirs | `[]` | Include build-system-generated sources | — |
| `rust-analyzer.runnables.test.overrideCommand` | nextest, see below | `null` | Routes Run/Debug lenses and test runnables through cargo-nextest | Test before shipping |
| `rust-analyzer.runnables.extraTestBinaryArgs` | `["--nocapture"]` (default) or `[]` with nextest | `["--nocapture"]` | libtest args | — |
| `rust-analyzer.imports.granularity.enforce` | `true` for teams with a strict style | `false` | Enforces granularity on all files, not only per-file consistency | Rewrites existing import style on edits |

nextest wiring: the documented placeholders are `${package}`, `${target_arg}`, `${target}`, `${test_name}`, `${exact}`, `${include_ignored}` and `${executable_args}`.[17] A starting point to validate is `["cargo","nextest","run","--package","${package}","${target_arg}","${target}","--","${test_name}","${exact}"]`. Mark this "worth testing": whether nextest accepts every libtest flag RA passes through was not verified.

**Add — profile layer (personal UX)**

| Key | Value | Default | Effect |
|---|---|---|---|
| `rust-analyzer.completion.hideDeprecated` | `true` | `false` | Omits deprecated items instead of striking them through |
| `rust-analyzer.completion.termSearch.enable` | `true` (worth testing) | `false` | Term-search snippets such as `Some(foo.bar().baz())`; cost bounded by `completion.termSearch.fuel` (default 1000)[17] |
| `rust-analyzer.completion.excludeTraits` / `completion.autoimport.exclude` | e.g. exclude `core::borrow::Borrow` methods (already default) | see docs | Removes trait-method spam from completion |
| `rust-analyzer.hover.maxSubstitutionLength` | `40` or `"hide"` | `20` | Generic-substitution display on hover |
| `rust-analyzer.hover.show.fields` / `hover.show.enumVariants` / `hover.show.traitAssocItems` | `10` / `10` / `10` | `5` / `5` / `null` | Richer type hovers |
| `rust-analyzer.hover.memoryLayout.niches` | `true` | `false` | Shows niche info (pairs with your memoryLayout hover) |
| `rust-analyzer.inlayHints.implicitDrops.enable` | `"never"` → try `"always"` in a "deep-dive" UX pack | `"never"` | Shows where values drop |
| `rust-analyzer.inlayHints.rangeExclusiveHints.enable` | `true` | `false` | Marks exclusive range ends |
| `rust-analyzer.inlayHints.parameterHints.missingArguments.enable` | `true` | `false` | Names missing arguments at call sites |
| `rust-analyzer.inlayHints.closureCaptureHints.enable` | `true` | `false` | Shows closure captures (useful for move/borrow debugging) |
| `rust-analyzer.inlayHints.expressionAdjustmentHints.enable` | `"reborrow"` or `"never"` | `"never"` | Replacement for deprecated `reborrowHints` |
| `rust-analyzer.inlayHints.typeHints.hideClosureParameter` | `true` | `false` | Reduces closure clutter |
| `rust-analyzer.lens.references.method.enable` / `lens.references.enumVariant.enable` | `true` on big screens only | `false` | Reference counts for methods and variants (CPU cost on large files) |
| `rust-analyzer.semanticHighlighting.punctuation.separate.macro.bang` | `true` | `false` | Separate token for the `!` of macro calls |
| `rust-analyzer.typing.triggerChars` | `"=.{(<>"` (worth testing) | `"=."` | Enables the smart `{`, `(`, `<`, `>` on-typing edits listed in the docs[17] |

**Large multi-crate workspaces and Apple Silicon.** In order of evidence:
1. Keep `cargo.targetDir: true` (you have it). It avoids `Cargo.lock` contention at the cost of duplicate artifacts.[17]
2. For very large workspaces, switch flycheck to `check.workspace: false` (checks only the current package via `-p`), or use an `overrideCommand` with `{label}`.
3. `lru.capacity` (default 128 syntax trees) and `numThreads` exist but have no documented sizing guidance.[17] Treat any tuning as anecdotal.
4. `cargo.noDeps: true` gives a fully offline, dependency-less analysis.[17] It is useful only for emergency triage.
5. `rust-analyzer.toml` project config exists but is marked "work in progress; many options aren't supported".[17] Don't migrate vsp's output to it yet.

2026 server-side changes worth knowing (from the weekly changelogs as summarised on daily.dev; the primary is rust-analyzer.github.io): next trait-solver work continues (`rustc_next_trait_solver` bumps, next-solver generics fixes, solver querification for performance in v0.3.3089 on 19 Oct 2026), signature reuse for faster inference (v0.3.3041), `cfg!()` completions (v0.3.3057), hover on `#[cfg]` predicates, and a semantic-token cache that persists across refresh (v0.3.3065). The project also restricted AI-generated contributions (AI disallowed for E-easy issues; AI analysis changes must reference rustc).[21][22][23][24][25][26][27]

**Commands to consider shipping keybindings for** (no default bindings; verify IDs against the extension's `package.json`): `rust-analyzer.parentModule`, `rust-analyzer.childModules` (the "locate child modules" feature merged April 2025),[28] `rust-analyzer.expandMacro`, `rust-analyzer.joinLines`, `rust-analyzer.matchingBrace`, `rust-analyzer.openDocs`, `rust-analyzer.openCargoToml`, `rust-analyzer.moveItemUp`/`moveItemDown`, `rust-analyzer.ssr`, `rust-analyzer.peekTests`, `rust-analyzer.rebuildProcMacros`, `rust-analyzer.reloadWorkspace`, `rust-analyzer.restartServer`, and `rust-analyzer.viewCrateGraph`.

**Not verified in this research (check the VS Code client's package.json before adding):** client-only keys such as `rust-analyzer.testExplorer` (it exists in third-party mirrors of the settings, default `false`),[29] `rust-analyzer.debug.engine`, `rust-analyzer.restartServerOnConfigChange` and `rust-analyzer.statusBar.*`, plus CodeLLDB's `lldb.launch.sourceMap` for mapping `/rustc/<hash>/` to `$(rustc --print sysroot)/lib/rustlib/src/rust`. The approach is standard, but the exact key semantics in the current CodeLLDB release were not re-checked.

**Cargo.toml tooling.** Taplo, the engine behind `tamasfe.even-better-toml`, is unmaintained. Its maintainer tamasfe opened issue #715, "The future of the project," on 20 Dec 2024, and nvim-lspconfig dropped Taplo on 5 Jun 2026 because "taplo is no longer maintained," recommending Tombi instead. Its last release was 0.10.0 in May 2025. Tombi is actively released (v1.8.4 in Oct 2026, 1.8.9 adopted by hashintel in late 2026), and projects such as copier and hashintel/hash have migrated.[30][31][32][33] The caveat: the mise-vscode maintainer reported in October 2025 that Tombi lacked some even-better-toml features (schema-driven autocompletion).[34] Recommendation: replace even-better-toml with Tombi in the `rust` pack, keep Dependi for crate versions, and don't run both TOML language servers at once.

**Coverage.** Keep `cargo llvm-cov --lcov --output-path lcov.info` plus Coverage Gutters. Moving to VS Code's native test-coverage API would need a test-controller extension that emits coverage, and no maintained Rust one was found (swellaby's test adapter is about 5 years stale).[35]

### (b) General editor and workbench

The verified new settings come from the 1.148–1.151 release notes:

| Key | Recommended | Default | Layer | Status | Notes |
|---|---|---|---|---|---|
| `editor.textMateWebAssembly` | `true` | off | profile | Experimental (1.149) | WASM vscode-textmate: 2–3× faster tokenization for most languages (Rust 3.1×), about half the memory per line. Read at window start, so a reload is needed[4] |
| `editor.experimentalGpuAcceleration` | `"on"` (retina pack) | off | profile | Experimental (1.149) | Falls back to DOM rendering on failure until reload[4] |
| `diffEditor.diffAlgorithm` / `mergeEditor.diffAlgorithm` | leave unset | WASM default since 1.151 | — | Stable default | Remove pins[13] |
| `workbench.editor.newTabButton` | `false` for minimal UX | rollout | profile | Experimental (1.148) | "+" menu for untitled/Markdown/chat/browser tabs[14] |
| `workbench.editor.experimental.emptyEditorHintActions` | personal | rollout | profile | Experimental (1.148) | Applies only when `workbench.editor.empty.hint` is `"text"`[14] |
| `comments.thread.experimental.style` | test | — | profile | Experimental (1.148) | Floating comment control[14] |
| `keyboard.waylandKeymap` | `true` (default) on Linux/Wayland | `true` | machine/profile | 1.149 | Reads the layout from the compositor; restart (not reload) when changing[4] |
| `workbench.browser.userAgent` | per project | — | workspace OK | 1.148 | Integrated-browser UA[14] |
| `sessions.changes.testFilePatterns` | add `"**/tests/**/*.rs"`, `"**/*_test.rs"` style globs if defaults miss them | built-in patterns incl. Rust | workspace | 1.149 | Separates test files when reviewing agent diffs; same glob-map format as `files.exclude`[4] |

1.149 also added a built-in read-only PDF preview (PDF.js), so drop any PDF-viewer extensions from packs.[4]

**Other navigation/editing keys.** Keys such as `workbench.editor.navigationScope`, `references.preferredLocation`, `workbench.editor.customLabels.patterns`, `workbench.editor.wrapTabs`, `workbench.editor.pinnedTabsOnSeparateRow`, `diffEditor.hideUnchangedRegions.enabled`, `diffEditor.experimental.showMoves`, `terminal.integrated.stickyScroll.enabled`, `terminal.integrated.suggest.enabled`, `search.followSymlinks` and `workbench.settings.applyToAllProfiles` are long-standing settings. They were **not re-verified** against the December 2026 Default Settings reference in this pass. Before vsp ships any of them, generate the key list from a 1.151 `--list-settings`-style dump or from the Default Settings reference, rather than from memory. Strong candidates for your profile layer: `workbench.editor.customLabels.patterns` (for example `"**/src/**/mod.rs": "${dirname}/mod.rs"` and `"**/lib.rs": "${dirname(1)}/lib.rs"`), which fixes the "five tabs named mod.rs" problem in Rust, and `search.followSymlinks: false` in large monorepos.

**Profiles and keybindings.** Profiles carry their own settings, keybindings, snippets, tasks, extensions and UI state. Application-scoped settings (update, telemetry, `extensions.allowed`) apply across all profiles. `workbench.settings.applyToAllProfiles` promotes chosen keys to all profiles. For vsp's keybindings gap, a safe declarative design:
1. Own a **separate managed set**. Merge entries keyed by the triple `(key, command, when)`. Remove only entries vsp previously wrote, and record them in a lock/state file rather than with JSONC comment markers, since users reformat files.
2. Use the per-entry platform properties (`mac`, `linux`, `win`) instead of separate files.
3. Always scope Rust bindings with `when: "editorLangId == rust"` (or `resourceExtname == .rs`) to avoid global conflicts, and emit `-command` removal entries only when explicitly configured.
4. Detect conflicts by comparing against the default keybindings for the target VS Code version, and against bindings contributed by the pack's extensions. Report them; don't silently override.
5. Write to the **profile's** keybindings file, never the default profile's, unless the profile is the default.

### (c) AI and agent settings (December 2026 state)

The core model changed in the autumn. The **Copilot harness running in an Agent Host** became the default in 1.142, the Local harness is deprecated (1.146), and Claude and Codex harnesses can run inside VS Code. Admins control those with the new `vscode.allowedHarnesses` policy (1.147), and they are disabled when Copilot enterprise-managed settings apply unless explicitly permitted.[2][14][8][36]

**Safe, team-shareable defaults (workspace layer):**

| Key | Value | Default | Why |
|---|---|---|---|
| `chat.defaultConfiguration` | `{ "mode": "interactive", "approvals": "manual" }` | same | Pin it explicitly so a user's profile can't silently start sessions in Autopilot[7] |
| `chat.agent.sandbox.enabled` | `"on"` | `"off"` | String values `on`/`off`, not booleans. macOS and Linux supported; verify with `/sandbox policy`[37][38] |
| `chat.agent.sandbox.allowUnsandboxedCommands` | `false` | **`true`** | Otherwise the agent can ask to escape the sandbox, and approving "for session" un-sandboxes everything afterwards[7][15] |
| `chat.agent.sandbox.network.allowNetwork` | `false` + `allowedDomains: ["crates.io","static.crates.io","index.crates.io","github.com"]` | `true` | Sandboxing does **not** block outbound network by default[37][39] |
| `chat.agent.sandbox.network.allowLocalNetwork` | `false` | `true` per Microsoft's AI settings reference (WindowsForum reported `false`; trust the official reference and set it explicitly) | Blocks pivoting into local services[7][15] |
| `chat.agent.sandbox.fileSystem.allowDevToolAccess` | `false` (then add specific read-only paths) | `true` | Default grants access to tool caches that "can include credentials such as package registry tokens" (e.g. `~/.cargo/credentials.toml`)[7][37] |
| `chat.agent.sandbox.credentials.authenticategit` / `authenticategh` | `false` unless the task needs push | `true` | Limits token exposure[37] |
| `chat.tools.edits.autoApprove` | `{ "**/.env*": false, "**/Cargo.lock": false, "**/.github/workflows/**": false, "**/.vscode/**": false }` | `{}` | Forces review of sensitive edits[40] |
| `chat.tools.riskAssessment.enabled` | `true` | `true` | AI risk badge on terminal confirmations[7] |
| `chat.checkpoints.enabled` | `true` | `true` | Undo points |
| `chat.mcp.discovery.enabled` | `false` | `false` | Don't import MCP servers from other apps' configs[7] |
| `chat.useAgentSkills` / `chat.agentSkillsLocations` | `true` / `[".github/skills"]` | GA since 1.109 | Defaults also scan `.claude/skills`, `~/.copilot/skills`, `~/.claude/skills`[41][42] |
| `chat.useClaudeMdFile` | team choice | `true` | Avoid double instruction-loading if you keep both AGENTS.md and CLAUDE.md |

**Autonomy deny-list additions (block at all layers, and require a human toggle):**
- `chat.tools.global.autoApprove` **and** legacy `chat.tools.autoApprove`. Microsoft says this setting "disables critical security protections".[10][7] A device policy `ChatToolsAutoApprove=false` also exists.[7][43]
- `chat.tools.terminal.autoApprove` entries that set `true` on broad regexes (`/.*/`, `/^cargo\b/`). In a Rust repo, `cargo check/clippy/test` executes `build.rs` and proc macros, so auto-approving "safe" cargo commands means auto-approving arbitrary repo code. Microsoft's own docs say terminal auto-approval "is a best-effort convenience, not a security boundary", and a `false` rule only forces a prompt; blocking requires a `PreToolUse` hook that returns deny.[44][45]
- `chat.tools.terminal.ignoreDefaultAutoApproveRules: true`. The built-in rules keep `rm`, `curl`, `wget`, `eval`, `chmod` and others at prompt.[7][11]
- `chat.tools.urls.autoApprove` (non-empty), `chat.editing.autoAcceptDelay > 0`, `chat.defaultConfiguration` with `"approvals": "allowAll"` or `"mode": "autopilot"`, and `chat.autopilot.advanced.enabled`.
- `chat.agent.sandbox.allowUnsandboxedCommands: true`, `chat.agent.sandbox.enabled: "off"` in workspace settings (if your policy is sandbox-required), and `github.copilot.chat.additionalReadAccessPaths` (non-empty).
- `chat.agentHost.browserUse.enabled` (Preview, 1.147): the agent drives your real Chrome/Edge profile with authenticated sessions. `chat.agentHost.devContainer.credentialForwarding.enabled` forwards Git credentials and SSH/GPG agents into agent containers.[46][4]
- `chat.plugins.enabled` / `chat.plugins.marketplaces` / `chat.plugins.paths` (experimental agent plugins, 1.110): unvetted bundles of skills, MCP servers and hooks.[47]
- `chat.mcp.autostart` (experimental; default `newAndOutdated`). Note that it "doesn't prevent a Copilot harness session from starting servers it manages independently".[7]
- `chat.agentHost.mcpSkills.enabled` (Skills over MCP, reportedly on by default in 1.146/1.147, prompting on first use; reported by third-party coverage, not confirmed in the official notes fetched here).[48]
- `sessions.keepAwakeWhileWorking: "always"` (1.148; default `whenPluggedIn`) is a policy and power issue, not security.[14] Allow it in the profile only.

**Cost/privacy-relevant (profile layer):** `chat.copilot.securityReview.secretDetection.enabled` (Preview, 1.149) consumes AI credits under the Secret Protection AI Credit SKU. `chat.copilot.modelRouter.enabled` (Experimental) and `chat.defaultModel: "model-router:<name>"` route through a decision model, and model routers live as YAML in `~/.agents/model-routers/`.[46][4] `chat.disableAIFeatures: true` is the one switch for an "ai-off" preset. Inline/NES: `github.copilot.nextEditSuggestions.enabled` (default `true`), `github.copilot.enable` per language (default disables `plaintext`, `markdown`, `scminput`), and `editor.inlineSuggest.minShowDelay` (default `0`).[7]

**Customization file locations VS Code reads:** `.github/copilot-instructions.md`, `AGENTS.md`, `*.instructions.md`, `*.prompt.md`, `*.agent.md`, skills in `.github/skills/`, `.agents/skills/` and `.claude/skills/`,[49] plus Claude-compatible `CLAUDE.md`, `.claude/agents` and `.claude/settings.json` hooks (since 1.109).[50]

**Third-party agents:** GlassWorm impersonated Claude Code, Codex and Antigravity extensions on Open VSX (e.g. `gvotcha.claude-code-extensions`, `mswincx.antigravity-cockpit`), so pin exact IDs (`anthropic.claude-code`, `openai.chatgpt`) and verified publishers.[51][52] Current settings and status for Continue, Cline/Roo/Kilo, Amazon Q and Gemini Code Assist were **not verified** in this research. Keep them out of presets until they are vetted.

### (d) Performance

**Measured (vendor benchmarks, Microsoft):**
- WASM TextMate tokenizer: 2–3× faster for most languages (Rust 3.1×, Shell 2.6×, JSON 1.6×, CSS 1.3×); a 201,040-line JS file went from 130 MB to 70 MB of line state; 52% less process memory across 123 files.[4]
- GPU renderer: 27% less CPU when scrolling an ordinary file and 57% less with long unwrapped lines. On a dense 5K window during scrollbar drags, GPU held 115 fps versus 68 fps for the DOM renderer, measured on a MacBook Pro (M5 Pro, 120 Hz). GPU time rose when every frame showed new content.[4]
- WASM diff: more than 2× faster at the median, with fewer slow-tail timeouts, from early-rollout measurements.[14]
- Agent Host chat: responses begin "30% faster on average" (1.148), with no method disclosed.[3] Treat this as a vendor claim.

**Standard practice (well established, not re-measured here):** audit with *Developer: Show Running Extensions* (activation time per extension), *Developer: Startup Performance*, *Help: Start Extension Bisect*, `code --status` and `code --prof-startup`. Flag extensions whose `activationEvents` include `"*"` or `onStartupFinished`. Exclude `target/`, `node_modules/` and vendored trees in `files.watcherExclude`. On Linux, raise `fs.inotify.max_user_watches` for monorepos. For big repos, use `git.autoRepositoryDetection: "openEditors"`, `git.autofetch: false` and `git.untrackedChanges: "separate"`. Treat `extensions.experimental.affinity` (which you already use for rust-analyzer) as experimental; its status was not re-checked.

---

## Part 2 — Agent Skills for building VS Code extensions

### 2.1 What exists (December 2026)

| Artifact | Maintainer | Covers | Quality / freshness | License |
|---|---|---|---|---|
| `skills/vscode-ext-commands/SKILL.md` in github/awesome-copilot | GitHub community repo | Command contribution conventions (titles, categories, sidebar commands with a `#sideBar` suffix, visibility, localization) | Narrow (21 lines), opinionated naming convention; current | Repo license not re-verified (check before vendoring)[53] |
| `agent-customization` skill built into VS Code (`extensions/copilot/assets/prompts/skills/`) | Microsoft | Writing `.instructions.md`, `.prompt.md`, `.agent.md`, SKILL.md | Authoritative for customization files, but **explicitly excludes** VS Code extension development | MIT (vscode repo)[49] |
| `vscode-extension-builder` (eyk/my-awesome-copilot, listed on skills.lc) | Individual | Scaffolding, contributes, activation, testing, `.vscodeignore`, vsce | Unknown quality; third-party skill aggregator listing | Unverified[54] |
| Agent Skills Ninja (aktsmm) and Agent Skills Manager extensions | Individuals | Install/manage skills, not extension-dev guidance | Tooling only | Unverified[55][56] |

Bottom line: there is no maintained, comprehensive, security-aware skill for extension development, so building one is justified.

### 2.2 Authoritative guidance the skill must encode

Point the skill at the official Extension API docs (code.visualstudio.com/api) and the Agent Skills reference, and encode these rules:
- **Agent integration (new in 2026):** `contributes.chatSkills` entries take a `path` to a `SKILL.md` (relative to the extension root, inside the extension). The frontmatter `name` must equal the parent directory name or the skill isn't loaded, and an optional `when` clause is supported.[57][58] The 1.109 release notes showed `path` pointing to a directory while the current reference requires the `SKILL.md` file; follow the reference. Proposed APIs let extensions provide skills, agents and prompts dynamically (`registerCustomAgentProvider` and similar).[57][41] `workspace.isAgentManaged` was finalized in 1.151. The Agent Host Protocol reached 1.1.0 in 1.148.[59][14]
- **Tree View:** `TreeDataProvider` with lazy `getChildren`, `onDidChangeTreeData` with element-scoped refresh, `createTreeView` (for `reveal`, `TreeView.badge`, checkboxes and drag and drop), and view containers plus `viewsWelcome` for empty states.
- **Webviews:** strict CSP with nonces, `localResourceRoots`, no remote scripts, and message validation. Prefer native tree views over webviews.
- **Activation:** never `"*"`. Use `workspaceContains:`, `onView:`, `onLanguage:` and `onCommand` (implicit for contributed commands).
- **Configuration:** declare a `scope` for every setting (`application`, `machine`, `machine-overridable`, `window`, `resource`, `language-overridable`). This maps directly onto vsp's layer model.
- **Language features:** use `vscode-languageclient` for your own server. To consume other providers, use `vscode.executeDocumentSymbolProvider`, `executeWorkspaceSymbolProvider`, `executeDefinitionProvider`, and `vscode.prepareCallHierarchy`/`prepareTypeHierarchy`.
- **Testing and build:** `@vscode/test-cli` + `@vscode/test-electron` (+ `@vscode/test-web`), and bundle with esbuild. The doc-level recommendation was not re-verified this session.
- **Publishing:** vsce and ovsx. For Open VSX, use **trusted publishing**, which the Eclipse Foundation now promotes over stored PATs; tokens carry a scannable prefix and shorter lifetimes.[60][61] Pre-release channel, platform-specific VSIX, Marketplace signing, and Workspace Trust (`capabilities.untrustedWorkspaces`).

### 2.3 The "Rust semantic explorer": does it exist, and how to build it

**Existing options (Marketplace/Open VSX, December 2026):** nothing dedicated exists. The closest are:
- `drkryz.rustautomod`: a module-tree view inside a mod-declaration sync tool; v1.9.7, about April 2026.[62]
- `xCORViSx.cargUI`: a Cargo sidebar with module visualization; **137 installs**, MIT.[63]
- `epimore.rust-cargo-external-libraries`: dependencies only; 43 installs.[64]
- `swellaby.vscode-rust-test-adapter`: test-only tree; about 40K Open VSX downloads, stale for about 5 years.[35]
- `cargo-modules` has a CLI `structure` view but no VS Code extension.[65]

**Data sources, ranked:**
1. **`cargo metadata --format-version 1 --no-deps`** for workspace → package → target (`src_path` gives the crate root). It is stable, fast and has no nightly dependency.
2. **rust-analyzer via VS Code's command API.** `vscode.executeDocumentSymbolProvider` returns hierarchical symbols (module, struct, enum, trait, fields, variants, methods) with macro- and cfg-aware results from RA. This is the only cross-extension channel that is clearly supported. RA's custom LSP methods (`experimental/parentModule`, `experimental/childModules`, `rust-analyzer/viewItemTree`, `viewCrateGraph`, `fetchDependencyList`, `fetchDependencyGraph`, `analyzerStatus`) are requests to *its* language client. No documented public extension API for other extensions was found, and `viewItemTree` returns a debug **string**, not structured data.[66][67] To resolve `mod foo;` to a file (including `#[path]`), call `executeDefinitionProvider` on the declaration. This is an inference from RA's go-to-definition behaviour, so validate it.
3. **rustdoc JSON** as an optional "public API" mode. It is still nightly-only (`cargo +nightly rustdoc -- -Z unstable-options --output-format json`) in late 2026. PRs in July and September 2026 still describe it as a "public (but unstable) interface", and `FORMAT_VERSION` bumps often (docs.rs serves formats 60–61, while some tools pinned 57).[68][69][70][71] Use `rustdoc-types` matched to the format version, and remember that IDs are only valid within one JSON blob.[72] Strength: re-exports and impl grouping.
4. **syn / tree-sitter:** fast, but they can't evaluate cfgs or expand macros. Use them only as an instant first paint before RA is ready.

**Hard cases:** inline vs file modules, `#[path]`, cfg-gated items (RA honours `cargo.cfgs` and `cfg.setTest`), macro-generated items (RA's document symbols include expansions only partially), re-exports (rustdoc JSON or RA references), and multiple impl blocks (group methods by self type, so merge `impl` symbols under the type node).

**Architecture:**
- Activate on `workspaceContains:**/Cargo.toml` + `onView:rustExplorer`.
- Load the crate/target skeleton from `cargo metadata`.
- Fetch symbols lazily per module file on expand, cached by `TextDocument.version` / mtime.
- Refresh on save via a debounced `FileSystemWatcher` for `**/*.rs` and `Cargo.toml`, firing element-scoped `onDidChangeTreeData`.
- Gate on RA readiness by retrying when the symbol result is empty.
- Use `reveal` to sync with the active editor, and add an optional rustdoc-JSON "Public API" toggle.
- Never spawn a second rust-analyzer: memory doubles on large workspaces.

### 2.4 Proposed skill suite

- **`vscode-extension-core`**. Description: "Use when creating or modifying a VS Code extension: package.json manifest, contribution points, activation events, configuration scopes, commands/menus/when-clauses, bundling, Workspace Trust." Contents: SKILL.md (≤500 lines, decision tables) plus `references/manifest.md`, `references/activation.md`, `references/when-clauses.md`, `references/config-scopes.md` (mapped to application/machine/window/resource), and `scripts/lint_manifest.mjs`. The lint script fails on `"*"` activation, missing setting `scope`, commands without `title`/`category`, `extensionPack`/`extensionDependencies` additions, and `engines.vscode` lower than the APIs used.
- **`vscode-extension-ui`**: tree views, webviews (CSP template), welcome views, UX guidelines. Script: `check_webview_csp.mjs`.
- **`vscode-extension-language`**: LSP clients, consuming `execute*Provider` commands, and a Rust-specific appendix covering the cargo metadata and RA symbol patterns from §2.3.
- **`vscode-extension-ship`**: tests (test-cli/electron/web), vsce/ovsx, pre-release, platform targets, trusted publishing, and `chatSkills` packaging. Script: `vsce ls` diff against the previous release to catch secrets and bloat.
- **Guardrails:** never auto-publish; never add `extensionDependencies` without asking; webviews must declare CSP; no telemetry without `isTelemetryEnabled`; don't use proposed APIs in Marketplace builds.
- **Evaluations:** about 20 prompts with deterministic checks. For example, "add a tree view of crates", checked for activation events not being `"*"`, the `views` and `viewsContainers` contributions, lazy `getChildren`, and test passes under `@vscode/test-cli`. Run a grader script on the generated repo plus an LLM rubric for UX.
- **Trigger-precision evals:** must *not* fire on agent-customization tasks, which Microsoft's built-in skill owns.[49]

---

## Part 3 — Extension picks for vsp packs

Install counts below come from Marketplace listings as captured by search snippets, at or before 17 Dec 2026. Ratings averages and verified-badge status could not be confirmed directly. Microsoft, GitHub and OpenAI extensions are "trusted publishers" that skip VS Code's auto-update delay.[73]

| Pack | Pick | Data | Verdict |
|---|---|---|---|
| rust | `tombi-toml.tombi` | 57,853 installs; on Open VSX; actively released | **Replace** `tamasfe.even-better-toml` (5.18M installs, still "Preview", Taplo unmaintained since its maintainer opened issue #715 in Dec 2024). Test schema completion first |
| rust | `fill-labs.dependi` (keep) | 738,091 installs; v1.20.0 (about Oct 2026); freemium Core/Pro; license unclear | Keep; note the Pro upsell and the unknown license in vetting[74][75] |
| rust | `rust-lang.rust-analyzer` (keep) | 7.0M installs; publisher domain rust-lang.org | Keep[76] |
| python | `astral-sh.ty` | 220,394 installs; MIT; bundles ty 1.4.0 | Keep in python-ty[77] |
| all | PDF viewer extensions | redundant with the built-in PDF preview (1.149) | **Do not add / remove**[4] |
| all | TOML: even-better-toml + Tombi together | duplicate language servers | **Avoid** |
| rust | Rust test adapters (swellaby) | about 5 years stale | **Avoid**[35] |

**Not verified this session:** current install counts, versions, verification status and Open VSX availability for `usernamehw.errorlens`, `streetsidesoftware.code-spell-checker`, `eamodio.gitlens`, `ms-azuretools.vscode-containers`, `ms-vscode-remote.remote-containers` (Microsoft-proprietary and generally not on Open VSX), `charliermarsh.ruff`, `llvm-vs-code-extensions.vscode-clangd`, `biomejs.biome`, `timonwong.shellcheck`, `github.vscode-github-actions`, `anthropic.claude-code` and `openai.chatgpt`. Query `https://open-vsx.org/api/<namespace>/<name>` and the Marketplace gallery API from `vsp audit` to populate these fields automatically rather than hand-curating them.

### Supply-chain incidents 2025–2026 and what changed

- **GlassWorm (from late October 2025):** invisible-Unicode loaders that steal credentials and crypto wallets, hitting both the Marketplace and Open VSX.
  - **30 Jan 2026:** a legitimate publisher's account (`oorzc`) pushed malicious updates to four established Open VSX extensions (ssh-tools 0.5.1, i18n-tools-plus 1.6.8, mind-map 1.0.61 and scss-to-css-compile 1.3.4). Per Socket, they had "collectively accumulated over 22,000 Open VSX downloads." Open VSX revoked the tokens and removed `oorzc.ssh-tools` entirely.
  - **13 Mar 2026:** Socket reported "at least 72 additional malicious Open VSX extensions between January 31 and March 13, 2026" using **transitive delivery**: benign extensions later add `extensionPack`/`extensionDependencies` pointing to a loader. Examples: `twilkbilk.color-highlight-css`, `aadarkcode.one-dark-material`, `blockstoks.easily-gitignore-manage`, `gvotcha.claude-code-extensions`, `mswincx.antigravity-cockpit`, `tamokill12.foundry-pdf-extension`, `turbobase.sql-turbo-tool`.
  - **April 2026:** Socket tracked a further 73 "sleeper" clones. On 29 April, an activation wave pushed "twenty-three new versions across 22 copycat extensions."
- **Nx Console (`nrwl.angular-console` 18.95.0, 18 May 2026):** a compromised release stole a GitHub CLI token from a GitHub employee. Per the Nx postmortem, it was live between 12:30 and 13:09 UTC on both the Visual Studio Marketplace and Open VSX. Other reports say about 18 minutes on the Marketplace and about 36 minutes on Open VSX, so cite the Nx window. In May, GitHub called the attacker's claim of roughly 3,800 repos "directionally consistent" with its own investigation. Its 10 Dec 2026 report says the attacker copied about 4,300 internal repositories (including 3,566 archived repositories) and ran unauthorized Actions workflows in 11 repos. Tracked as CVE-2026-48027 (CVSS v4 9.3); linked to the TanStack npm attack and the TeamPCP group.
- **Microsoft's response:**
  - The Marketplace continues malware scanning, clean-room dynamic analysis, name-squatting protection, secret scanning, signing and a block list (which uninstalls blocked extensions).
  - VS Code 1.123 (3 June 2026) added a 2-hour auto-update hold,[78][79] and 1.125 made it configurable as `extensions.autoUpdateDelay` in hours (default 2, policy-manageable).[12][73] Socket's glossary claims the Marketplace docs listed a 12-hour default as of October 2026, which conflicts with the official 1.125 notes, so set it explicitly. Trusted publishers are exempt.[80][73]
  - `extensions.allowed` (1.96+) and the `AllowedExtensions` policy allow-list by publisher, ID and version, and blocked extensions get disabled.[81][82] Sources disagree on whether VSIX sideloads are covered: one admin guide shows VSIX installs refused, while another says `.vsix` installs bypass it. Treat sideloads as uncovered.[83][84]
- **Eclipse Foundation / Open VSX:** pre-publish checks (impersonation, secrets, malicious patterns; monitoring from February 2026, enforcement from March 2026), prefixed tokens with shorter lifetimes, trusted publishing, and an open proposal (issue #12375, August 2026) to require verified namespaces for publishers that exist on the Marketplace.[60][85][61]

**Practices vsp should add:**
1. Pin SHA-256 **and** verify the Marketplace signature.
2. On every pin bump, diff `package.json` for `extensionPack`, `extensionDependencies`, `activationEvents`, `main`/`browser` and new binaries. Fail on new dependencies.[86][87]
3. Set `extensions.autoUpdateDelay` to at least 24 (profile/application) and `extensions.autoUpdate: "off"` for pinned profiles.
4. Emit `extensions.allowed` from the publisher allowlist, with exact versions for non-core vendors.
5. Keep an incident feed (Socket, Open VSX malware list) and sweep installed IDs on `vsp doctor`.
6. Prefer the Marketplace over Open VSX for the same ID unless the namespace is verified.

---

## Top changes to make next

**Safe to adopt now**
1. Forbid `chat.permissions.default`, `chat.agent.sandbox.fileSystem.mac/.linux`, `chat.agent.sandbox.retryWithAllowNetworkRequests`, `vscode.temporaryDefaultToLocalHarness`, `rust-analyzer.check.invocationLocation` and `rust-analyzer.inlayHints.reborrowHints.enable`. Add value-lints for `extensions.autoUpdate` and pinned `diffEditor.diffAlgorithm`.
2. Workspace AI defaults: `chat.defaultConfiguration` manual/interactive, sandbox `"on"`, `allowUnsandboxedCommands: false`, network off with an allow-list, `allowDevToolAccess: false`, and sensitive-file `chat.tools.edits.autoApprove`.
3. Autonomy deny-list additions: `chat.tools.global.autoApprove` plus its legacy name, broad terminal regexes, `ignoreDefaultAutoApproveRules`, `browserUse`, `devContainer.credentialForwarding`, `chat.plugins.*`, `additionalReadAccessPaths`, and `autoAcceptDelay > 0`.
4. Rust: add `procMacro.processes`, `references.excludeTests`, `completion.hideDeprecated`, the `hover.show.*` values and `hover.memoryLayout.niches`; delete redundant default-valued keys.
5. Supply chain: `extensions.autoUpdateDelay` ≥ 24, manifest diffing on pin bumps, and generated `extensions.allowed`.

**Worth testing**
1. `editor.textMateWebAssembly` and `editor.experimentalGpuAcceleration: "on"` in the retina pack. Both are experimental and need a reload.
2. Tombi replacing even-better-toml; nextest through `runnables.test.overrideCommand`; `completion.termSearch.enable`; `typing.triggerChars`.
3. Declarative keybindings management (triple-keyed merge, `when`-scoped, platform properties), starting with RA's unbound commands.
4. The Rust semantic explorer prototype (cargo metadata + `executeDocumentSymbolProvider`) and the four-skill suite with an eval harness.

**Avoid**
1. Auto-approving any `cargo` command, which runs arbitrary build scripts and proc macros.
2. Model routers, Send Later and browser use in shared presets. They are experimental, cost money, or touch real browser sessions.
3. rustdoc JSON as the primary data source (nightly-only, format churn); spawning a second rust-analyzer; stale Rust test adapters; PDF viewer extensions.
4. Relying on `extensions.allowed` for VSIX sideloads, or on the auto-update delay for Microsoft/GitHub/OpenAI-published extensions.

## Caveats

- Several 2026 facts come from secondary coverage of primary sources: rust-analyzer changelogs via daily.dev, and Skills-over-MCP default-on via third-party blogs. Where official pages were fetched (VS Code 1.148/1.149 release notes, the AI settings reference, the rust-analyzer configuration book), they take precedence.
- General editor keys listed as "not re-verified" should be validated against the 1.151 Default Settings reference before entering the policy catalog.
- Extension metrics are snapshot figures of unknown capture date; verified-publisher status was not directly confirmed for any listed extension.

---

## Sources

- [1] visualstudiomagazine — https://visualstudiomagazine.com/articles/2026/04/16/vs-code-updates-boost-ai-agents-terminal-control-and-copilot-workflow.aspx
- [2] ai-tldr — https://ai-tldr.dev/releases/microsoft-vscode-1-147/
- [3] ai-tldr — https://ai-tldr.dev/releases/microsoft-vscode-1-148/
- [4] code.visualstudio.com — https://code.visualstudio.com/updates/v1_149
- [5] windowsforum — https://windowsforum.com/news/vs-code-1-151-adds-background-agent-automations-faster-diffs-and-remote-debugging.457058/
- [6] ntcompatible — https://www.ntcompatible.com/story/visual-studio-code-1149-faster-wasm-core-meets-agentic-ai-features
- [7] code.visualstudio.com — https://code.visualstudio.com/docs/agents/reference/ai-settings
- [8] windowsforum — https://windowsforum.com/news/vs-code-1-148-ai-agents-run-after-window-closure-with-keep-awake-and-host-limits.454398/
- [9] code.visualstudio.com — https://code.visualstudio.com/docs/agents/run/agent-sandboxing.md
- [10] deepwiki — https://deepwiki.com/microsoft/vscode-docs/3.2-contribution-points
- [11] deepwiki — https://deepwiki.com/microsoft/vscode-docs/3.5-mcp-servers-and-tool-integration
- [12] code.visualstudio.com — https://code.visualstudio.com/updates/v1_125
- [13] code.visualstudio.com — https://code.visualstudio.com/updates/v1_151
- [14] code.visualstudio.com — https://code.visualstudio.com/updates/v1_148
- [15] windowsforum — https://windowsforum.com/news/vs-code-1-141-stable-copilot-agent-sandbox-is-experimental-on-windows-opt-in-and-network-open.447526/
- [16] bighatgroup — https://www.bighatgroup.com/blog/vs-code-1-147-agents-browsers-governance/
- [17] rust-analyzer.github.io — https://rust-analyzer.github.io/book/configuration.html
- [18] daily — https://daily.dev/posts/changelog-338-ikdsfahsn
- [19] daily — https://daily.dev/posts/changelog-336-y93lsj2mn
- [20] hw0lff.github.io — https://hw0lff.github.io/rust-analyzer-docs/2024-12-02/index.html
- [21] daily — https://daily.dev/posts/changelog-343-rpqdn09fe
- [22] daily — https://daily.dev/posts/changelog-344-zyvnojko4
- [23] daily — https://daily.dev/posts/changelog-350-bvbvfohxa
- [24] daily — https://daily.dev/posts/changelog-347-ffldbmylh
- [25] daily — https://daily.dev/posts/changelog-346-xmlvk3h0f
- [26] daily — https://daily.dev/posts/changelog-339-n6slfmlyo
- [27] daily — https://daily.dev/posts/changelog-335-jlw0yrm4r
- [28] github — https://github.com/rust-lang/rust-analyzer/pull/19255
- [29] github — https://github.com/sublimelsp/LSP-rust-analyzer/blob/main/LSP-rust-analyzer.sublime-settings
- [30] github — https://github.com/copier-org/copier/pull/2941
- [31] github — https://github.com/SEA-AI/seascape/pull/248
- [32] github — https://github.com/hashintel/hash/pull/10136
- [33] github — https://github.com/ratatui/ratatui/commit/0b03fe47f1a941fccf9dd694f2531157e312f330
- [34] github — https://github.com/hverlin/mise-vscode/discussions/143
- [35] open-vsx — https://www.open-vsx.org/extension/swellaby/vscode-rust-test-adapter
- [36] devotd — https://devotd.net/en/news/vscode-1-142-copilot-harness-default-canvases/
- [37] smartscope — https://smartscope.blog/en/blog/vs-code-agent-terminal-sandboxing-toggle-off-settings-2026/
- [38] sdx-development — https://sdx-development.com/en/news/web-development/vs-code-1-141-sandbox-copilot-local-ai-agents
- [39] tech-insider — https://tech-insider.org/vscode-copilot-agent-sandbox-setup-2026/
- [40] github — https://github.com/miguelmodel/20260422-github-copilot-intro/blob/main/research/2026-04-22-approvals-and-bypass.md
- [41] code.visualstudio.com — https://code.visualstudio.com/updates/v1_109
- [42] code.visualstudio.com — https://code.visualstudio.com/updates/v1_109
- [43] code.visualstudio.com — https://code.visualstudio.com/docs/enterprise/manage-ai-settings
- [44] z01.azurefd.net — https://afd-vscode-site-fd-prod-dvgdfjcmaka5a3fq.z01.azurefd.net/docs/agents/run/approvals
- [45] agenticcontrolplane — https://agenticcontrolplane.com/controls/copilot
- [46] dev — https://dev.to/argumentmoney8117/vs-code-1147-lets-your-coding-agent-drive-your-real-browser-plus-model-routers-and-send-later-1p8o
- [47] code.visualstudio.com — https://code.visualstudio.com/updates/v1_110
- [48] github — https://github.com/fcopensource/veyraeditor/blob/main/website/content/blog/vs-code-1-147-november-2026.md
- [49] github — https://github.com/microsoft/vscode/blob/main/extensions/copilot/assets/prompts/skills/agent-customization/SKILL.md
- [50] github — https://github.com/microsoft/vscode/blob/main/extensions/copilot/CHANGELOG.md
- [51] socket — https://socket.dev/blog/open-vsx-transitive-glassworm-campaign
- [52] thehackernews — https://thehackernews.com/2026/03/glassworm-supply-chain-attack-abuses-72.html
- [53] github — https://github.com/github/awesome-copilot/blob/main/skills/vscode-ext-commands/SKILL.md
- [54] skills — https://skills.lc/eyk/my-awesome-copilot/eyk-my-awesome-copilot-github-skills-vscode-extension-builder-skill-md
- [55] github — https://github.com/aktsmm/vscode-agent-skill-ninja
- [56] marketplace.visualstudio.com — https://marketplace.visualstudio.com/items?itemName=abhijithNarakath12.agent-skills-scaffold
- [57] code.visualstudio.com — https://code.visualstudio.com/docs/agents/reference/agent-skills-reference
- [58] code.visualstudio.com — https://code.visualstudio.com/api/references/contribution-points
- [59] releasebot — https://releasebot.io/updates/microsoft/visual-studio-code
- [60] blogs.eclipse.org — https://blogs.eclipse.org/post/mika%C3%ABl-barbero/fewer-keys-under-doormat-why-trusted-publishing-matters-open-vsx
- [61] mallory — https://mallory.ai/stories/019c3567-61ae-73a3-95b3-4aa8913ecd77
- [62] socket — https://socket.dev/vscode/package/drkryz.rustautomod
- [63] marketplace.visualstudio.com — https://marketplace.visualstudio.com/items?itemName=xCORViSx.cargUI
- [64] marketplace.visualstudio.com — https://marketplace.visualstudio.com/items?itemName=epimore.rust-cargo-external-libraries
- [65] github — https://github.com/regexident/cargo-modules
- [66] github — https://github.com/rust-lang/rust-analyzer/blob/master/editors/code/src/lsp_ext.ts
- [67] android.googlesource.com — https://android.googlesource.com/toolchain/rustc/+/HEAD/src/tools/rust-analyzer/docs/dev/lsp-extensions.md
- [68] github — https://github.com/rust-lang/rust/pull/160032
- [69] github — https://github.com/rust-lang/rust/pull/163058
- [70] github — https://github.com/syphar/docs-rs-mcp/issues/3
- [71] github — https://github.com/rust-lang/rustdoc-types
- [72] rust-lang.github.io — https://rust-lang.github.io/rfcs/2963-rustdoc-json.html
- [73] code.visualstudio.com — https://code.visualstudio.com/updates/v1_123
- [74] marketplace.visualstudio.com — https://marketplace.visualstudio.com/items?itemName=fill-labs.dependi
- [75] secure — https://secure.software/vscode/packages/fill-labs/dependi/behaviors
- [76] marketplace.visualstudio.com — https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer
- [77] marketplace.visualstudio.com — https://marketplace.visualstudio.com/items?itemName=astral-sh.ty
- [78] github — https://github.com/microsoft/vscode-docs/blob/main/release-notes/v1_123.md
- [79] infoq — https://www.infoq.com/news/2026/06/vscode-extension-update-delay/
- [80] badge.socket.dev — https://badge.socket.dev/glossary/ide-extension-security
- [81] guardian — https://guardian.security/blog/malicious-vscode-extensions-crypto/
- [82] yeethsecurity — https://yeethsecurity.com/guides/vscode-extension-malware/
- [83] demiliani — https://demiliani.com/2026/05/21/be-careful-with-visual-studio-code-extensions/
- [84] hmaslowski — https://hmaslowski.com/stop-malicious-vs-code-browser-extensions-intune-defender/
- [85] github — https://github.com/EclipseFdn/open-vsx.org/issues/12375
- [86] cyberinsider — https://cyberinsider.com/new-glassworm-supply-chain-wave-hits-open-vsx-with-72-extensions/
- [87] darkreading — https://www.darkreading.com/application-security/glassworm-malware-evolves-hide-dependencies
