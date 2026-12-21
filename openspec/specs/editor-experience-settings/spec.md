# editor-experience-settings Specification

## Purpose

Define the opt-in packs for experimental rendering and large repositories, how evaluated workbench settings are adopted or rejected, and what vsp reports about editor performance limits on the host.

## Requirements

### Requirement: Opt-in experimental rendering

A `perf-experimental` pack SHALL set `editor.textMateWebAssembly` to `true` and `editor.experimentalGpuAcceleration` to `"on"` in the profile layer. It SHALL be selected only with `--with` and SHALL NOT be part of any default preset or UX pack.

#### Scenario: Pack is selected
- **WHEN** the user syncs a profile with `--with perf-experimental`
- **THEN** the profile settings contain both keys and the sync report states that a window reload is required.

#### Scenario: Pack is not selected
- **WHEN** the user syncs any shipped preset without `--with perf-experimental`
- **THEN** the profile settings contain neither key.

### Requirement: UX packs stay symmetric

Adding editor experience settings SHALL NOT change the set of keys defined by the `crisp` and `retina` packs.

#### Scenario: Symmetry check after this change
- **WHEN** a maintainer runs the UX symmetry check
- **THEN** it reports the same key set for `crisp` and `retina` as before this change.

### Requirement: Opt-in large-repository tuning

A `large-repo` pack SHALL set, in the workspace layer, `git.autoRepositoryDetection` to `"openEditors"` and `git.untrackedChanges` to `"separate"`, and SHALL extend `files.watcherExclude` with vendored and dependency directories. It SHALL be selected only with `--with`.

#### Scenario: Pack is selected for a workspace
- **WHEN** the user runs `vsp sync --workspace` with `--with large-repo`
- **THEN** the workspace settings contain the watcher excludes and every exclude pattern ends in `/**`.

### Requirement: Evaluated settings have a recorded decision

Every workbench setting that the research lists as unverified or experimental SHALL have a recorded decision of adopted or rejected, with the reason and the VS Code version it was checked against. A setting SHALL be adopted only when the settings inventory declares it.

#### Scenario: Candidate set is complete
- **GIVEN** the candidates `workbench.editor.navigationScope`, `references.preferredLocation`, `workbench.editor.wrapTabs`, `workbench.editor.pinnedTabsOnSeparateRow`, `workbench.settings.applyToAllProfiles`, `workbench.editor.newTabButton`, `workbench.editor.experimental.emptyEditorHintActions`, `comments.thread.experimental.style`, `keyboard.waylandKeymap`, `workbench.browser.userAgent` and `sessions.changes.testFilePatterns`
- **WHEN** a maintainer lists the decision records
- **THEN** each candidate has exactly one record.

#### Scenario: A candidate is missing from the inventory
- **GIVEN** a candidate setting that the baseline inventory does not declare
- **WHEN** a maintainer records its decision
- **THEN** the decision is rejected with the reason "not declared by the baseline".

#### Scenario: A maintainer looks up why a setting is absent
- **WHEN** a maintainer opens the decision record for `workbench.editor.newTabButton`
- **THEN** the record shows the decision, the reason and the version checked.

### Requirement: Experimental settings register

vsp SHALL list every experimental or preview setting carried by a shipped pack, with its status and the evidence for its benefit graded as measured by the vendor, measured locally or anecdotal. The register SHALL be re-checked whenever the policy baseline changes.

#### Scenario: Baseline is raised
- **GIVEN** a register entry last checked against an older baseline
- **WHEN** a maintainer runs `vsp dev validate` after raising the baseline
- **THEN** validation fails until the entry is re-checked.

### Requirement: Watcher limit reporting

On Linux, `vsp doctor` SHALL report when the file watcher limit is below what the selected workspace needs.

#### Scenario: Limit is too low for the workspace
- **GIVEN** a Linux host whose watcher limit is lower than the number of watched directories in the workspace
- **WHEN** the user runs `vsp doctor` with that workspace selected
- **THEN** the report names the current limit and the count that exceeded it.
