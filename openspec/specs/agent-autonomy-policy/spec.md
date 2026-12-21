# agent-autonomy-policy Specification

## Purpose

Define which agent settings vsp refuses at every layer, which safe defaults the AI packs carry, and how vsp reports autonomy settings that a workspace file sets on its own.

## Requirements

### Requirement: Tool auto-approval is denied

vsp SHALL reject, in packs, presets, user overrides and imported bundles: any `chat.tools.*autoApprov*` key, including `chat.tools.global.autoApprove` and the legacy `chat.tools.autoApprove`, except as allowed by the sensitive-path review requirement; `chat.tools.terminal.ignoreDefaultAutoApproveRules` set to `true`; and `chat.editing.autoAcceptDelay` greater than `0`.

#### Scenario: A user override auto-approves a terminal command
- **GIVEN** a user config that sets `chat.tools.terminal.autoApprove` with an entry for `cargo`
- **WHEN** the user runs `vsp sync` for a profile
- **THEN** vsp refuses with an autonomy policy failure that names the key, and writes nothing.

#### Scenario: Edits are accepted on a timer
- **WHEN** a pack sets `chat.editing.autoAcceptDelay` to `5`
- **THEN** `vsp dev validate` fails with an autonomy policy failure.

### Requirement: Unattended session modes are denied

vsp SHALL reject `chat.defaultConfiguration` whose `approvals` is `"allowAll"` or whose `mode` is `"autopilot"`, and SHALL reject `chat.autopilot.advanced.enabled` set to `true`.

#### Scenario: A bundle sets an autopilot default
- **GIVEN** a `.code-profile` bundle whose settings contain `chat.defaultConfiguration` with `"mode": "autopilot"`
- **WHEN** the user imports it with `vsp sync --from`
- **THEN** vsp refuses the bundle and names the key and the denied field.

### Requirement: Sandbox escape and credential exposure are denied

vsp SHALL reject `chat.agent.sandbox.allowUnsandboxedCommands`, `chat.agentHost.browserUse.enabled` and `chat.agentHost.devContainer.credentialForwarding.enabled` when set to `true`, and SHALL reject any non-empty `github.copilot.chat.additionalReadAccessPaths`.

#### Scenario: A user override enables browser use
- **GIVEN** a user config that sets `chat.agentHost.browserUse.enabled` to `true`
- **WHEN** the user runs `vsp sync` for a profile
- **THEN** vsp refuses with an autonomy policy failure that names the key, and writes nothing.

#### Scenario: Extra read paths are granted
- **WHEN** a pack sets `github.copilot.chat.additionalReadAccessPaths` to a non-empty list
- **THEN** `vsp dev validate` fails with an autonomy policy failure.

### Requirement: Unvetted agent extension points are denied

vsp SHALL reject `chat.plugins.enabled` set to `true`, any non-empty `chat.plugins.marketplaces` or `chat.plugins.paths`, `chat.mcp.autostart` set to any value other than `"never"`, and `chat.agentHost.mcpSkills.enabled` set to `true`.

#### Scenario: A pack enables agent plugins
- **WHEN** a pack sets `chat.plugins.enabled` to `true`
- **THEN** `vsp dev validate` fails with an autonomy policy failure that names the key.

### Requirement: Sensitive-path review exception

vsp SHALL accept `chat.tools.edits.autoApprove` only when its value is an object in which every value is the JSON boolean `false`. It SHALL reject the key when any value is `true`, a string, a number, an array or a nested object.

#### Scenario: Map forces review of sensitive paths
- **WHEN** a pack sets `chat.tools.edits.autoApprove` to `{ "**/.env*": false, "**/.vscode/**": false }`
- **THEN** validation accepts the key.

#### Scenario: Map approves one path
- **WHEN** a pack sets `chat.tools.edits.autoApprove` to `{ "**/.env*": false, "**/docs/**": true }`
- **THEN** validation fails with an autonomy policy failure.

#### Scenario: String boolean is used
- **WHEN** a user override sets `chat.tools.edits.autoApprove` to `{ "**/.env*": "false" }`
- **THEN** validation fails with an autonomy policy failure.

### Requirement: Built-in floor cannot be weakened

The denials for global auto-approval, `chat.agent.sandbox.allowUnsandboxedCommands`, `chat.agentHost.browserUse.enabled` and `chat.agentHost.devContainer.credentialForwarding.enabled` SHALL apply even when vsp loads a catalog that omits them.

#### Scenario: A custom catalog drops a deny rule
- **GIVEN** a catalog loaded with `--catalog` whose policy has no autonomy rules
- **WHEN** a pack in that catalog sets `chat.agent.sandbox.allowUnsandboxedCommands` to `true`
- **THEN** `vsp dev validate` fails with an autonomy policy failure.

