# Design: Adopting the December 2026 research

## Context

See [proposal.md](proposal.md) for motivation and [research/README.md](research/README.md) for the evidence and the 15 points where the report and the repository differ. The constraints that shape the approach:

- **Phase 0 has landed.** The Rust symbol-navigation settings are in commit `dea1d11`. This design records the choices made there (D21) and builds on what that edit exposed about digests and mirrors.
- **Evidence is uneven.** The report marks each recommendation as checked, worth testing, or unverified. Nothing was run against VS Code 1.151 or against this tree.
- **Pack edits move pinned digests.** `golden_parity.rs` asserts that the embedded packs and the legacy `modules/` tree compile to identical bytes for the existing 15 presets, and that both match `v2_1_golden_sha256.json`. Existing 15 presets keep `modules/` / `profiles/` mirrors through this change, while new Groups 7–8 opt-in packs (`rust-nextest`, `rust-deep-dive`, `perf-experimental`, `large-repo`, keybindings) are Rust-only with zero new `modules/` directories. The last pack edit required five hand-computed digests.
- **AI settings never reach workspace files.** AI packs write the profile layer only, and a BATS test asserts zero AI leakage into `.vscode/settings.json`.
- **Workspace settings override profile settings.** A key set in both layers takes the workspace value.
- **The autonomy floor is built in.** `policy.rs` rejects any `chat.tools.*autoApprov*` key by presence, and the catalog can add rules but not weaken the floor.
- **UX packs are symmetric.** `crisp` and `retina` must define the same 15 keys.
- **`vsp` installs by VSIX.** Pinned extensions are installed from verified VSIX files, which is the sideload path.

## Goals / Non-Goals

**Goals:**

- Adopt every recommendation in the report, with the report's own evidence grade deciding how: adopt now, validate then adopt, or encode as a prohibition.
- Make key verification mechanical, so the next research pass cannot add a guessed key.
- Make digest re-baselining a command instead of hand arithmetic.
- Keep each phase shippable on its own.

**Non-Goals:**

- Publishing any extension to the Marketplace or Open VSX. The skills VSIX stays a local build.
- Retiring the legacy `modules/` tree for existing 15 presets. That belongs to a dedicated follow-up (`retire-legacy-modules-layout`).
- Implementing the Rust semantic explorer prototype. That is split into `add-rust-semantic-explorer`.
- Managing enterprise device policy. vsp emits a policy fragment; it does not install one.
- Vetting Continue, Cline, Roo, Kilo, Amazon Q or Gemini Code Assist. They stay out of presets until a later change vets them.
- Moving existing rust-analyzer display keys between layers. That needs its own compatibility review.

## Decisions

### D1. One change, phased by evidence grade

The work ships in three phases: adopt now (policy, deny-list, verified settings), validate then adopt (Tombi, nextest, experimental rendering, unverified keys), and build (keybindings and skills). Each phase lands its own tests and documentation.

*Alternative:* seven changes, one per capability. Rejected because the phases share one digest re-baseline and one baseline bump, and splitting would re-baseline the same presets several times.

### D2. A checked-in settings inventory decides whether a key is real

`vsp dev inventory --write` builds `catalog/settings-inventory.json` from two primary sources: the default settings of the baseline VS Code, and `contributes.configuration` in each locked VSIX. `vsp dev validate` compares every pack key against it. An unknown key is a warning until the inventory covers every pack extension, then an error.

*Alternatives:* a hand-curated key list drifts the way the forbidden-key list did; querying a live `code` install at validate time breaks offline and CI validation.

### D3. The golden oracle is regenerated, not frozen

`vsp dev golden --check` replaces the hand-edited fixture and `--write` regenerates it. A commit that changes a pack must include the regenerated digests and a changelog line naming the presets that moved. The embedded-equals-legacy assertion stays.

*Alternative:* keep editing by hand. Rejected: this change re-baselines all 15 presets at least twice.

### D4. Agent defaults live in the profile layer; workspace files are audited

The report places agent defaults in the workspace layer. Here they go in the AI packs' profile block, which preserves the no-AI-leakage invariant and protects the user in every workspace. Because a workspace file can still override the profile, `vsp doctor` and `vsp detect --explain` report deny-listed autonomy keys found in `.vscode/settings.json`.

*Alternative:* write agent policy into workspace files. Rejected: it breaks a tested invariant and pushes one user's agent policy into shared repositories.

### D5. One value-aware exception in the autonomy floor

`chat.tools.edits.autoApprove` is accepted only when it is an object whose every value is the JSON boolean `false`. Strings such as `"false"`, nested objects and any `true` are rejected. Every other `chat.tools.*autoApprov*` key stays denied by presence. The exception is implemented in the built-in matcher, with the existing nested-path and string-boolean bypass tests extended to cover it.

