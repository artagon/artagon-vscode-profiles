# Tasks

## 1. Pre-cutover parity & shim verification

- [x] 1.1 Verify `CI=true VSP_USE_RUST_SHIM=1 VSP_BIN="$VSP_BIN" bash scripts/tests/run.sh` passes or document every BATS delta requiring migration
- [x] 1.2 Confirm `crates/vsp/tests/` covers all behaviors previously tested only by `scripts/tests/bats/module-resolver.bats` and `compiler.bats`
- [x] 1.3 Decide and document external `--catalog <v2-dir>` fail-closed error behavior in `crates/vsp`

## 2. Unconditional `vspcli` shim & script retirement

- [x] 2.1 Update `scripts/vspcli` to delegate unconditionally to `vsp` (`VSP_BIN` / `bin/vsp` / `target/*/vsp`) and remove the `VSP_USE_RUST_SHIM=1` branch
- [x] 2.2 Remove retired Bash compiler scripts (`scripts/lib/{compiler,module-resolver,compose-extensions}.sh`, `scripts/compose-settings.sh`, `scripts/detect-toolchain.sh`, `scripts/export-profiles.sh`, `scripts/import-profile.sh`, `scripts/install-extensions.sh`, `scripts/install-workspace.sh`, `scripts/migrate-catalog.sh`, `scripts/open-profiles.sh`, `scripts/setup-java-toolchain.sh`, `scripts/check-extension-compatibility.sh`) after confirming zero remaining callers
- [x] 2.3 Update `scripts/validate-json.sh`, `scripts/tests/check-ux-symmetry.sh`, `scripts/generate-readme-matrix.sh`, and `scripts/git-hooks/pre-commit` to target `packs/` and `presets.jsonc` only

## 3. Remove `modules/` and `profiles/` & update tests

- [x] 3.1 Delete `modules/` (32 directories) and `profiles/` (15 directories) from git
- [x] 3.2 Update `crates/vsp/tests/{golden_parity,schema_parity,eval_core_engine}.rs` to remove `modules/`/`profiles/` mirror assertions while retaining `v2_1_golden_sha256.json` parity
- [x] 3.3 Update `scripts/tests/bats/test_helper.bash`, `scripts/tests/run.sh`, and affected BATS suites (`cli-flags.bats`, `compat-check.bats`, `detect-toolchain.bats`, `docs-examples.bats`, `import-profile.bats`, `install-extensions-layered.bats`, `profile-catalog-migration.bats`, `validate-security.bats`); retire `module-resolver.bats` and Bash-compiler-only tests in `compiler.bats`

## 4. CI & documentation gates

- [x] 4.1 Update `.github/workflows/ci.yml` to remove `modules/capabilities/rtk-terminal/scripts/*` from ShellCheck/Zsh/Fish loops and add `modules/` + `profiles/` to the retired-files `git ls-files` guard
- [x] 4.2 Update `README.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, and `openspec/config.yaml` to reflect `packs/`-only layout and unconditional `vspcli` Rust shim
- [x] 4.3 Run full G1/G2 gates (`cargo test --locked --workspace --all-features`, `vsp dev golden --check`, `bash scripts/tests/run.sh`, `openspec validate --all --strict`) and verify exit `0`
