# Extension Development Skills Delta

## Purpose

Define the agent skill suite for building VS Code extensions: what each skill covers, the checks its scripts perform, the guardrails it enforces and how its quality is measured.

## ADDED Requirements

### Requirement: Suite composition

The repository SHALL provide seven canonical skills under `skills/` with non-overlapping ownership: five extension skills (`vscode-extension-core`, `vscode-extension-ui`, `vscode-extension-language`, `vscode-extension-ship` with testing, and `vscode-extension-ai-mcp`) in a local 5-skill `chatSkills` VSIX, plus two contributor skills outside the VSIX (trimmed `5eeed49` `vscode-config` with a `vsp` coverage map, and `vsp-profile-authoring`).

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

#### Scenario: An agent is asked to contribute an MCP server or chat tool
- **WHEN** the user asks how to register a Language Model Tool or MCP server definition provider in an extension
- **THEN** the `vscode-extension-ai-mcp` skill is selected.

#### Scenario: A contributor asks to author a vsp pack or validate VS Code config
- **WHEN** a repository contributor asks how to add a pack or validate settings in this repository
- **THEN** `vsp-profile-authoring` or the trimmed recovered `vscode-config` skill (pointing to `vsp dev validate` and `vsp diff`) is selected, and neither is packaged in the `chatSkills` VSIX.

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

The five extension-development skills SHALL NOT be selected for tasks about agent customization files such as instructions, prompts, agent definitions or skill authoring.

#### Scenario: User asks for a prompt file
- **WHEN** the user asks the agent to write a `.prompt.md` file
- **THEN** none of the five extension-development skills is selected.

### Requirement: Evaluation set

The suite SHALL ship with at least 20 evaluation prompts, each with deterministic checks on the produced project, and with negative prompts that test trigger precision. Results SHALL be recorded for each revision of a skill.

#### Scenario: A skill revision regresses
- **GIVEN** recorded results for the previous revision
- **WHEN** a revised skill fails a check the previous revision passed
- **THEN** the evaluation run reports the regression by prompt and check.

### Requirement: Mirror parity

Agent-specific copies of the seven owned skills SHALL be generated from the canonical `skills/` tree via `scripts/sync-skills.sh`. By default it SHALL target `.agents/skills/` and `.claude/skills/` (with configurable `--roots`), strictly managing ONLY the seven owned skill names and never modifying or deleting unrelated skills such as `openspec-*`. `scripts/sync-skills.sh --check` SHALL fail when any managed copy differs from `skills/`.

#### Scenario: A mirror is edited by hand
- **WHEN** a file under a managed mirror directory differs from the canonical tree
- **THEN** `scripts/sync-skills.sh --check` fails and names the file.

#### Scenario: Unrelated skills exist in target roots
- **WHEN** `.agents/skills/openspec-explore` or another non-owned skill exists alongside the seven owned skills
- **THEN** `scripts/sync-skills.sh` and `scripts/sync-skills.sh --check` leave it untouched.

### Requirement: Extension-contributed loading is verified locally

The five extension-development skills SHALL be loadable from an extension through the `chatSkills` contribution point in a local 5-skill VSIX (excluding the two repo-contributor skills). This SHALL be verified with a locally built package that is not published to any registry.

#### Scenario: Local package is installed
- **WHEN** the locally built 5-skill package is installed in the baseline VS Code
- **THEN** the five extension-development skills appear in the agent's skill list, and the two repo-contributor skills are absent from the package.
