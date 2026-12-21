---
name: vsp-profile-authoring
description: Use when authoring or reviewing artagon-vscode-profiles repository packs, presets, extension catalogs, autonomy policies, golden digests, or OpenSpec changes. Do not use for end-user VS Code config troubleshooting (vscode-config), building VS Code extensions (vscode-extension-*), or agent customization files (.prompt.md, .instructions.md, SKILL.md).
license: MIT
metadata:
  owner: artagon
  version: "1.0.0"
  verified: "2026-12-18"
  vscode_baseline: "1.151"
---

# VSP Profile Authoring

This skill defines repository invariants for contributors modifying `artagon-vscode-profiles`.
All canonical profile definitions live in JSONC sources and are compiled and verified by the Rust `vsp` CLI in `crates/vsp/`.

## Source of truth

| Change target | Canonical source |
| --- | --- |
| Capability, detection signal, or toolchain | `packs/*.jsonc` and `packs/rtk-terminal/` |
| Profile recipe, legacy alias, or display preset | `presets.jsonc` |
| Extension lifecycle status, defaults, publisher policy | `catalog/extensions.jsonc` |
| Setting scopes, forbidden keys, autonomy policy | `catalog/policy.jsonc`, `catalog/setting-scopes.json` |
| Baseline settings inventory | `catalog/settings-inventory.json` |
| VSIX verification metadata | `vsp.lock.json` |
| CLI, resolver, planner, or sync engine | `crates/vsp/` |

### Retired `modules/` and `profiles/` layout

- `packs/*.jsonc`, `presets.jsonc`, `catalog/`, and `vsp.lock.json` are the sole sources of truth; legacy `modules/` and `profiles/` mirrors have been retired and MUST NOT be recreated (CI and pre-commit reject tracked or staged files under `modules/` and `profiles/`).
- Never commit generated artifacts (`_merged/`, `exports/`, `dist/`).

## Core repository invariants

1. **Golden digest parity:**
   - Embedded and on-disk `packs/` definitions for the 15 canonical presets and 22 aliases must compile to identical bytes matching `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`.
   - Any pack edit must regenerate `crates/vsp/tests/fixtures/v2_1_golden_sha256.json` in the same commit:
     ```bash
     ./target/release/vsp --catalog . dev golden --check
     ./target/release/vsp --catalog . dev golden --write
     ```
2. **UX pack symmetry:**
   - `crisp` and `retina` packs must define the exact same set of setting keys (`scripts/tests/check-ux-symmetry.sh`).
3. **Zero AI workspace leakage:**
   - AI packs (`ai-agents`, `ai-copilot`) write to the `profile` layer only, never the `workspace` layer.
4. **Autonomy safety floor:**
   - Built-in policy in `crates/vsp/src/policy.rs` rejects any `chat.tools.*autoApprov*` key by presence.
   - `catalog/policy.jsonc` can add restrictions but never weaken the built-in floor.
5. **Settings inventory verification:**
   - Every key added to a pack must exist in `catalog/settings-inventory.json` (captured from baseline VS Code `1.151` + locked VSIX manifests via `vsp dev inventory --write`).
6. **Documentation policy sync:**
   - Changes to `README.md` matrix or `docs/rust.md` §12 policy blocks require:
     ```bash
     ./target/release/vsp --catalog . dev docs --check
     bash scripts/lib/apply-rust-policy.sh --check
     ```
7. **OpenSpec strict validation:**
   - Validate changes and specs without `--no-validate`:
     ```bash
     openspec validate <change> --strict
     openspec validate --specs --strict
     ```

## Verification checklist before commit

Run from the repository root:

```bash
cargo fmt --all -- --check
cargo test --locked --workspace --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
cargo build --locked --release --bin vsp
./target/release/vsp --catalog . dev validate
./target/release/vsp --catalog . dev golden --check
./target/release/vsp --catalog . dev pins --check --strict
./target/release/vsp --catalog . dev docs --check
bash scripts/lib/apply-rust-policy.sh --check
ruby -c Formula/vsp.rb
```

## Guardrails

- Never weaken `catalog/policy.jsonc` or bypass `vsp dev validate`.
- Never hand-compute golden SHA-256 digests; always use `vsp dev golden --write` and inspect the per-preset key diff.
- Never publish or push tags without explicit user approval.
- Exclude `vsp-profile-authoring` from any extension VSIX `chatSkills` bundle; this skill is for repository contributors only.
