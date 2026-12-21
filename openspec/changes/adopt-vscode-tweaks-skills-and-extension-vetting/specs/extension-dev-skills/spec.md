# Extension Development Skills Delta

## Purpose

Define the agent skill suite for building VS Code extensions: what each skill covers, the checks its scripts perform, the guardrails it enforces and how its quality is measured.

## ADDED Requirements

### Requirement: Suite composition

The repository SHALL provide four skills: `vscode-extension-core`, `vscode-extension-ui`, `vscode-extension-language` and `vscode-extension-ship`. Together they SHALL cover extension manifests, user interface, language features, and testing and publishing, and no topic SHALL be owned by two skills.

#### Scenario: An agent is asked to add a tree view
- **GIVEN** an agent with the suite installed
- **WHEN** the user asks it to add a sidebar tree view to an extension
- **THEN** the `vscode-extension-ui` skill is selected.

#### Scenario: An agent is asked about activation events
- **WHEN** the user asks why an extension activates on every startup
- **THEN** the `vscode-extension-core` skill is selected, which owns the manifest, contribution points, activation, configuration scopes, commands, menus, when-clauses, bundling and Workspace Trust.

#### Scenario: An agent is asked to consume another extension's symbols
- **WHEN** the user asks how to read document symbols provided by rust-analyzer
- **THEN** the `vscode-extension-language` skill is selected, and its Rust appendix covers Cargo metadata and symbol queries.

#### Scenario: An agent is asked to prepare a release
- **WHEN** the user asks to test and package an extension
- **THEN** the `vscode-extension-ship` skill is selected, which owns testing, packaging, registry publishing and packaging skills inside an extension.

### Requirement: Skill structure

Each skill SHALL have a `SKILL.md` of at most 500 lines whose frontmatter name equals its directory name, with detail moved to reference files that the skill loads on demand. Reference files SHALL cite the official documentation and state the VS Code version they were checked against.

#### Scenario: A skill file grows past the limit
- **WHEN** a `SKILL.md` exceeds 500 lines
- **THEN** the skill check fails and names the file.

#### Scenario: Frontmatter name differs from the directory
- **WHEN** a skill's frontmatter name does not equal its directory name
- **THEN** the skill check fails, because VS Code would not load the skill.

### Requirement: Manifest lint script

`vscode-extension-core` SHALL include a script that fails on a manifest that activates on every startup, declares a setting without a scope, declares a command without a title or category, adds an extension pack member or extension dependency, or targets an engine version older than an API it uses.

#### Scenario: Manifest activates on every startup
- **WHEN** the script runs on a manifest whose activation events include `*`
- **THEN** it exits non-zero and names the activation event.

### Requirement: Webview policy script

`vscode-extension-ui` SHALL include a script that fails when a webview is created without a content security policy, with remote scripts, or without restricted local resource roots.

#### Scenario: Webview has no content security policy
- **WHEN** the script runs on an extension whose webview HTML has no content security policy
- **THEN** it exits non-zero and names the file.

### Requirement: Package content check

`vscode-extension-ship` SHALL include a check that compares the files in a packaged extension with the previous release and reports added files, and fails on files that match secret patterns.

#### Scenario: A credentials file would be packaged
- **WHEN** the check runs on a package listing that includes a `.env` file
- **THEN** it exits non-zero and names the file.

### Requirement: Guardrails

The skills SHALL instruct the agent never to publish an extension without an explicit request, never to add an extension dependency or pack member without asking, never to send telemetry without honouring the user's telemetry setting, and never to use proposed APIs in a build intended for a public registry.

#### Scenario: Agent is asked to "get it out there"
- **GIVEN** an ambiguous request that does not name publishing
- **WHEN** the agent follows the `vscode-extension-ship` skill
- **THEN** it packages the extension locally and asks before publishing.

### Requirement: Trigger precision

The skills SHALL NOT be selected for tasks about agent customization files such as instructions, prompts, agent definitions or skill authoring.

#### Scenario: User asks for a prompt file
- **WHEN** the user asks the agent to write a `.prompt.md` file
- **THEN** none of the four skills is selected.

### Requirement: Evaluation set

The suite SHALL ship with at least 20 evaluation prompts, each with deterministic checks on the produced project, and with negative prompts that test trigger precision. Results SHALL be recorded for each revision of a skill.

#### Scenario: A skill revision regresses
- **GIVEN** recorded results for the previous revision
- **WHEN** a revised skill fails a check the previous revision passed
- **THEN** the evaluation run reports the regression by prompt and check.

### Requirement: Mirror parity

Agent-specific copies of the skills SHALL be generated from one canonical tree, and a check SHALL fail when a copy differs from it.

#### Scenario: A mirror is edited by hand
- **WHEN** a file under an agent-specific skills directory differs from the canonical tree
- **THEN** the parity check fails and names the file.

### Requirement: Extension-contributed loading is verified locally

The suite SHALL be loadable from an extension through the skills contribution point. This SHALL be verified with a locally built package that is not published to any registry.

#### Scenario: Local package is installed
- **WHEN** the locally built package is installed in the baseline VS Code
- **THEN** the four skills appear in the agent's skill list.
