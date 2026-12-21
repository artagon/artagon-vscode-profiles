# Snapshot: Rust symbol navigation as implemented

This records group 0 of [`../tasks.md`](../tasks.md): what landed before the proposal was written, and how it was verified.

- **Commit:** `dea1d11157227370aa7c994a82682d0f955fa6ad`, "feat(packs): tune rust pack for symbol navigation"
- **Branch:** `feat/rust-symbol-navigation`, from `main` at `20176d3`
- **Date:** 2026-12-17
- **Size:** 7 files, 73 insertions, 12 deletions

## Files

| File | Change |
|---|---|
| `packs/rust.jsonc` | Four workspace keys and four profile keys added |
| `modules/toolchains/rust/settings.workspace.jsonc` | Same four workspace keys, to keep the legacy tree byte-identical |
| `modules/toolchains/rust/settings.profile.jsonc` | Same four profile keys |
| `catalog/policy.jsonc` | Profile scope entries for three workbench keys |
| `catalog/setting-scopes.json` | The same three entries |
| `crates/vsp/tests/fixtures/v2_1_golden_sha256.json` | `rust` digests re-baselined; note amended |
| `CHANGELOG.md` | `Changed` section under 3.0.0 |

## Settings added

Workspace block:

```jsonc
"rust-analyzer.cargo.features": "all",
"rust-analyzer.workspace.symbol.search.excludeImports": true,
"rust-analyzer.references.excludeImports": true,
"rust-analyzer.gotoImplementations.filterAdjacentDerives": true,
```

Profile block:

```jsonc
"editor.gotoLocation.multipleImplementations": "peek",
"search.quickOpen.includeSymbols": true,
"outline.collapseItems": "alwaysCollapse",
"breadcrumbs.symbolSortOrder": "type"
```

Scope entries, all `"scope": "profile"`: `search.quickOpen.includeSymbols` (boolean), `outline.collapseItems` (`alwaysCollapse`, `alwaysExpand`), `breadcrumbs.symbolSortOrder` (`position`, `name`, `type`).

## Choices made

- **`rust` pack only.** The workbench keys could have gone in `core-editor`. They went in the `rust` pack's profile block so that one preset moved instead of 15.
- **Override, not edit.** `core-editor` still sets `editor.gotoLocation.multipleImplementations` to `"goto"`. The `rust` pack resolves after it and the later value wins; the compiled `rust` bundle was read back to confirm `"peek"`.
- **Default-valued keys left alone.** `rust-analyzer.workspace.symbol.search.scope` and `limit` stayed, because the pack pinned defaults throughout at the time. The redundancy rule in this change revisits that.
- **No rust-analyzer scope entries.** None of the pack's rust-analyzer keys had one, so none were added for the four new ones.

## Digests

| Fixture entry | Before | After |
|---|---|---|
| `merged_settings.rust` | `7987a4533cf33ccdd0fc6bd214a09e69642132f360fd456592028c764d92e989` | `f046e88cfcc20ba4e029566fd7cd045472d18373d012aa8c4163e0c3162d633d` |
| `canonical_bundles["rust.code-profile"]` | `c7192abd1431d6f6bf4373fd0b7aa8e734109218a7b83bb06c0f0d8ed8a1c194` | `f7331831f6c190b7b2a2b3b83fbbd1383c2a44bd3adc343663f8e067aa6e7a45` |
| `dist_sha256sums` for `rust.code-profile`, `rust-profile-crisp.code-profile`, `rust-profile-retina.code-profile` | `c7192abd…c194` | `f7331831…7a45` |
| `exports_sha256sums_15_sha256` | `2eb814685a8cc4e47eaeb165bda465096990229f958bb6eb3e172a7cee9909b8` | `2a64288dbfd5335cf42dbedcc0af2bcdf348553a4fa36cec752a80ace80228ef` |
| `dist_sha256sums_sha256` | `99fb10d655eedaa98146c96b265028485b892bc8f58e1b39cff96625ffbff722` | `5d1734e7951fec841a77d80c828e8277a5f06a495304ceffa1a3802658c4f382` |

`profile_extensions.rust` did not move, since no extension changed. A `vsp dev dist` run was compared with the fixture: the three `rust` lines were the only entries of the 37 that differed.

## Verification

The maintainer's machine shell had no Cargo, so the checks ran on a copy of the tree in a Linux sandbox. The seven committed files were compared with the tested ones by checksum and matched.

| Check | Result |
|---|---|
| `cargo test --locked --workspace` on the unmodified tree | Passed |
| `cargo test --locked --workspace` with the change | 279 passed, 0 failed |
| `vsp --catalog . dev validate` | Passed, 125 files |
| `vsp dev validate` with the embedded catalog | Passed, 42 files |
| `vsp --catalog . dev docs --check` | Passed |
| `scripts/validate-json.sh` (the pre-commit step) | Passed |
| `scripts/lib/apply-rust-policy.sh --check` | Passed |
| `scripts/tests/check-ux-symmetry.sh` | Passed; 15 UX keys, 182 `core-editor` profile keys |
| `scripts/tests/run.sh` (smoke tests and BATS) | 166 of 167 passed |

The one BATS failure is `validate-security: pre-commit hook works without code CLI…`. It failed the same way on the unmodified tree in the same sandbox, so the change did not cause it. The test runs the hook under a stripped `PATH`; why that fails in the sandbox was not isolated further.

Not run: `cargo clippy`, `cargo doc`, `cargo fmt --check` and the release build, because no Rust source changed. Fish, Zsh and ShellCheck were not installed in the sandbox.

## Known consequences

- `rust-analyzer.cargo.features: "all"` also applies to flycheck, so clippy-on-save runs with all features in every workspace synced with the preset.
- The fixture is no longer a pure v2.1 snapshot. Its note says which entries were re-baselined.
- `search.quickOpen.includeSymbols` and `outline.collapseItems` were not confirmed against documentation before landing (task 4.11).