*Alternatives:* skip the recommendation (loses forced review of `.env`, lockfiles, workflows and `.vscode/`); or make patterns value-aware in general (weakens the floor for every key).

### D6. Deny-list additions go in the catalog; the worst go in the floor too

`catalog/policy.jsonc` gains three rule kinds next to the existing ones: `denyNonEmptyKeys`, `denyPositiveNumberKeys` and `denyObjectFields`. Four rules are also hard-coded so a custom `--catalog` cannot remove them: global auto-approve, `chat.agent.sandbox.allowUnsandboxedCommands: true`, `chat.agentHost.browserUse.enabled: true` and `chat.agentHost.devContainer.credentialForwarding.enabled: true`.

### D7. No default-valued keys in the `rust` pack, with a pinned-by-intent list

The pack drops keys whose value equals the default declared by the locked rust-analyzer manifest. A `pinnedByIntent` list in the pack keeps a key anyway when a reason is given, for example `rust-analyzer.diagnostics.experimental.enable: false`. Default-valued tunables the report recommends, such as `rust-analyzer.procMacro.processes`, become documented per-workspace overrides.

*Alternatives:* pin every default (the current style; hides which keys carry a position) or pin none (loses protection against upstream default flips).

### D8. New personal keys go in the profile block; existing keys change in place

Hover, inlay, completion-filter and `references.excludeTests` additions are personal display choices and go in the `rust` pack's profile block. A key that already exists in the workspace block is changed there, because the workspace value would otherwise override the new profile value.

### D9. Experimental rendering is its own opt-in pack

`editor.textMateWebAssembly` and `editor.experimentalGpuAcceleration` go in a new `perf-experimental` pack selected with `--with`. Adding them to `retina` would break UX symmetry, and adding them to both UX packs would turn an experiment on for everyone.

### D10. Large-repository tuning is its own opt-in pack

`git.autoRepositoryDetection: "openEditors"` and `git.untrackedChanges: "separate"` help large repositories and hide information in small ones, so they go in a `large-repo` pack rather than `core-editor`.

### D11. Tombi replaces even-better-toml in one step, after validation

A validation task compares the two on this repository's TOML files and on a Cargo workspace (schema completion, formatting output, diagnostics). If it passes, `core-editor` swaps the extension, the `[toml]` formatter and the privileged-tier entry in one commit, and `tamasfe.even-better-toml` moves to the unwanted list so the two servers never run together. If it fails, the result is recorded and the swap is dropped.

### D12. Manifest facts are reviewed at pin time and stored in the lock

`vsp dev pins` reads the new VSIX manifest and compares `extensionPack`, `extensionDependencies`, `activationEvents`, `main`, `browser` and the list of native binaries with the facts stored for the previous pin. New pack or dependency entries fail the bump unless accepted with an explicit flag, and the accepted facts are written to `vsp.lock.json`. Sync does not repeat the diff, because the SHA-256 pin already fixes the manifest bytes.

Signature verification runs at the same point. Whether a verifier usable outside VS Code exists is not established, so the requirement is conditional: verify when a signature and verifier are available, otherwise record the pin as signature-unverified and report it.

### D13. Update cooldown is a Default-profile expectation

`extensions.autoUpdate` and `extensions.autoUpdateDelay` are application-scoped, so they are checked by `vsp doctor` against `defaultProfileExpectations`, not written by packs. The expectation accepts `"off"` and, until the next minor release of vsp, the legacy boolean `false` with a migration warning.

### D14. `extensions.allowed` is emitted, not applied

`vsp dev dist` writes an `extensions-allowed.json` fragment built from the publisher allowlist and the lock, with exact versions for publishers outside the core set. vsp does not write it into user settings. Before the documentation recommends it, a task confirms that vsp's own pinned-VSIX installs still succeed with the fragment active.

### D15. Compromise records can be scoped to versions

A catalog record gains an optional `compromisedVersions` list. Step 0 removes an installed extension when its ID is compromised outright or when its installed version is listed. Each new record names the primary advisory it was confirmed against.

### D16. Registry metadata is fetched by a maintainer command

`vsp dev audit` reads the Marketplace gallery and Open VSX APIs and writes a report of install count, last release, licence, verified-publisher status and registry availability. It never runs during sync. Unreachable registries produce exit `7`, matching the incomplete-observation contract.

### D17. Keybindings are managed like settings, with provenance

