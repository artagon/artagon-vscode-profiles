# Tasks

Phases follow design.md: group 0 has landed, groups 1–5 adopt now, groups 6–7 validate then adopt, groups 8–10 build. Research references point to the files indexed in `research/README.md`.

## 0. Rust symbol navigation (landed in `dea1d11`)

- [x] 0.1 Add the four rust-analyzer navigation keys to the `rust` pack's workspace block and its legacy mirror; verified by reading the keys back from a compiled `rust` bundle
- [x] 0.2 Add the four workbench navigation keys to the `rust` pack's profile block and its legacy mirror; verified that the compiled `rust` bundle carries `"peek"` over `core-editor`'s `"goto"`
- [x] 0.3 Add profile scope entries for the three workbench keys to `catalog/policy.jsonc` and `catalog/setting-scopes.json`; verified by `vsp dev validate` on the on-disk and embedded catalogs
- [x] 0.4 Re-baseline the `rust` digests in the golden fixture; verified by `cargo test --locked --workspace` (279 passed) and by a `vsp dev dist` run in which only the three `rust` entries moved
- [x] 0.5 Add the changelog entry and record the evidence in `snapshots/rust-symbol-navigation-implementation.md`; verified by `vsp dev docs --check`

## 1. Foundations: golden command, inventory, baseline

- [ ] 1.1 Add `vsp dev golden --check` and `--write`; verify `--check` passes on the unmodified tree and `--write` reproduces the current fixture byte for byte in a new test
- [ ] 1.2 Make `--check` print the per-preset key diff next to each moved digest; verify with a test that changes one pack key and asserts the diff names it
- [ ] 1.3 Add `vsp dev inventory --write` that builds `catalog/settings-inventory.json` from VS Code 1.151 default settings and each locked VSIX manifest; verify the file lists `editor.stickyScroll.enabled` and `rust-analyzer.cargo.features`
- [ ] 1.4 Add the inventory check to `vsp dev validate` in warning mode, including the stale-inventory failure; verify with tests for an unknown key and for a lock version the inventory was not built from
- [ ] 1.5 Raise the policy baseline to 1.151 in `catalog/policy.jsonc` and `catalog/setting-scopes.json`; verify `vsp dev validate` passes for the on-disk and embedded catalogs
- [ ] 1.6 Add the `vsp doctor` warning for a host more than four minor versions ahead of the baseline; verify with a stubbed `code --version` test
- [ ] 1.7 Add the host support check to `vsp doctor`; verify with stubbed operating system versions for a supported and an unsupported release
- [ ] 1.8 Document both commands and the re-baseline rule in `CONTRIBUTING.md`; verify the documented commands run as written and `vsp dev docs --check` passes

## 2. Policy currency

- [ ] 2.1 Add the seven forbidden keys from the `settings-policy-currency` spec to both catalogs; verify a test rejects each key in a pack and in a user override
- [ ] 2.2 Add the deprecated-key list with removal dates and the warn-then-fail behaviour; verify tests for a shipped pack (fail), a user override before the date (warn) and after it (fail)
- [ ] 2.3 Remove `chat.detectParticipant.enabled` and `chat.useNestedAgentsMdFiles` from `ai-agents`, `ai-copilot` and their legacy mirrors; verify `vsp dev validate` passes and the embedded-equals-legacy test passes
- [ ] 2.4 Add the value lints for `extensions.autoUpdate` and the diff algorithm keys; verify a test per rejected value
- [ ] 2.5 Confirm on VS Code 1.151 that `extensions.autoUpdate` accepts only `"on"` and `"off"`; record the result in `research/README.md`
- [ ] 2.6 Change the Default-profile expectation and the built-in floor to accept `"off"`, with the legacy `false` accepted under a migration warning; verify tests for `"off"`, legacy `false` and `"on"`
- [ ] 2.7 Add a changelog entry naming the breaking changes and run `vsp dev golden --write`; verify `cargo test --workspace` passes and the entry lists the presets that moved

## 3. Agent autonomy

