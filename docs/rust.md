For Rust in VS Code, “automatic documentation visible in the IDE” has 4 separate layers:

1. rustdoc comments (///)
2. rust-analyzer hover/signature docs
3. generated local HTML docs (cargo doc)
4. external crate docs (docs.rs / stdlib)

You want all 4 enabled.

Add this section to your .md file.

---
# Rust API Documentation in VS Code
## Goal
Enable:
- hover documentation
- signature help
- inline API docs
- crate documentation lookup
- stdlib documentation lookup
- generated local docs
- docs visible to CLI agents through MCP/rust-analyzer
- automatic docs refresh during development
This should work for:
- your own crates
- workspace crates
- dependencies
- stdlib APIs
---
# 1. rustdoc Comments
Rust documentation comes from:
```rust
/// Documentation comment
```
Example:
```rust
/// Interns a symbol and returns a stable identifier.
///
/// # Errors
///
/// Returns an error if the symbol exceeds configured limits.
///
/// # Performance
///
/// Expected O(1) lookup after hashing.
///
/// # Safety
///
/// Caller must ensure UTF-8 validity if bypassing checked APIs.
pub fn intern(&self, symbol: &str) -> Result<SymbolId, InternError> {
    todo!()
}
```
This powers:
- hover docs
- signature help
- generated docs
- docs.rs style rendering
- IDE docs
- CLI semantic context
---
# 2. Enable rust-analyzer Hover Docs
Add to `.vscode/settings.json`
```json
{
  "rust-analyzer.hover.actions.enable": true,
  "rust-analyzer.hover.documentation.enable": true,
  "rust-analyzer.hover.links.enable": true,
  "rust-analyzer.signatureInfo.documentation.enable": true,
  "editor.hover.enabled": "on",
  "editor.parameterHints.enabled": true,
  "[rust]": {
    "editor.hover.delay": 300
  }
}
```
This enables:
- hover docs
- function signatures
- trait docs
- type docs
- method docs
- links to definitions
Hover over:
```rust
Vec::push
HashMap
Arc
RwLock
```
and docs appear automatically.
---
# 3. Generate Local HTML Docs
Generate workspace docs:
```bash
cargo doc --workspace --all-features --no-deps
```
Generated docs:
```text
target/doc/
```
Open:
```text
target/doc/index.html
```
Or serve locally:
```bash
python3 -m http.server -d target/doc 8000
```
Open:
```text
http://localhost:8000
```
This gives:
- clickable crate docs
- trait hierarchy
- impl docs
- module docs
- intra-doc links
Like local docs.rs.
---
# 4. Strict Documentation Gate
Require docs to compile cleanly.
Run:
```bash
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```
This catches:
- broken intra-doc links
- doc warnings
- malformed docs
- invalid examples
Recommended for OpenSpec verification.
---
# 5. Intra-doc Links
Use proper Rust intra-doc links.
Example:
```rust
/// Uses [`SymbolInterner`] internally.
///
/// See also [`crate::matcher::Matcher`].
```
This creates clickable IDE/docs links.
---
# 6. Documentation for Workspace Crates
For monorepos:
```text
crates/*
```
workspace docs automatically include:
- parser crate
- runtime crate
- allocator crate
- matcher crate
when using:
```bash
cargo doc --workspace
```
---
# 7. Dependency Documentation
Open dependency docs via hover:
```rust
serde::Serialize
tokio::spawn
bytes::Bytes
```
rust-analyzer pulls docs from dependency metadata automatically.
---
# 8. Stdlib Documentation
Hover over:
```rust
Vec
Option
Result
Arc
RwLock
Iterator
```
Docs come from Rust stdlib source metadata.
---
# 9. Auto-open Docs in Browser
Optional VS Code extension:
```bash
code --install-extension rust-lang.rust-analyzer
```
rust-analyzer provides:
```text
Open Docs
```
actions for symbols.
Right-click symbol:
```text
Go to Definition
Peek Definition
Open Documentation
```
depending on symbol/source availability.
---
# 10. Documentation Search in Editor
Use:
```text
CMD+T
CTRL+T
```
to search symbols across workspace.
Hover reveals docs instantly.
This is much faster than browsing trees.
---
# 11. Documentation Tasks
Add to `.vscode/tasks.json`
```json
{
  "label": "rust: doc",
  "type": "shell",
  "command": "cargo doc --workspace --all-features --no-deps",
  "problemMatcher": "$rustc"
},
{
  "label": "rust: doc strict",
  "type": "shell",
  "command": "RUSTDOCFLAGS='-D warnings' cargo doc --workspace --all-features --no-deps",
  "problemMatcher": "$rustc"
}
```
> **CLI-emitted form**: by default `vspcli apply --target=workspace` writes portable plain `cargo doc` tasks (matching the commands above with `env RUSTDOCFLAGS=...` for cross-shell compatibility). Pass `--rtk-in-workspace` to emit `rtk`-prefixed task commands and RTK terminal profiles.
---
# 12. Docs Policy for AI Agents
Add to:
```text
AGENTS.md
CLAUDE.md
CODEX.md
GEMINI.md
```
```md
## Documentation Policy
Before changing Rust APIs:
1. inspect hover docs
2. inspect trait/type docs
3. inspect signatures
4. inspect generated rustdoc
5. inspect OpenSpec docs
6. inspect local architecture docs
Public API changes require:
- rustdoc updates
- architecture doc updates if behavior changed
- benchmark doc updates if performance changed
Required verification:
```bash
cargo doc --workspace --all-features --no-deps
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```
```
---
# 13. Recommended Documentation Workflow
```text
write rustdoc
 → hover docs update automatically
 → generate local docs
 → verify docs compile cleanly
 → expose docs to CLI agents through rust-analyzer/MCP
```
---
# 14. Recommended Final Documentation Stack
```text
rustdoc comments
rust-analyzer hover docs
signature help
local cargo doc HTML
OpenSpec docs
Foam wiki docs
MCP semantic context
```
---
# Reality Check / Adversarial Review
Verified:
- rustdoc comments power hover docs
- cargo doc workflow
- rust-analyzer hover/signature docs
- intra-doc links
- local HTML docs generation
- strict rustdoc verification
Explicitly NOT assumed:
- Smart Context MCP guaranteed hover-doc exposure
- perfect macro-generated hover docs
- docs.rs offline mirroring
- automatic browser opening across all platforms
Treat MCP documentation capabilities as runtime-discovered.

---
# 15. Workspace Symbol Search Suffixes (`#` and `*`)

rust-analyzer's Workspace Symbol Search (`⌘T` / `Ctrl+T`) tunes scope and kind per query using suffixes rather than settings:

| Query | Matches |
|---|---|
| `Foo` | Types in the workspace |
| `foo#` | All symbols in the workspace, including functions and methods |
| `Foo*` | Types in the workspace, dependencies, and the standard library |
| `foo#*` | All symbols, including dependencies and the standard library |

Path-style queries such as `module::Foo` are not supported in VS Code.

---
# 16. Locked Manifest Defaults & `pinnedByIntent` (`rust-lang.rust-analyzer@0.4.3134`)

The `rust` pack omits keys whose value equals the locked extension manifest default in `catalog/settings-inventory.json`, unless explicitly declared in `pinnedByIntent` with a reason.

### Pinned by Intent

| Key | Value | Locked Default | Reason |
|---|---|---|---|
| `rust-analyzer.diagnostics.experimental.enable` | `false` | `false` | Keep experimental rust-analyzer diagnostics disabled to avoid false positives even if upstream changes the default |

### Verified Redundant Defaults Removed from `packs/rust.jsonc`

Verified against `rust-lang.rust-analyzer@0.4.3134` (`manifestSha256: fd6f94a11136adcfeba82f2c434b6e0597caea6c430460a38e5063771b3a6832`) and `vadimcn.vscode-lldb` in `catalog/settings-inventory.json`:

| Setting Key | Locked Default | Source |
|---|---|---|
| `rust-analyzer.procMacro.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.cargo.buildScripts.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.cargo.extraEnv` | `{}` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.cachePriming.numThreads` | `"physical"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.check.workspace` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.checkOnSave` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.diagnostics.disabled` | `[]` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.imports.granularity.group` | `"crate"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.imports.prefix` | `"crate"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.completion.autoimport.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.completion.autoself.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.completion.callable.snippets` | `"fill_arguments"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.completion.postfix.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.typeHints.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.parameterHints.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.chainingHints.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.bindingModeHints.enable` | `false` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.closingBraceHints.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.closingBraceHints.minLines` | `25` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.expressionAdjustmentHints.enable` | `"never"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.discriminantHints.enable` | `"never"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.genericParameterHints.const.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.genericParameterHints.type.enable` | `false` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.inlayHints.genericParameterHints.lifetime.enable` | `false` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.actions.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.actions.run.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.actions.debug.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.actions.gotoTypeDef.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.actions.implementations.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.documentation.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.documentation.keywords.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.links.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.memoryLayout.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.hover.dropGlue.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.signatureInfo.documentation.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.semanticHighlighting.strings.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.lens.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.lens.run.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.lens.debug.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.lens.implementations.enable` | `true` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.lens.references.enumVariant.enable` | `false` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.lens.references.method.enable` | `false` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.workspace.symbol.search.scope` | `"workspace"` | `rust-lang.rust-analyzer@0.4.3134` |
| `rust-analyzer.rustfmt.rangeFormatting.enable` | `false` | `rust-lang.rust-analyzer@0.4.3134` |
| `lldb.displayFormat` | `"auto"` | `vadimcn.vscode-lldb` |
| `lldb.dereferencePointers` | `true` | `vadimcn.vscode-lldb` |
| `lldb.suppressMissingSourceFiles` | `true` | `vadimcn.vscode-lldb` |

### VS Code `1.151.0` Navigation Keys Confirmed Against Inventory

- `search.quickOpen.includeSymbols`: `core`, `boolean`, default `false` (pack sets `true`).
- `outline.collapseItems`: `core`, `string` (`["alwaysCollapse", "alwaysExpand"]`), default `"alwaysExpand"` (pack sets `"alwaysCollapse"`).
- `breadcrumbs.symbolSortOrder`: `core`, `string` (`["position", "name", "type"]`), default `"position"` (pack sets `"type"`).
- `editor.gotoLocation.multipleImplementations`: `core` (pack sets `"peek"` overriding `core-editor`'s `"goto"`).
- `workbench.editor.customLabels.patterns`: `core`, `object`, default `{}` (pack labels `mod.rs`, `lib.rs`, and `main.rs` tabs with their parent directory or crate name in the profile layer).

---
# 17. Coverage Task & Coverage Gutters

The `rust` pack emits a `rust: coverage` task into `.vscode/tasks.json`:

```json
{
  "label": "rust: coverage",
  "type": "shell",
  "command": "cargo llvm-cov --workspace --all-features --lcov --output-path target/lcov.info",
  "group": { "kind": "test", "isDefault": false },
  "problemMatcher": ["$rustc"]
}
```

It also sets `"coverage-gutters.manualCoverageFilePaths": ["target/lcov.info"]` in the workspace layer so Coverage Gutters reads the LCOV output directly without touching `git status` or tripping `search.exclude` on `target/`.

---
# 18. Large-Workspace & Per-Workspace Overrides (Not Set in Baseline)

The `rust` pack deliberately omits tunables intended only for large monorepos or crates with non-standard builds. Configure them in `~/.config/vsp/config.jsonc` (for a personal derived profile) or per-repo in `.vscode/settings.json`.

### Overriding `rust-analyzer.cargo.features` for Mutually Exclusive Features

The `rust` pack sets `"rust-analyzer.cargo.features": "all"` so feature-gated symbols appear in navigation and flycheck. For a crate or workspace with mutually exclusive Cargo features (where `--all-features` fails to compile), override it to an explicit feature list in your user config (or per-workspace `.vscode/settings.json`):

```jsonc
{
  "version": 1,
  "profiles": {
    "rust-exclusive-features": {
      "extends": "rust",
      "overrides": {
        "rust-analyzer.cargo.features": ["runtime-tokio"]
      }
    }
  }
}
```

### Large-Workspace Tunables (User-Config Examples)

None of the 12 keys below is set in `packs/rust.jsonc`. Each example below works in `~/.config/vsp/config.jsonc` and validates cleanly with `vsp diff --workspace`:

1. **`rust-analyzer.procMacro.processes`** (default `2`): parallel `proc-macro-srv` worker count; raise to `3`–`4` on proc-macro-heavy monorepos (uses extra RAM).
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.procMacro.processes": 4 } } } }
```

2. **`rust-analyzer.check.workspace`** (default `true`): set `false` on large workspaces so flycheck runs `-p <current-package>` instead of checking the whole workspace on every save.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.check.workspace": false } } } }
```

3. **`rust-analyzer.check.targets`** (default `null`): cross-platform target triples checked by flycheck; multiplies check time, so enable only on cross-target crates.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.check.targets": ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"] } } } }
```

4. **`rust-analyzer.check.overrideCommand`** (default `null`): custom JSON-diagnostic flycheck command for huge workspaces or non-Cargo build systems (supports `{saved_file}` and `{label}`).
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.check.overrideCommand": ["cargo", "clippy", "--workspace", "--message-format=json"] } } } }
```

5. **`rust-analyzer.check.invocationStrategy`** (default `"per_workspace"`): set `"once"` together with `rust-analyzer.check.overrideCommand` so the custom check command runs once per save rather than once per workspace.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.check.invocationStrategy": "once" } } } }
```

6. **`rust-analyzer.check.ignore`** (default `[]`): suppress specific flycheck diagnostic codes temporarily during large refactors.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.check.ignore": ["dead_code"] } } } }
```

7. **`rust-analyzer.diagnostics.warningsAsHint`** (default `[]`): downgrade noisy warning codes to editor hints so they stay out of the Problems panel.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.diagnostics.warningsAsHint": ["unused_variables"] } } } }
```

8. **`rust-analyzer.cargo.cfgs`** (default `["debug_assertions", "miri"]`): extra `cfg` flags for rust-analyzer analysis (prefix with `!` to disable a default cfg).
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.cargo.cfgs": ["debug_assertions", "miri", "tokio_unstable"] } } } }
```

9. **`rust-analyzer.cargo.extraEnv`** (default `{}`): environment variables passed only to rust-analyzer's isolated Cargo invocations (for example shrinking debuginfo in RA's `targetDir`).
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.cargo.extraEnv": { "CARGO_PROFILE_DEV_DEBUG": "line-tables-only" } } } } }
```

10. **`rust-analyzer.files.exclude`** (default `[]`): relative directory paths (not globs) excluded from rust-analyzer's VFS; pair with `files.watcherExclude`.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.files.exclude": ["vendor", "third_party/big"] } } } }
```

11. **`rust-analyzer.vfs.extraIncludes`** (default `[]`): additional directories outside Cargo's standard layout (such as generated sources) to load into rust-analyzer's VFS.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.vfs.extraIncludes": ["generated/src"] } } } }
```

12. **`rust-analyzer.imports.granularity.enforce`** (default `false`): enforce configured import granularity across all edited files even when existing imports in the file use a different style.
```jsonc
{ "version": 1, "profiles": { "rust-tuned": { "extends": "rust", "overrides": { "rust-analyzer.imports.granularity.enforce": true } } } }
```
