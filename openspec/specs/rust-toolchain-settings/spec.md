# rust-toolchain-settings Specification

## Purpose

Define what the `rust` pack and its opt-in companion packs configure for rust-analyzer, CodeLLDB, testing and coverage, and the rule that keeps default-valued keys out of the baseline.

## Requirements

### Requirement: Symbol navigation in the workspace layer

The `rust` pack SHALL set, in the workspace layer, `rust-analyzer.workspace.symbol.search.excludeImports`, `rust-analyzer.references.excludeImports` and `rust-analyzer.gotoImplementations.filterAdjacentDerives` to `true`, and `rust-analyzer.cargo.features` to `"all"`.

#### Scenario: A re-exported type is searched
- **GIVEN** a synced Rust workspace in which a type is defined in one module and re-exported from the crate root
- **WHEN** the user searches workspace symbols for the type's name
- **THEN** the type appears once.

#### Scenario: A feature-gated item is searched
- **GIVEN** a synced Rust workspace with a struct behind a non-default Cargo feature
- **WHEN** the user searches workspace symbols for that struct
- **THEN** the struct is found.

### Requirement: Symbol navigation views in the profile layer

The `rust` pack SHALL set, in the profile layer, `editor.gotoLocation.multipleImplementations` to `"peek"`, `search.quickOpen.includeSymbols` to `true`, `outline.collapseItems` to `"alwaysCollapse"` and `breadcrumbs.symbolSortOrder` to `"type"`. These values SHALL apply to presets that include the `rust` pack and SHALL NOT change any other preset.

#### Scenario: A trait has several implementations
- **GIVEN** a profile synced from the `rust` preset and a trait with three implementations
- **WHEN** the user runs Go to Implementations on the trait
- **THEN** a peek view lists all three.

#### Scenario: A preset without the `rust` pack
- **WHEN** a maintainer compiles the `general` preset
- **THEN** its settings are identical to what they were before these keys were added.

### Requirement: Workbench navigation keys are profile-scoped

The policy catalog SHALL classify `search.quickOpen.includeSymbols`, `outline.collapseItems` and `breadcrumbs.symbolSortOrder` as profile-scoped, so they are rejected in workspace settings.

#### Scenario: A pack places a navigation view key in the workspace layer
- **WHEN** a pack sets `outline.collapseItems` in its workspace block
- **THEN** `vsp dev validate` fails and names the key and its scope.

### Requirement: No default-valued keys in the baseline

The `rust` pack SHALL NOT set a key to the value that the locked rust-analyzer manifest declares as its default, unless the pack lists that key as pinned by intent with a stated reason. `vsp dev validate` SHALL report each default-valued key that is not pinned by intent.

#### Scenario: A redundant key is present
- **GIVEN** a locked rust-analyzer whose default for `rust-analyzer.cachePriming.numThreads` is `"physical"`
- **WHEN** the `rust` pack sets that key to `"physical"` without listing it as pinned by intent
- **THEN** `vsp dev validate` reports the key as redundant.

#### Scenario: A default is pinned on purpose
- **GIVEN** the `rust` pack lists `rust-analyzer.diagnostics.experimental.enable` as pinned by intent with a reason
- **WHEN** a maintainer runs `vsp dev validate`
- **THEN** the key is accepted and the reason appears in `vsp show --pack rust`.

### Requirement: Hover detail in the profile layer

The `rust` pack SHALL set, in the profile layer, `rust-analyzer.hover.maxSubstitutionLength` to `40`; `rust-analyzer.hover.show.fields`, `rust-analyzer.hover.show.enumVariants` and `rust-analyzer.hover.show.traitAssocItems` to `10`; and `rust-analyzer.hover.memoryLayout.niches` to `true`.

#### Scenario: Rust profile is synced
- **WHEN** the user syncs a profile built from the `rust` preset
- **THEN** the profile settings contain every key listed above with the listed value, and the workspace settings file contains none of them.

### Requirement: Hint and highlight refinements in the profile layer

The `rust` pack SHALL set to `true`, in the profile layer, `rust-analyzer.inlayHints.rangeExclusiveHints.enable`, `rust-analyzer.inlayHints.parameterHints.missingArguments.enable`, `rust-analyzer.inlayHints.typeHints.hideClosureParameter` and `rust-analyzer.semanticHighlighting.punctuation.separate.macro.bang`.

#### Scenario: Rust profile is synced
- **WHEN** the user syncs a profile built from the `rust` preset
- **THEN** the profile settings set all four keys to `true`.

### Requirement: Completion and reference filtering in the profile layer

The `rust` pack SHALL set to `true`, in the profile layer, `rust-analyzer.completion.hideDeprecated` and `rust-analyzer.references.excludeTests`.

#### Scenario: References exclude tests
- **GIVEN** a synced Rust profile and a function called from library code and from a test
- **WHEN** the user runs Find All References on the function
- **THEN** the test call site is not listed.

### Requirement: Existing workspace keys change in place

When a refinement targets a key that the `rust` pack already sets in the workspace layer, the pack SHALL change the value in the workspace layer and SHALL NOT also set the key in the profile layer. `rust-analyzer.inlayHints.closureCaptureHints.enable` SHALL be `true`.

#### Scenario: Closure capture hints are enabled
- **WHEN** the user syncs a Rust workspace with the `rust` preset
- **THEN** `.vscode/settings.json` sets `rust-analyzer.inlayHints.closureCaptureHints.enable` to `true` and the profile settings do not set that key.