### Requirement: Manual approvals by default

Each AI pack SHALL set, in the profile layer, `chat.defaultConfiguration` to `{ "mode": "interactive", "approvals": "manual" }` and `chat.tools.edits.autoApprove` to a `false`-only map covering `**/.env*`, `**/Cargo.lock`, `**/.github/workflows/**` and `**/.vscode/**`.

#### Scenario: A synced AI profile asks before acting
- **WHEN** the user syncs a profile built from an AI preset
- **THEN** the profile settings contain both keys with the listed values.

### Requirement: Sandbox on by default

Each AI pack SHALL set, in the profile layer, `chat.agent.sandbox.enabled` to `"on"`, and SHALL set `chat.agent.sandbox.allowUnsandboxedCommands`, `chat.agent.sandbox.fileSystem.allowDevToolAccess`, `chat.agent.sandbox.credentials.authenticategit` and `chat.agent.sandbox.credentials.authenticategh` to `false`.

#### Scenario: A synced AI profile starts sandboxed
- **WHEN** the user syncs a profile built from an AI preset
- **THEN** the profile settings contain every key listed above with the listed value.

#### Scenario: Host cannot provide the sandbox
- **GIVEN** a profile that sets `chat.agent.sandbox.enabled` to `"on"` on a host where the agent sandbox is unavailable
- **WHEN** the user runs `vsp doctor`
- **THEN** the report states that the configured sandbox is not available on this host.

### Requirement: Sandbox network closed by default

Each AI pack SHALL set, in the profile layer, `chat.agent.sandbox.network.allowNetwork` to `false` with an allow-list of `crates.io`, `static.crates.io`, `index.crates.io` and `github.com`, and `chat.agent.sandbox.network.allowLocalNetwork` to `false`.

#### Scenario: A user widens the allow-list
- **GIVEN** a user config that adds a host to the sandbox allow-list
- **WHEN** the user runs `vsp diff` for an AI profile
- **THEN** the plan shows the added host as a user override and `allowNetwork` stays `false`.

### Requirement: External tool sources off by default

Each AI pack SHALL set, in the profile layer, `chat.mcp.discovery.enabled` to `false`, and SHALL set `chat.agentHost.mcpSkills.enabled` to `false` when the settings inventory declares that key.

#### Scenario: Inventory does not declare the skills-over-MCP key
- **GIVEN** an inventory that does not declare `chat.agentHost.mcpSkills.enabled`
- **WHEN** a maintainer runs `vsp dev validate`
- **THEN** the AI packs do not set that key and validation passes.

### Requirement: Agent settings stay out of workspace files

vsp SHALL NOT write any `chat.*` or agent-extension setting into a workspace `.vscode/settings.json`, with or without an AI pack selected.

#### Scenario: Workspace sync with an AI preset
- **WHEN** the user runs `vsp sync --workspace` with a preset that includes an AI pack
- **THEN** the workspace settings file contains no `chat.*` key.

### Requirement: Workspace autonomy audit

`vsp doctor` and `vsp detect --explain` SHALL report denied autonomy settings found in a workspace's own `.vscode/settings.json`, because workspace values override the profile. The report SHALL NOT modify the file.

#### Scenario: A repository ships an auto-approve rule
- **GIVEN** a workspace whose `.vscode/settings.json` sets `chat.tools.terminal.autoApprove` with a `true` entry
- **WHEN** the user runs `vsp detect --explain` on that workspace
- **THEN** the output lists the key as an autonomy finding and the file is unchanged.

### Requirement: Shared presets exclude cost-bearing and experimental agent features

Packs and presets shipped with vsp SHALL NOT enable `chat.copilot.securityReview.secretDetection.enabled` or `chat.copilot.modelRouter.enabled`, SHALL NOT set `chat.defaultModel` to a model-router value, and SHALL NOT set `sessions.keepAwakeWhileWorking` to `"always"`. A user override MAY set them.

#### Scenario: A shipped pack enables the model router
- **WHEN** a shipped pack sets `chat.copilot.modelRouter.enabled` to `true`
- **THEN** `vsp dev validate` fails and names the pack and the key.

### Requirement: AI-off composition disables built-in AI features

When a profile is composed with AI turned off, the profile settings SHALL set `chat.disableAIFeatures` to `true`.

#### Scenario: Profile synced with AI off
- **WHEN** the user syncs a profile with `--ai off`
- **THEN** the profile settings contain `chat.disableAIFeatures` set to `true` and no AI pack extension is installed by the sync.
