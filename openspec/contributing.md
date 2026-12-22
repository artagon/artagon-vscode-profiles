# Contributing to VS Code Profiles

Thanks for helping maintain the VS Code profile repository. This guide covers setup, conventions, and the checks used by automation.

## Prerequisites
- Rust toolchain (`cargo`) for building and testing `vsp` (`crates/vsp/`)
- VS Code CLI on PATH (`code --version`) for live profile operations
- `jq`, `shellcheck`, `bats`, `zsh`, `fish`

## Quick Start

```bash
cargo test --locked --workspace --all-features
cargo build --locked --release --bin vsp
./target/release/vsp --catalog . dev validate
./target/release/vsp --catalog . dev golden --check
bash scripts/validate-json.sh
```

## Local Checks

```bash
# Validate JSON/JSONC packs, catalog, policy, and lockfile
bash scripts/validate-json.sh
./target/release/vsp --catalog . dev validate

# Verify golden digests, settings inventory, and generated docs
./target/release/vsp --catalog . dev golden --check
./target/release/vsp --catalog . dev inventory --check
./target/release/vsp --catalog . dev docs --check

# Export deterministic .code-profile bundles
./target/release/vsp --catalog . dev dist --out ./dist

# Run full smoke + BATS test suite
CI=true VSP_BIN="$(pwd)/target/release/vsp" bash scripts/tests/run.sh
```

## Conventions
- Source of truth lives in `packs/*.jsonc`, `presets.jsonc`, `catalog/`, `vsp.lock.json`, and `crates/vsp/`.
- Legacy `modules/` and `profiles/` directories and generated outputs (`_merged/`, `exports/`, `dist/`) are retired/untracked and MUST NOT be committed.
- Update golden digests with `./target/release/vsp --catalog . dev golden --write` whenever a pack or preset change intentionally moves output digests.
- Regenerate `catalog/settings-inventory.json` with `./target/release/vsp --catalog . dev inventory --write` when VS Code baseline or locked extension versions change.

## Workflow
- For non-trivial changes, outline the steps before editing.
- After each edit: run `cargo test --locked --workspace --all-features`, `./target/release/vsp --catalog . dev validate`, `./target/release/vsp --catalog . dev golden --check`, and `bash scripts/validate-json.sh`.
- To apply changes locally, run `vsp sync -p <profile>` or `vsp sync --workspace <path>`, then open with `vsp use <profile>`.
- Enable the repository pre-commit hook with `bash scripts/install-hooks.sh` (or `vsp dev hooks install`).

## Branch and Commit Conventions
- Branch format: `<type>/<change-id>` (examples: `feat/add-new-profile`, `fix/java-gradle-extensions`).
- Commit messages follow conventional commits: `<type>(<scope>): <subject>`.
- Common scopes: `scripts`, `profiles`, `overrides`, `shared`, `agents`, `openspec`, `docs`.

## OpenSpec Workflow
- Read `openspec/AGENTS.md` before creating or modifying OpenSpec changes.
- Use change proposals for new capabilities or behavior changes.
- Validate changes with `openspec validate --strict` when specs are updated.