### Requirement: Validated refinements are adopted only after their check passes

`rust-analyzer.completion.termSearch.enable`, `rust-analyzer.typing.triggerChars` and `rust-analyzer.testExplorer` SHALL enter the `rust` pack only after the validation recorded for each has passed. A failed validation SHALL be recorded with its reason and the key SHALL stay out of the pack.

#### Scenario: A validation fails
- **GIVEN** a recorded validation showing that an extended `rust-analyzer.typing.triggerChars` value produces unwanted edits
- **WHEN** a maintainer reviews the pack
- **THEN** the key is absent from the pack and the record states why.

### Requirement: Opt-in nextest runnables

A `rust-nextest` pack SHALL route rust-analyzer test runnables through cargo-nextest. It SHALL be selected explicitly with `--with` or detected when the workspace contains `.config/nextest.toml`, and SHALL NOT be part of any default preset.

#### Scenario: Workspace has a nextest configuration
- **GIVEN** a Cargo workspace containing `.config/nextest.toml`
- **WHEN** the user runs `vsp detect --explain`
- **THEN** the output lists `rust-nextest` as detected and names the file that triggered it.

#### Scenario: Workspace has no nextest configuration
- **WHEN** the user syncs a Cargo workspace that has no `.config/nextest.toml` and no explicit selection
- **THEN** the workspace settings do not set `rust-analyzer.runnables.test.overrideCommand`.

### Requirement: Opt-in deep-dive hints

A `rust-deep-dive` pack SHALL set `rust-analyzer.inlayHints.implicitDrops.enable` to `"always"` and enable reference lenses for methods and enum variants. It SHALL be selected only with `--with`.

#### Scenario: Deep-dive pack is not selected
- **WHEN** the user syncs the `rust` preset without `--with rust-deep-dive`
- **THEN** the settings do not enable implicit drop hints or method reference lenses.

### Requirement: Large-workspace overrides are documented, not baseline

The Rust documentation SHALL describe each rust-analyzer tunable recommended only for large or unusual workspaces (which the `rust` pack SHALL NOT set), and SHALL also document overriding `rust-analyzer.cargo.features` per workspace when features are mutually exclusive.

#### Scenario: Documentation covers every tunable
- **GIVEN** the tunables `rust-analyzer.procMacro.processes`, `rust-analyzer.check.workspace`, `rust-analyzer.check.targets`, `rust-analyzer.check.overrideCommand`, `rust-analyzer.check.invocationStrategy`, `rust-analyzer.check.ignore`, `rust-analyzer.diagnostics.warningsAsHint`, `rust-analyzer.cargo.cfgs`, `rust-analyzer.cargo.extraEnv`, `rust-analyzer.files.exclude`, `rust-analyzer.vfs.extraIncludes` and `rust-analyzer.imports.granularity.enforce`
- **WHEN** a maintainer checks the Rust documentation
- **THEN** each tunable has a description and a user-config example, and none appears in the `rust` pack.

#### Scenario: A user overrides `rust-analyzer.cargo.features` for mutually exclusive features
- **GIVEN** the documented user-config example for overriding `rust-analyzer.cargo.features`
- **WHEN** the user configures a specific feature list for a workspace with mutually exclusive features
- **THEN** the workspace override replaces the `rust` pack's `"all"` default.

#### Scenario: A user tunes a proc-macro-heavy workspace
- **GIVEN** the documented user-config example for `rust-analyzer.procMacro.processes`
- **WHEN** the user adds it to their config and runs `vsp diff --workspace`
- **THEN** the plan shows the key as a user override on top of the `rust` preset.

### Requirement: Distinct tab labels for module entry files

The `rust` pack SHALL configure tab labels in the profile layer so that open `mod.rs`, `lib.rs` and `main.rs` files show their parent directory.

#### Scenario: Two `mod.rs` files are open
- **GIVEN** a synced Rust profile with `src/auth/mod.rs` and `src/store/mod.rs` open
- **WHEN** the user looks at the tab bar
- **THEN** the tabs read `auth/mod.rs` and `store/mod.rs`.

### Requirement: Coverage task

The `rust` pack SHALL provide a workspace task that writes an LCOV report with cargo-llvm-cov to a path Coverage Gutters reads without further configuration.

#### Scenario: Coverage task runs
- **GIVEN** a synced Rust workspace with cargo-llvm-cov installed
- **WHEN** the user runs the coverage task and enables Coverage Gutters
- **THEN** line coverage appears in the editor gutter.

### Requirement: No host-specific paths for standard library sources

The `rust` pack SHALL map standard library sources for debugging only through a mechanism that contains no absolute host path. If no such mechanism exists for the locked CodeLLDB, the pack SHALL NOT set a source map.

#### Scenario: Only a host-specific mapping is available
- **GIVEN** a verification result showing the mapping requires an absolute toolchain path
- **WHEN** a maintainer runs `vsp dev validate`
- **THEN** the pack contains no source map and validation passes.

### Requirement: Unwanted Rust extensions

The `rust` pack SHALL list unmaintained Rust test adapter extensions as unwanted, so profile sync reports them when installed.

#### Scenario: A stale test adapter is installed
- **GIVEN** a profile with `swellaby.vscode-rust-test-adapter` installed
- **WHEN** the user runs `vsp diff -p rust`
- **THEN** the plan lists the extension as unwanted.