The pack schema gains `keybindings.profile`. Sync edits the profile's `keybindings.json` with the same lossless JSONC editor, keyed by `(key, command, when)`, and records what it wrote in the XDG state provenance. Conflicts are computed against a default-keybindings snapshot produced with the inventory and against `contributes.keybindings` in the locked VSIX files. They appear in the plan and fail only under `--strict`. Managed keybindings are included in exported bundles.

### D18. Skills have one canonical tree and generated mirrors

Seven canonical skills live under `skills/`: five extension-development skills (`vscode-extension-core`, `vscode-extension-ui`, `vscode-extension-language`, `vscode-extension-ship`, `vscode-extension-ai-mcp`, with testing remaining in `ship`) packaged in a local 5-skill `chatSkills` VSIX, plus two repo-contributor skills outside the VSIX (a trimmed recovery of `5eeed49` `vscode-config` with an explicit coverage map calling `vsp dev validate` / `vsp diff` and no retired Bash/awk validators, and `vsp-profile-authoring`). `scripts/sync-skills.sh --check` strictly manages ONLY these 7 owned skill names across `.agents/skills/` and `.claude/skills/` by default (with configurable `--roots`), never touching `openspec-*` or other unrelated skills. The local, unpublished 5-skill `chatSkills` VSIX is built once to confirm VS Code loads the extension-development skills.

### D19. Rust semantic explorer split out

The Rust semantic explorer prototype (former Group 10) is split into its own OpenSpec change (`add-rust-semantic-explorer`) and excluded from `adopt-*`.

### D21. Symbol-navigation settings live in the `rust` pack

The four rust-analyzer keys go in the `rust` pack's workspace block. The four workbench keys go in its profile block, where `editor.gotoLocation.multipleImplementations: "peek"` overrides the `"goto"` that `core-editor` sets, because packs resolve in dependency order and the later value wins. This was decided and implemented in `dea1d11`.

*Alternative:* put the workbench keys in `core-editor`, where they would help every language. Rejected for that commit because it would have moved all 15 presets' digests by hand. Once `vsp dev golden` exists (D3), promoting them to `core-editor` is a small follow-up, and it is one of the candidates evaluated in task 6.6.

## Risks / Trade-offs

- [Unverified keys enter packs] → The inventory check (D2) blocks unknown keys, and every unverified claim in `research/README.md` has a task.
- [Sandbox defaults break agent workflows, for example `cargo fetch` with network off] → The allow-list ships with the crates.io and GitHub hosts, the change is called out in the changelog, and a user-config override is documented.
- [The sandbox is unavailable on some hosts] → `vsp doctor` reports when the profile enables a sandbox the host cannot provide.
- [Digest churn across all presets hides an unintended change] → `vsp dev golden --check` prints a per-preset key diff next to each moved digest.
- [The value-aware exception (D5) becomes a bypass] → It is limited to one exact key and JSON `false`, with bypass tests for case, nesting and string booleans.
- [Tombi lacks a feature users rely on] → The swap is gated on the validation task and is one revertible commit.
- [A weekly release train outruns the baseline] → `vsp doctor` warns when the host VS Code is more than four minor versions ahead of the policy baseline.
- [Deny-list additions reject existing user overrides] → New rules ship as warnings for one release, then as errors.
- [Keybinding conflicts with a user's own bindings] → vsp never removes or rewrites an entry it did not write, and reports conflicts instead of overriding.
- [Signature verification proves infeasible outside VS Code] → The requirement is conditional and the pin is reported as signature-unverified.
- [An incident ID is wrong and vsp uninstalls a legitimate extension] → No ID is added without a primary advisory, and version-scoped records limit removal to the affected release.
- [Scope: seven capabilities in one change] → Phases are independent; the build phase can be deferred without blocking the first two.

## Migration Plan

0. **Phase 0, landed.** Rust symbol navigation, in `dea1d11`. Nothing further to deploy.
1. **Phase 1, adopt now.** Land the inventory, the golden command, the baseline bump, forbidden and deprecated keys, value lints, deny-list additions as warnings, the agent defaults, the verified rust-analyzer keys, and manifest diffing. Re-baseline once.
2. **Phase 2, validate then adopt.** Run the validation tasks. Land the Tombi swap, the opt-in packs, the verified workbench keys and the signature step according to the results. Promote deny-list warnings to errors. Re-baseline once.
3. **Phase 3, build.** Land keybindings management and the skill suite.

**Rollback:** each phase is a set of revertible commits. Reverting a pack edit and running `vsp dev golden --write` restores the previous digests. The `extensions.autoUpdate` expectation keeps accepting the legacy value for one minor release, so a rollback does not strand migrated users.

## Open Questions

- Should the skills VSIX ever be published, or stay a local build?
- After `retire-legacy-modules-layout` retires `modules/`, should the golden oracle keep the 22 legacy alias digests?