- [ ] 3.1 Check the three unconfirmed claims (the `chat.tools.autoApprove` rename, `chat.agentHost.mcpSkills.enabled`, the `allowLocalNetwork` default) against the 1.151 inventory and the AI settings reference; record each result in `research/README.md`
- [ ] 3.2 Add the `denyNonEmptyKeys`, `denyPositiveNumberKeys` and `denyObjectFields` rule kinds to the policy schema; verify schema tests and one enforcement test per kind
- [ ] 3.3 Add the deny rules from the `agent-autonomy-policy` spec in warning mode; verify a test per rule, each with nested-path, mixed-case and string-boolean variants
- [ ] 3.4 Hard-code the four floor rules; verify a test that loads a catalog with no autonomy rules and still rejects each
- [ ] 3.5 Implement the `false`-only exception for `chat.tools.edits.autoApprove`; verify tests for an accepted map, a `true` entry, a string `"false"`, a nested object and a differently cased key
- [ ] 3.6 Add the safe agent defaults to the `ai-agents` and `ai-copilot` profile blocks and their legacy mirrors; verify the compiled `ai`, `ai-plus` and `ai-copilot` settings contain each key and the workspace AI-leakage BATS test passes
- [ ] 3.7 Add the workspace autonomy audit to `vsp doctor` and `vsp detect --explain`; verify a test finds a seeded key and the workspace file's bytes are unchanged
- [ ] 3.8 Add the shipped-pack rule for cost-bearing and experimental agent features; verify a test per key
- [ ] 3.9 Make every AI-off composition set `chat.disableAIFeatures`; verify tests for `--ai off`, `--no-ai` and the `general-minimal` preset
- [ ] 3.10 Add the `vsp doctor` report for a configured sandbox the host cannot provide; verify with a stubbed host capability
- [ ] 3.11 Document the agent defaults, the sandbox allow-list override and the audit in `README.md`; add a changelog entry and run `vsp dev golden --write`; verify `vsp dev docs --check` passes

## 4. Rust settings with primary-source evidence

- [ ] 4.1 Add the `pinnedByIntent` list to the pack schema and the redundancy report to `vsp dev validate`, using manifest defaults from the inventory; verify tests for a redundant key and a pinned-by-intent key
- [ ] 4.2 Confirm from the locked rust-analyzer manifest the default of each key the research calls redundant; record the table in `docs/rust.md`
- [ ] 4.3 Remove the confirmed default-valued keys from the `rust` pack and its legacy mirror and pin `rust-analyzer.diagnostics.experimental.enable` by intent; verify `vsp dev validate` reports no redundant key
- [ ] 4.4 Add the profile-layer refinements listed in the `rust-toolchain-settings` spec; verify the compiled `rust` profile contains each key and the compiled workspace settings contain none
- [ ] 4.5 Set `rust-analyzer.inlayHints.closureCaptureHints.enable` to `true` in the workspace block; verify the BATS Rust settings test asserts the new value
- [ ] 4.6 Add tab labels for `mod.rs`, `lib.rs` and `main.rs` after the inventory confirms the keys; verify in a synced profile that two open `mod.rs` tabs show their directories
- [ ] 4.7 Add the coverage task and the Coverage Gutters lookup path; verify the task is emitted to `.vscode/tasks.json` and a BATS test asserts its command
- [ ] 4.8 Add `swellaby.vscode-rust-test-adapter` to the catalog and the `rust` pack's unwanted list; verify a plan lists it as unwanted
- [ ] 4.9 Write the large-workspace section of `docs/rust.md` with a user-config example per key, and document the `#` and `*` workspace symbol query suffixes; verify each example passes `vsp diff --workspace` on a fixture
- [ ] 4.10 Add a changelog entry and run `vsp dev golden --write`; verify only the `rust` digests move
- [ ] 4.11 Confirm `search.quickOpen.includeSymbols`, `outline.collapseItems` and the default of `editor.gotoLocation.multipleImplementations`, which landed in `dea1d11` without a documentation check, against the 1.151 inventory; record the result in `research/research-rust-symbol-navigation.md`
- [ ] 4.12 Sync this repository's own workspace with the `rust` preset and decide whether `.vscode/` is tracked or ignored; verify `vsp diff --check --workspace .` reports no drift and no forbidden key

## 5. Extension vetting

