# legacy-modules-retirement Specification

## Purpose

Define the requirements for retiring the legacy `modules/` and `profiles/` mirror trees, cutting `scripts/vspcli` over to unconditional Rust `vsp` delegation, and updating tests, scripts, and CI gates.

## Requirements

### Requirement: Single source of truth under packs and catalog

The repository SHALL store profile, toolchain, capability, and UX definitions solely under `packs/`, `presets.jsonc`, and `catalog/`, and SHALL NOT track `modules/` or `profiles/` directories.

#### Scenario: Retired directories are absent from git
- **WHEN** CI runs the retired-files `git ls-files` check
- **THEN** zero files under `modules/` or `profiles/` are tracked, and any reintroduction fails CI.

### Requirement: Unconditional vspcli Rust shim delegation

`scripts/vspcli` SHALL delegate all invocations unconditionally to the compiled Rust `vsp` binary (`compat-vspcli`), preserving CLI flags, exit codes, the 15 canonical recipes, and the 22 legacy bundle aliases without requiring `VSP_USE_RUST_SHIM=1`.

#### Scenario: Calling vspcli without environment overrides
- **GIVEN** `VSP_USE_RUST_SHIM` is unset
- **WHEN** a user or test invokes `scripts/vspcli --list`
- **THEN** `scripts/vspcli` delegates to `vsp` and exits `0` with the 15 canonical recipes and 22 aliases.

### Requirement: BATS and Rust test suite cutover

`scripts/tests/bats/test_helper.bash` and all retained BATS suites SHALL execute against the Rust `vsp` binary without reading `modules/` or `profiles/` fixtures, and Rust parity tests SHALL validate `packs/` directly against the golden oracle.

#### Scenario: Full BATS and Cargo test run after retirement
- **WHEN** a maintainer runs `cargo test --locked --workspace --all-features` and `bash scripts/tests/run.sh`
- **THEN** all tests pass with zero references to `modules/` or `profiles/`.

### Requirement: Helper scripts and CI lint alignment

Repository tooling (`scripts/validate-json.sh`, `scripts/tests/check-ux-symmetry.sh`, `scripts/generate-readme-matrix.sh`, `scripts/git-hooks/pre-commit`) and `.github/workflows/ci.yml` SHALL validate `packs/` and `packs/rtk-terminal/scripts/` only, with zero references to retired `modules/` paths.

#### Scenario: CI shell and JSON validation runs
- **WHEN** `.github/workflows/ci.yml` runs ShellCheck, Zsh/Fish syntax checks, and JSON validation
- **THEN** all checks pass without referencing `modules/` or retired Bash compiler libraries.
