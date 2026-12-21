# settings-policy-currency Specification

## Purpose

Define how the policy catalog stays current with the VS Code release train: which keys and values it rejects, how it decides a key is real, and what it reports about the host.

## Requirements

### Requirement: Declared policy baseline

The policy catalog SHALL declare the VS Code version it was validated against. `vsp doctor` SHALL warn when the VS Code installed on the host is more than four minor versions ahead of that baseline.

#### Scenario: Host is far ahead of the baseline
- **GIVEN** a policy baseline of 1.151 and a host running VS Code 1.156
- **WHEN** the user runs `vsp doctor`
- **THEN** the report contains a warning naming both versions and the command exits `0` unless `--strict` is set.

### Requirement: Forbidden keys

`vsp dev validate` SHALL fail when a pack, preset or user override sets a forbidden key. The forbidden list SHALL include `chat.permissions.default`, `chat.agent.sandbox.fileSystem.mac`, `chat.agent.sandbox.fileSystem.linux`, `chat.agent.sandbox.retryWithAllowNetworkRequests`, `vscode.temporaryDefaultToLocalHarness`, `rust-analyzer.check.invocationLocation` and `rust-analyzer.cargo.buildScripts.invocationLocation`.

#### Scenario: A user override sets a forbidden key
- **GIVEN** a user config that sets `chat.permissions.default`
- **WHEN** the user runs `vsp diff` for any target
- **THEN** vsp reports the key as forbidden for the baseline version and exits with the policy failure code without writing anything.

### Requirement: Deprecated keys carry a removal date

The catalog SHALL record deprecated keys with the date after which they have no effect. A deprecated key SHALL produce a warning before that date and a failure after it. Packs and presets shipped with vsp SHALL NOT set a deprecated key at any time. The deprecated list SHALL include `chat.detectParticipant.enabled`, `chat.useNestedAgentsMdFiles` and `chat.subagents.allowInvocationsFromSubagents`.

#### Scenario: A shipped pack sets a deprecated key
- **GIVEN** a pack that sets `chat.useNestedAgentsMdFiles`
- **WHEN** a maintainer runs `vsp dev validate`
- **THEN** validation fails and names the pack, the key and its removal date.

#### Scenario: A user override sets a deprecated key before its removal date
- **GIVEN** a user config that sets `chat.detectParticipant.enabled` before the recorded removal date
- **WHEN** the user runs `vsp sync` for a profile
- **THEN** sync completes and the report contains a deprecation warning with the removal date.

### Requirement: Value-level lints

Validation of a pack or preset SHALL reject values that the baseline VS Code no longer accepts or that opt out of a better default. In a pack or preset, it SHALL reject `extensions.autoUpdate` set to `true`, `false`, `"onlyEnabledExtensions"` or `"delayed"`, and SHALL reject `diffEditor.diffAlgorithm` or `mergeEditor.diffAlgorithm` set to `"advanced"`.

#### Scenario: A pack pins the legacy diff algorithm
- **WHEN** a pack sets `diffEditor.diffAlgorithm` to `"advanced"`
- **THEN** `vsp dev validate` fails and explains that the value opts out of the default algorithm.

### Requirement: Auto-update expectation uses the current value

The Default-profile check SHALL treat `extensions.autoUpdate` equal to `"off"` as compliant. For one minor release of vsp it SHALL also accept the legacy boolean `false` and report a migration warning. After that release it SHALL report the legacy value as non-compliant.

#### Scenario: Default profile still holds the legacy value
- **GIVEN** a Default profile with `extensions.autoUpdate` set to `false` during the migration release
- **WHEN** the user runs `vsp doctor --strict`
- **THEN** the Default-profile check passes and the report contains a warning telling the user to set `"off"`.

### Requirement: Settings inventory check

vsp SHALL keep an inventory of setting keys declared by the baseline VS Code and by each locked extension manifest. `vsp dev validate` SHALL report every pack key that the inventory does not declare. The report SHALL be a warning while any pack extension lacks inventory coverage, and a failure once coverage is complete.

#### Scenario: A pack sets a key no manifest declares
- **GIVEN** complete inventory coverage
- **WHEN** a pack sets `rust-analyzer.noSuchSetting`
- **THEN** `vsp dev validate` fails and names the pack and the key.

#### Scenario: Inventory is older than the lock
- **GIVEN** a lock entry whose version differs from the version the inventory was built from
- **WHEN** a maintainer runs `vsp dev validate`
- **THEN** validation fails and tells the maintainer to regenerate the inventory.

### Requirement: Host support reporting

`vsp doctor` SHALL report when the host operating system is one the baseline VS Code no longer supports.

#### Scenario: macOS release is past its last supported VS Code version
- **GIVEN** a host running a macOS release that the baseline VS Code does not support
- **WHEN** the user runs `vsp doctor`
- **THEN** the report names the operating system release and the last VS Code version that supports it.
