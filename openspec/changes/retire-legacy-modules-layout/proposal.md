# Proposal: Retire legacy modules/ and profiles/ layout and cut over vspcli to Rust

## Why

The repository currently maintains two parallel catalog representations for the 15 canonical presets: the authoritative `packs/` + `presets.jsonc` tree read by the Rust `vsp` binary, and the legacy `modules/` (32 directories) + `profiles/` (15 directories) mirrors read by the Bash compiler (`scripts/lib/{module-resolver,compiler,compose-extensions}.sh`) whenever `scripts/vspcli` runs without `VSP_USE_RUST_SHIM=1`. Per Decision D4 of the v3 release plan, keeping dual mirrors through `adopt-vscode-tweaks-skills-and-extension-vetting` prevented runtime cutover risk during `v3.1.0` and `v3.2.0`, while new Groups 7–8 opt-in packs (`rust-nextest`, `rust-deep-dive`, `perf-experimental`, `large-repo`, keybindings) were already kept Rust-only. Once `adopt-*` lands, retiring the legacy layout eliminates 96+ mirrored files and unifies all CLI and test execution onto the Rust engine.

## What Changes

- **Retire `modules/` and `profiles/`:** Remove `modules/` (capabilities, toolchains, ux) and `profiles/` directories from the repository, making `packs/` + `presets.jsonc` + `catalog/` the sole source of truth.
- **Cut over `scripts/vspcli` to unconditional Rust shim:** Replace the Bash compiler backend in `scripts/vspcli` (currently gated on `VSP_USE_RUST_SHIM=1`) with unconditional delegation to `vsp` (`compat-vspcli`), while preserving `vspcli` CLI flags, exit codes, 15 canonical recipes, and 22 legacy bundle aliases.
- **Retire Bash compiler and legacy helper scripts:** Remove or convert legacy Bash compiler libraries (`scripts/lib/{compiler,module-resolver,compose-extensions}.sh`, `scripts/compose-settings.sh`, `scripts/export-profiles.sh`, `scripts/import-profile.sh`, `scripts/install-extensions.sh`, `scripts/install-workspace.sh`, `scripts/migrate-catalog.sh`, `scripts/open-profiles.sh`, `scripts/detect-toolchain.sh`, `scripts/setup-java-toolchain.sh`, `scripts/check-extension-compatibility.sh`), keeping only non-compiler repo tooling (`scripts/sync-skills.sh`, `scripts/git-hooks/`, `scripts/lib/apply-rust-policy.sh`, `scripts/tests/`).
- **Update BATS, Rust parity tests, and CI:** Update `scripts/tests/bats/test_helper.bash` and affected BATS suites (`cli-flags.bats`, `compat-check.bats`, `compiler.bats`, `detect-toolchain.bats`, `docs-examples.bats`, `import-profile.bats`, `install-extensions-layered.bats`, `module-resolver.bats`, `profile-catalog-migration.bats`, `validate-security.bats`) plus `scripts/tests/{run.sh,check-ux-symmetry.sh}`, `scripts/validate-json.sh`, `scripts/generate-readme-matrix.sh`, `scripts/git-hooks/pre-commit`, Rust parity suites (`golden_parity.rs`, `schema_parity.rs`, `eval_core_engine.rs`), and `.github/workflows/ci.yml`.
- **External `--catalog` decision:** Define explicit fail-closed or compatibility behavior when a caller passes `--catalog <path>` pointing to an external v2 `modules/`+`profiles/` checkout.

## Capabilities

### New Capabilities

- `legacy-modules-retirement`: safe removal of `modules/` and `profiles/`, unconditional `vspcli` Rust shim cutover, BATS/Rust test migration, and CI retired-path enforcement.

### Modified Capabilities

None. Existing `openspec/specs/` entries (`cli-interface`, `profile-composition`, `manage-profile-cli`, etc.) continue to preserve `vspcli` shim behavior and the 15 canonical / 22 legacy alias contract; this change retires the internal `modules/`/`profiles/` backing tree and Bash compiler.

## Impact

- **Repository tree:** Deletes `modules/` (32 directories) and `profiles/` (15 directories), plus retired Bash compiler scripts under `scripts/` and `scripts/lib/`.
- **RTK shell scripts:** `packs/rtk-terminal/scripts/` remains the sole copy of `rtk-init.{bash,zsh,fish}` and `zsh/.z*`; `modules/capabilities/rtk-terminal/scripts/` is removed from `.github/workflows/ci.yml` lint loops.
- **Tests:** BATS suites run against the compiled `vsp` binary via `vspcli` shim; `crates/vsp/tests/golden_parity.rs` and `schema_parity.rs` drop the `embedded vs legacy modules/` assertion while retaining `vsp dev golden --check` against `v2_1_golden_sha256.json`.
- **CI:** `.github/workflows/ci.yml` adds `modules/` and `profiles/` to the retired-files `git ls-files` guard.
