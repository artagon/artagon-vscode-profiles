# extension-vetting Specification

## Purpose

Define the checks vsp applies to extensions beyond digest pinning: manifest review on pin bumps, signature status, update cooldown, allow-list generation, version-scoped compromise records, registry metadata audits and admission rules for presets.

## Requirements

### Requirement: Manifest review on pin bumps

When a maintainer bumps a pinned extension, vsp SHALL compare the new package manifest with the facts recorded for the previous pin: extension pack members, extension dependencies, activation events, entry points and bundled native binaries. It SHALL refuse the bump when the new manifest adds an extension pack member or an extension dependency, unless the maintainer accepts the addition explicitly. It SHALL record the accepted facts in the lock.

#### Scenario: A new version adds a dependency
- **GIVEN** a pinned extension whose recorded manifest has no extension dependencies
- **WHEN** a maintainer bumps the pin to a version whose manifest declares one
- **THEN** vsp refuses the bump, names the added dependency, and leaves the lock unchanged.

#### Scenario: A maintainer accepts a reviewed addition
- **GIVEN** the same bump run with the explicit acceptance option
- **WHEN** the bump completes
- **THEN** the lock records the new dependency and the report lists it as accepted.

### Requirement: Signature status is recorded

For each pinned extension, vsp SHALL verify the registry signature when the registry publishes one and a verifier is available, and SHALL record the result in the lock as verified, failed or unverified. A failed signature SHALL refuse the pin. An unverified signature SHALL be reported by `vsp doctor`.

#### Scenario: Signature check fails
- **WHEN** a downloaded package fails signature verification during a pin bump
- **THEN** vsp refuses the pin with a safety failure.

#### Scenario: No verifier is available
- **GIVEN** a pin recorded as signature-unverified
- **WHEN** the user runs `vsp doctor`
- **THEN** the lockfile findings list the extension as signature-unverified.

### Requirement: Update cooldown expectation

The Default-profile check SHALL expect `extensions.autoUpdateDelay` to be at least `24` hours. `vsp doctor` SHALL list installed extensions from publishers that VS Code exempts from the delay, and SHALL report when the installed version of such an extension differs from the lock.

#### Scenario: Delay is below the expectation
- **GIVEN** a Default profile with `extensions.autoUpdateDelay` set to `2`
- **WHEN** the user runs `vsp doctor --strict`
- **THEN** the Default-profile check fails and states the expected minimum.

#### Scenario: An exempt publisher's extension changed
- **GIVEN** an installed extension from an exempt publisher whose version differs from the lock
- **WHEN** the user runs `vsp doctor`
- **THEN** the report names the extension, both versions and the exemption.

### Requirement: Allow-list fragment generation

`vsp dev dist` SHALL write an `extensions.allowed` fragment derived from the publisher allowlist and the lock, with exact versions for publishers outside the core set. vsp SHALL NOT write that setting into any user or workspace settings file. The documentation SHALL state that the setting may not cover VSIX installs.

#### Scenario: Distribution build
- **WHEN** a maintainer runs `vsp dev dist`
- **THEN** the output directory contains the fragment and two runs produce identical bytes.

### Requirement: Version-scoped compromise records

The catalog SHALL support compromise records that apply to listed versions of an extension. Compromised-extension removal SHALL uninstall an extension when its identifier is compromised outright or when its installed version is listed, and SHALL leave other versions installed. Every compromise record SHALL cite the primary advisory it was confirmed against.

#### Scenario: Only one release was compromised
- **GIVEN** a record listing one compromised version of an extension
- **WHEN** a profile with a different version installed is synced
- **THEN** the extension stays installed and no finding is raised.

#### Scenario: The compromised release is installed
- **GIVEN** the same record and a profile with the listed version installed
- **WHEN** the profile is synced
- **THEN** the extension is uninstalled before settings are written or extensions installed.

#### Scenario: A record has no advisory
- **WHEN** a compromise record lacks an advisory reference
- **THEN** `vsp dev validate` fails and names the record.

### Requirement: Agent extensions are pinned by exact identifier

Packs SHALL reference agent extensions only by the publisher's exact identifier, and the catalog SHALL block identifiers confirmed to impersonate them.

#### Scenario: An impersonating extension is installed
- **GIVEN** a profile with an extension whose identifier the catalog records as an impersonation
- **WHEN** the user runs `vsp doctor`
- **THEN** the security findings name the extension and the identifier it imitates.

### Requirement: Registry metadata audit

`vsp dev audit` SHALL read, for every catalog extension, the install count, last release date, licence, verified-publisher status and availability on each registry, and SHALL write them to a report. It SHALL exit with the incomplete-observation code when a registry cannot be reached, and SHALL never run as part of sync.

#### Scenario: A registry is unreachable
- **WHEN** a maintainer runs `vsp dev audit` without network access
- **THEN** the command exits `7` and the report marks every unread field as unobserved.

### Requirement: Activation audit

`vsp dev audit` SHALL list catalog extensions whose locked manifest activates on every startup.

#### Scenario: An extension activates on startup
- **GIVEN** a locked extension whose manifest declares the `*` activation event
- **WHEN** a maintainer runs `vsp dev audit`
- **THEN** the report lists the extension under startup activation.

### Requirement: Extensions superseded by built-in features

The catalog SHALL record extensions made redundant by a built-in feature of the baseline VS Code, with the feature and the version that introduced it. Packs SHALL NOT include such an extension, and profile plans SHALL list an installed one as unwanted.

#### Scenario: A PDF viewer extension is installed
- **GIVEN** a catalog record marking a PDF viewer extension as superseded by the built-in preview
- **WHEN** the user runs `vsp diff` for a profile that has it installed
- **THEN** the plan lists the extension as unwanted and names the built-in feature.

### Requirement: One TOML language server

Shipped presets SHALL install exactly one TOML language extension. After the replacement validation passes, that extension SHALL be `tombi-toml.tombi`, the TOML formatter mapping SHALL point to it, and `tamasfe.even-better-toml` SHALL be listed as unwanted.

#### Scenario: Profile still has the previous TOML extension
- **GIVEN** a profile synced before the replacement, with `tamasfe.even-better-toml` installed
- **WHEN** the user runs `vsp diff` for that profile after the replacement
- **THEN** the plan installs `tombi-toml.tombi` and lists `tamasfe.even-better-toml` as unwanted.

#### Scenario: Replacement validation fails
- **GIVEN** a recorded validation showing a blocking regression
- **WHEN** a maintainer reviews the catalog
- **THEN** `tamasfe.even-better-toml` remains the TOML extension and the record states the regression.

### Requirement: Preset admission requires a vetting record

An extension SHALL enter a shipped pack only with a vetting record that states its publisher, licence, maintenance status, registry availability and any known incident. Extensions without a record SHALL stay out of shipped packs.

#### Scenario: A pack adds an unvetted extension
- **WHEN** a pack references an extension that has no vetting record
- **THEN** `vsp dev validate` fails and names the extension.

### Requirement: Registry preference

When the same identifier is available from more than one registry, vsp SHALL pin from the Visual Studio Marketplace unless the other registry's namespace is verified for that publisher.

#### Scenario: Identifier exists on both registries
- **GIVEN** an identifier published on both registries with an unverified namespace on the second
- **WHEN** a maintainer creates a pin
- **THEN** the lock records the Marketplace source.
