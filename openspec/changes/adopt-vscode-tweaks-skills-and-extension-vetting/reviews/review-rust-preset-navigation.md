# Review: symbol navigation in the `rust` preset

Reviewed 2026-12-16 against `main` at `20176d3`, read-only. The review compared the `rust` preset with the findings in [`../research/research-rust-symbol-navigation.md`](../research/research-rust-symbol-navigation.md). The last column records what happened to each finding.

Only the repository was read. The Rust profile installed in VS Code on the maintainer's machine was not inspected, so whether the live profile matches the pack is unknown.

## Findings

| # | Finding | Where | Disposition |
|---|---|---|---|
| 1 | Reference lenses on types and traits, and the References hover action, were already enabled | `packs/rust.jsonc` | Kept |
| 2 | Sticky scroll on the outline model and breadcrumbs were already enabled | `packs/core-editor.jsonc` | Kept |
| 3 | `editor.gotoLocation.multipleImplementations` was `"goto"`, so Go to Implementations on a trait with several impls jumped to the first one | `packs/core-editor.jsonc` | Overridden to `"peek"` in the `rust` pack's profile block (`dea1d11`); `core-editor` left unchanged |
| 4 | `rust-analyzer.workspace.symbol.search.excludeImports`, `rust-analyzer.references.excludeImports` and `rust-analyzer.gotoImplementations.filterAdjacentDerives` were not set | `packs/rust.jsonc` | Added in the workspace block (`dea1d11`) |
| 5 | `rust-analyzer.cargo.features` was unset while the pack's doc tasks run `--all-features`, so feature-gated items were documented but not indexed | `packs/rust.jsonc` | Set to `"all"` (`dea1d11`) |
| 6 | `search.quickOpen.includeSymbols`, `outline.collapseItems` and `breadcrumbs.symbolSortOrder` were not set | `packs/core-editor.jsonc` | Added to the `rust` pack's profile block instead, so only the Rust preset changes (`dea1d11`) |
| 7 | `rust-analyzer.workspace.symbol.search.scope: "workspace"` restates the default, and `limit: 256` buys little in VS Code | `packs/rust.jsonc` | Left in place in `dea1d11`; the redundancy rule in this change removes default-valued keys (tasks 4.2 and 4.3) |
| 8 | vsp manages settings, extensions and tasks, but not `keybindings.json`; a `keybindings` section in an imported bundle is tolerated and ignored | `crates/vsp/src/sync.rs` | The `keybindings-management` capability in this change (group 8) |
| 9 | The repository's own `.vscode/settings.json` is untracked, dates from May 2026, has no rust-analyzer keys and sets `editor.hover.showDefinitionPreview`, which the policy forbids | `.vscode/settings.json` | Open: task 4.12 |
| 10 | `docs/rust.md` tells readers to use ⌘T but does not mention the `#` and `*` query suffixes | `docs/rust.md` | Open: task 4.9 |

## What a pack edit touches

Found while planning the edit, and confirmed by making it:

- `golden_parity.rs` asserts that the embedded packs and the legacy `modules/` tree compile to identical bytes, so `modules/toolchains/rust/` must change with `packs/rust.jsonc`.
- Merged settings, bundles and both aggregate `SHA256SUMS` digests are pinned in `crates/vsp/tests/fixtures/v2_1_golden_sha256.json`. Nothing regenerates that file; the digests were recomputed by hand.
- A `core-editor` edit moves all 15 presets and the 22 legacy aliases. Keeping the change in the `rust` pack moved one preset and two aliases.
- `catalog/policy.jsonc` and `catalog/setting-scopes.json` must list the same scope entries.

These are the reasons this change introduces `vsp dev golden` (design decision D3).
