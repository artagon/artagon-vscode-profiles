# Contributing

The unified `vsp` CLI and composition engine live in `crates/vsp/`. Install Rust and Cargo to build or test the engine. For shell and documentation checks, install Bash, `jq`, ShellCheck, Zsh, and Fish. Use the VS Code CLI (`code`) for live profile checks.

## Edit source definitions

Edit the canonical v3 source definitions below. The legacy `modules/` and `profiles/` source mirrors and Bash compiler scripts are retired; `packs/`, `presets.jsonc`, `catalog/`, and `vsp.lock.json` are the sole sources of truth.

| Change | Source |
| --- | --- |
| Capability, detection signal, or toolchain | `packs/*.jsonc` and `packs/rtk-terminal/` |
| Profile recipe, legacy alias, or display preset | `presets.jsonc` |
| Extension lifecycle status, catalog defaults, or publisher policy | `catalog/extensions.jsonc` |
| Setting scopes, forbidden keys, or autonomy policy | `catalog/policy.jsonc` |
| Primary-source VS Code and extension settings inventory | `catalog/settings-inventory.json` |
| VSIX verification metadata | `vsp.lock.json` |
| CLI, resolver, planner, or synchronization behavior | `crates/vsp/` |

Keep pack dependencies and conflicts explicit. Update both scope and policy metadata when introducing a managed setting. Review the platform, version, digest, and approved Marketplace URL for VSIX changes. Keep unverified records marked `pending_refresh`.

## Verify changes

From the repository root:

```sh
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
cargo build --locked --release --bin vsp
./target/release/vsp --catalog . dev validate
./target/release/vsp --catalog . dev dist --out ./dist
./target/release/vsp --catalog . dev docs --check
./target/release/vsp --catalog . dev golden --check
./target/release/vsp --catalog . dev inventory --check
bash scripts/lib/apply-rust-policy.sh --check
ruby -c Formula/vsp.rb
```

The `vsp --catalog . dev validate` command checks the canonical catalog, packs, dependency graph, scope rules, settings inventory currency, and extension policy. The `vsp --catalog . dev docs --check` command verifies both the `README.md` matrix block and the `docs/rust.md` §12 policy blocks. The `vsp --catalog . dev golden --check` command verifies that all 15 canonical presets, 22 legacy aliases, and both aggregate `SHA256SUMS` digests match `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`, printing exact per-preset setting and extension key diffs whenever a digest moves. The `vsp --catalog . dev inventory --check` command verifies `catalog/settings-inventory.json` offline against its `contentSha256` digest, policy `vscodeVersion` baseline, `vsp.lock.json` extension versions, and pack setting declarations. Use `vsp dev dist` to render release bundles. For changes to composition or export, compare two distribution runs in separate directories and review `SHA256SUMS`. Also run validation with the embedded catalog for changes to the snapshot or its loader.

## Build caching (`kache`) and fast local checks

Local Rust builds stay fast across branches and worktrees with [`kache`](https://github.com/kunobi-ninja/kache) (compiler cache) and [`cargo-nextest`](https://nexte.st/). Both are optional: plain `cargo` and GitHub Actions CI build without them.

- **Per-machine `kache` setup:** Run `kache init --check` to preview and `kache init` to configure `rustc-wrapper = "kache"` in your user Cargo config (`~/.cargo/config.toml`). Do not commit `rustc-wrapper = "kache"` in `.cargo/config.toml`, and do not commit `.kache.toml` (it is gitignored because `kache` replaces `~/.config/kache/config.toml` instead of merging).
- **Incremental compilation:** Leave `CARGO_INCREMENTAL` unset. `kache 2.x` uses adaptive incremental compilation for edited workspace crates while restoring dependencies from its content-addressed cache.
- **Diagnostics and bypass:** Run `kache doctor`, `kache stats --last-build`, or `kache explain` to inspect hits and misses. Bypass `kache` for a single invocation with `RUSTC_WRAPPER="" KACHE_DISABLED=1 cargo ...`.
- **Workspace aliases & nextest:** `.cargo/config.toml` defines portable shortcuts (`cargo xcheck`, `cargo xclippy`, `cargo xtest`, `cargo xnextest`, `cargo xdoc`, `cargo xvalidate`), and `.config/nextest.toml` configures `cargo nextest run --workspace --all-features` (`--profile ci` for JUnit output). Cargo builds dependencies with `opt-level = 2` and `debug = false` in dev/test profiles, while `vsp` itself compiles with `debug = "line-tables-only"`.

For changes under `packs/rtk-terminal/scripts/`, run:

```sh
shellcheck packs/rtk-terminal/scripts/rtk-init.bash
zsh -n packs/rtk-terminal/scripts/rtk-init.zsh
for file in packs/rtk-terminal/scripts/zsh/.zshenv \
    packs/rtk-terminal/scripts/zsh/.zprofile \
    packs/rtk-terminal/scripts/zsh/.zshrc \
    packs/rtk-terminal/scripts/zsh/.zlogin; do
  zsh -n "$file" || exit
done
fish -n packs/rtk-terminal/scripts/rtk-init.fish
```

## Prepare a change

1. Stage source and test changes. Leave `_merged/`, `exports/`, and `dist/` outside the commit, and never re-introduce retired `modules/` or `profiles/` directories.
2. If a pack or preset change moves golden digests, inspect the per-preset key diff with `./target/release/vsp --catalog . dev golden --check` (or `cargo run --quiet --bin vsp -- --catalog . dev golden --check`), regenerate `crates/vsp/tests/fixtures/v2_1_golden_sha256.json` and `crates/vsp/tests/fixtures/v2_1_golden_baseline.json` atomically with `./target/release/vsp --catalog . dev golden --write`, re-run `--check`, and list the moved presets in `CHANGELOG.md`.
3. If `catalog/policy.jsonc` (`vscodeVersion`) or any pinned version in `vsp.lock.json` changes, regenerate `catalog/settings-inventory.json` atomically from the baseline VS Code app bundle and locked extension manifests with `./target/release/vsp --catalog . dev inventory --write` (passing `--fetch-manifests` or `--extensions-dir <DIR>` when locked versions are not installed locally), re-run `./target/release/vsp --catalog . dev inventory --check`, and re-run `vsp dev validate` on both the on-disk (`--catalog .`) and embedded catalogs. Never hand-edit `catalog/settings-inventory.json`; both loaders reject tampered `contentSha256` digests offline.
4. If `dev docs --check` reports drift, regenerate the marked sections with `./target/release/vsp --catalog . dev docs --write` (or `cargo run --quiet --bin vsp -- --catalog . dev docs --write`) and re-run `--check`.
5. Include relevant test results and any change to a CLI flag, generated bundle, or security policy in the pull request.

The optional `bash scripts/install-hooks.sh` command sets `core.hooksPath` to `scripts/git-hooks` when the setting is unset. The hook validates the repository and rejects staged generated profile artifacts.