- [ ] 5.1 Record manifest facts in `vsp.lock.json` for every current pin; verify the lock validates and a test reads the facts back
- [ ] 5.2 Add the manifest comparison, refusal and explicit acceptance to `vsp dev pins`; verify tests for an added dependency (refused), an accepted addition and an unchanged manifest
- [ ] 5.3 Confirm the key and default of `extensions.autoUpdateDelay` on VS Code 1.151; record the result in `research/README.md`
- [ ] 5.4 Add the `extensions.autoUpdateDelay` expectation and the exempt-publisher report to `vsp doctor`; verify tests for a low delay and a drifted exempt extension
- [ ] 5.5 Add `compromisedVersions` to the catalog schema, version-scoped removal to Step 0, and the advisory requirement to validation; verify tests for a listed version, an unlisted version and a record without an advisory
- [ ] 5.6 Confirm each 2026 incident identifier and version in the research against its primary advisory; record the advisory link per identifier in `research/README.md`
- [ ] 5.7 Add the confirmed compromise and impersonation records to `catalog/extensions.jsonc`; verify `vsp dev validate` passes and a doctor test reports a seeded impersonator
- [ ] 5.8 Add the superseded-by-built-in status and the PDF viewer records after confirming the built-in preview on the baseline; verify a plan lists a seeded viewer as unwanted
- [ ] 5.9 Add `vsp dev audit` with the metadata report, the activation audit and exit `7` when a registry is unreachable; verify tests against mock registry servers and an offline run
- [ ] 5.10 Generate vetting records for every catalog extension from the audit output and enable the admission rule; verify `vsp dev validate` fails for a pack extension without a record
- [ ] 5.11 Emit the `extensions.allowed` fragment from `vsp dev dist`; verify two runs produce identical bytes
- [ ] 5.12 Install a pinned VSIX into a scratch profile with the fragment active; record whether the install succeeds and document the sideload caveat accordingly
- [ ] 5.13 Add the registry preference rule to pin creation; verify a test with an identifier on both mock registries
- [ ] 5.14 Update `docs/EXTENSION_COMPATIBILITY.md` and the security section of `README.md`, and add a changelog entry; verify `vsp dev docs --check` passes

## 6. Validation runs

- [ ] 6.1 Compare `tombi-toml.tombi` with `tamasfe.even-better-toml` on this repository's TOML files and a Cargo workspace (schema completion, formatting output, diagnostics); record pass or fail with the evidence in `research/README.md`
- [ ] 6.2 Run rust-analyzer's run and debug lenses, a single test and an ignored test through the nextest override command; record the working command or the failure
- [ ] 6.3 Exercise `rust-analyzer.completion.termSearch.enable`, the extended `rust-analyzer.typing.triggerChars` and `rust-analyzer.testExplorer` on a real workspace after confirming each key in the locked manifest; record a decision per key
- [ ] 6.4 Check whether the locked CodeLLDB maps standard library sources without an absolute path; record the mechanism or its absence
- [ ] 6.5 Check whether the default `sessions.changes.testFilePatterns` already cover Rust test layouts; record the result
- [ ] 6.6 Check every candidate in the `editor-experience-settings` spec against the inventory and write its decision record, including whether the workbench navigation keys from group 0 move to `core-editor`; verify each candidate has a record with a reason and version
- [ ] 6.7 Measure the experimental tokenizer and GPU renderer on macOS Apple Silicon and on Linux, including the fallback after a GPU failure; record the figures as measured locally
- [ ] 6.8 Determine whether registry signatures can be verified outside VS Code; record the verifier or the reason none is usable
- [ ] 6.9 Re-check the status of `extensions.experimental.affinity` on the baseline; record it in the experimental settings register

## 7. Adoption of validated items

- [ ] 7.1 If 6.1 passed, swap the TOML extension, the `[toml]` formatter, the privileged-tier entry and the lock pin, and list `tamasfe.even-better-toml` as unwanted; verify a plan for an old profile installs one and flags the other
- [ ] 7.2 If 6.2 passed, add the `rust-nextest` pack with its detection rule; verify `vsp detect --explain` on fixtures with and without `.config/nextest.toml`
- [ ] 7.3 Add the `rust-deep-dive` pack; verify its keys appear only with `--with rust-deep-dive`
- [ ] 7.4 Add the rust-analyzer keys that passed 6.3 and 6.5, and the source mapping if 6.4 found a path-free mechanism; verify the compiled settings and that validation finds no host path
- [ ] 7.5 Add the `perf-experimental` pack and the reload notice; verify the UX symmetry check reports an unchanged key set
- [ ] 7.6 Add the `large-repo` pack; verify every watcher exclude ends in `/**` and the keys appear only with `--with large-repo`
- [ ] 7.7 Adopt the workbench keys accepted in 6.6 and add the experimental settings register with its baseline re-check rule; verify a test fails validation for a stale register entry
- [ ] 7.8 Record signature status in the lock according to 6.8 and report unverified pins in `vsp doctor`; verify tests for verified, failed and unverified
- [ ] 7.9 Add the Linux watcher limit report to `vsp doctor`; verify with a stubbed limit below and above a fixture's directory count
- [ ] 7.10 Promote the deny rules from warnings to failures, and the inventory check to a failure once every pack extension is covered; verify the tests from 3.3 and 1.4 now assert failures
- [ ] 7.11 Regenerate the README matrix, add a changelog entry and run `vsp dev golden --write`; verify `vsp dev docs --check` passes and the entry lists the presets that moved

## 8. Keybindings management

