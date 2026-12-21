# Design: Retire legacy modules/ and profiles/ layout

## Context

`scripts/tests/bats/test_helper.bash:303-304` invokes `bash "${SCRIPTS_DIR}/vspcli"`, which runs the pure-Bash compiler (`scripts/lib/module-resolver.sh`, `scripts/lib/compiler.sh`, `scripts/lib/compose-extensions.sh`) reading `modules/` and `profiles/` unless `VSP_USE_RUST_SHIM=1` is set. Meanwhile, `crates/vsp/tests/golden_parity.rs` and `schema_parity.rs` cross-check `packs/` against `modules/`/`profiles/`, and `.github/workflows/ci.yml:58-98` lints both `packs/rtk-terminal/scripts/` and `modules/capabilities/rtk-terminal/scripts/`.

Retiring `modules/` and `profiles/` is therefore a coordinated cutover of the `vspcli` runtime, BATS harness, Rust parity tests, repo scripts, and CI guards.

## Goals / Non-Goals

**Goals:**

- Make `packs/` + `presets.jsonc` + `catalog/` the single configuration source of truth.
- Cut `scripts/vspcli` over to unconditional Rust `vsp` delegation (`compat-vspcli`) without breaking `vspcli` flags, exit codes, or the 15 canonical + 22 legacy alias bundles.
- Keep `scripts/tests/run.sh` (BATS) and `cargo test` green against the Rust binary.
- Prevent accidental reintroduction of `modules/` or `profiles/` in CI and `pre-commit`.

**Non-Goals:**

- Removing the `vspcli` command name or breaking `vsp compat-vspcli` compatibility.
- Removing `packs/rtk-terminal/scripts/` (the authoritative RTK terminal wrappers).
- Changing the 15 canonical presets or 22 legacy bundle aliases.

## Decisions

### D1. Unconditional Rust shim in `scripts/vspcli`

`scripts/vspcli` delegates unconditionally to `VSP_BIN` (or `bin/vsp` / `target/{release,debug}/vsp`), retiring `VSP_USE_RUST_SHIM=0` Bash-compiler execution. `scripts/tests/bats/test_helper.bash` passes `VSP_BIN` so all BATS suites exercise the compiled binary.

### D2. Targeted BATS migration over wholesale deletion

Suites that test CLI behavior (`cli-flags.bats`, `compat-check.bats`, `detect-toolchain.bats`, `docs-examples.bats`, `import-profile.bats`, `install-extensions-layered.bats`, `profile-catalog-migration.bats`, `validate-security.bats`) are migrated to run against `vsp`/`vspcli` without `modules/` fixtures. Suites that exclusively test internal Bash compiler internals (`module-resolver.bats`, Bash-only `compiler.bats` internals) are retired once equivalent Rust unit/integration coverage in `crates/vsp/tests/` is verified.

### D3. Explicit disposition of external `--catalog` legacy layouts

Before deleting `crates/vsp` legacy-catalog loader support (if any remains), confirm whether external `--catalog <dir>` invocations with a v2 `modules/`+`profiles/` layout should emit a clear deprecation error pointing to `vsp migrate` / `packs/` or retain read-only fallback. Default proposal: fail closed with a clear diagnostic naming the `packs/` layout requirement.

### D4. Single-PR cutover with CI retired-path guard

Removal of `modules/`, `profiles/`, retired `scripts/lib/` files, CI lint list updates, and BATS updates land together so CI never sees a half-retired tree. `.github/workflows/ci.yml` adds `modules/` and `profiles/` to its `git ls-files` retired-files check.

## Risks / Trade-offs

- [BATS tests silently rely on Bash-only flags or stderr formatting] → Run full `CI=true VSP_BIN="$VSP_BIN" bash scripts/tests/run.sh` on macOS and Linux before merging.
- [External scripts call `scripts/compose-settings.sh` or `scripts/lib/*.sh` directly] → Inventory all repo references (`scripts/validate-json.sh`, `scripts/tests/check-ux-symmetry.sh`, `scripts/generate-readme-matrix.sh`, `scripts/git-hooks/pre-commit`) and update or retire them in the same change.
- [Golden oracle loses cross-implementation check] → `vsp dev golden --check` and `crates/vsp/tests/golden_parity.rs` continue verifying deterministic `packs/` output against `v2_1_golden_sha256.json`.