- [ ] 8.1 Add `keybindings.profile` to the pack schema with the language-scope rule for toolchain packs; verify schema tests and a validation failure for an unscoped Rust entry
- [ ] 8.2 Produce the default-keybindings snapshot with the inventory and read `contributes.keybindings` from locked manifests; verify the snapshot contains the default binding for Go to Definition
- [ ] 8.3 Implement the merge in sync with ownership recorded in the provenance state; verify tests for added entries, preserved user entries and comments, a dropped entry and a reformatted file
- [ ] 8.4 Add keybinding changes and conflicts to `vsp diff` and dry-run output, with `--strict` failing on conflicts; verify a test per case
- [ ] 8.5 Include managed keybindings in exported bundles; verify a bundle round-trips through `vsp sync --from` and run `vsp dev golden --write`
- [ ] 8.6 Confirm each proposed command identifier and its lack of a default binding in the locked rust-analyzer manifest, then add the initial Rust set; verify validation fails when the pack binds a command the manifest already binds
- [ ] 8.7 Document the pack syntax, ownership and conflict behaviour in `README.md` and add a changelog entry; verify the documented example syncs on a fixture profile

## 9. Extension-development skills

- [ ] 9.1 Create the canonical `skills/` tree and the mirror script with a `--check` mode, and add the check to CI; verify the check fails after a hand edit to a mirror
- [ ] 9.2 Add the structure check for line count, frontmatter name and cited sources; verify it fails for each violation on fixtures
- [ ] 9.3 Write `vscode-extension-core` with its references and the manifest lint script; verify the script's tests cover each failure listed in the spec
- [ ] 9.4 Write `vscode-extension-ui` with its references and the webview policy script; verify the script's tests cover a missing policy, a remote script and unrestricted resource roots
- [ ] 9.5 Write `vscode-extension-language` with the Rust appendix; verify the appendix's examples run against the explorer fixture workspace
- [ ] 9.6 Write `vscode-extension-ship` with the package content check; verify the check's tests cover an added file and a secret-pattern file
- [ ] 9.7 Write at least 20 evaluation prompts with deterministic checks and the negative prompts for trigger precision; verify the grader runs end to end and store the first results
- [ ] 9.8 Build a local package that contributes the four skills and install it in the baseline VS Code; verify the skills appear in the skill list, then remove the package
- [ ] 9.9 Document how to install, evaluate and revise the skills; verify the documented commands run as written

## 10. Rust semantic explorer prototype

- [ ] 10.1 Scaffold `extensions/rust-semantic-explorer/` and exclude it from the Cargo workspace, release archives and Homebrew formula; verify the manifest passes the lint script from 9.3 and a release archive build contains no extension file
- [ ] 10.2 Test whether go-to-definition on a module declaration resolves its file, including a path attribute; record the result and choose the resolution strategy
- [ ] 10.3 Build the workspace, package and target nodes from Cargo metadata, with no process started in an untrusted workspace; verify extension tests on a fixture with library, binary, test and example targets
- [ ] 10.4 Load module, type and member nodes lazily from document symbols, cached per file version, with implementation blocks grouped under their type; verify tests assert no symbol request before expansion and correct grouping
- [ ] 10.5 Add the loading state while the language server starts, and scoped refresh on save; verify tests for population after readiness and for unrelated nodes staying expanded
- [ ] 10.6 Add open-on-select, the reveal command and the two filters; verify a test per behaviour
- [ ] 10.7 Add the optional public API view, off by default, with the missing-toolchain message; verify the standard tree works with the view on and no toolchain installed
- [ ] 10.8 Verify on a large workspace that one rust-analyzer process exists and that the extension stays inactive in a workspace without a Cargo manifest
- [ ] 10.9 Write the extension's README with local build and install steps; verify the steps produce an installable package

## 11. Integration checks

- [ ] 11.1 Run `openspec validate adopt-vscode-tweaks-skills-and-extension-vetting --strict`; verify it passes
- [ ] 11.2 Run the full verification list in `CONTRIBUTING.md`, including two `vsp dev dist` runs and the BATS suite; verify every command passes and the two distributions match
- [ ] 11.3 Sync the `rust` and `ai` presets into scratch profiles on macOS and on Linux; verify `vsp doctor --strict` passes after `extensions.autoUpdate` is migrated and an agent session reports the sandbox as on
- [ ] 11.4 Confirm every item under "Claims the report flags as unverified" in `research/README.md` has a recorded result; verify none is left open

## Workflow follow-up

- Archive this change after `unify-vsp-cli-and-composition`, so the lock-tier requirements it extends are already in `openspec/specs/`.
- One minor release after the migration lands, stop accepting the legacy `extensions.autoUpdate` value.
- Decide whether the explorer moves to its own repository before any public release.
