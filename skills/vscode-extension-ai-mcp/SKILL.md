---
name: vscode-extension-ai-mcp
description: Use when building VS Code 2025-2026 AI and Agent extensions using Chat Participants, vscode.lm Language Model API, Language Model Tools (languageModelTools / vscode.lm.registerTool), MCP Server Definition Providers (mcpServerDefinitionProviders / vscode.lm.registerMcpServerDefinitionProvider), or contributes.chatSkills. Do not use for general manifest/activation setup (vscode-extension-core), Webviews/TreeViews (vscode-extension-ui), LSP providers (vscode-extension-language), VSIX publishing (vscode-extension-ship), or standalone agent customization files (.prompt.md, .instructions.md, SKILL.md).
license: MIT
metadata:
  owner: artagon
  version: "1.0.0"
  verified: "2026-12-18"
  vscode_baseline: "1.151"
---

# VS Code AI & MCP Extension APIs

This skill covers 2025–2026 VS Code AI, Language Model, MCP, and Skill contribution APIs. Verified against VS Code `1.151` AI Extensibility documentation.

## Choose the AI extension primitive

| Capability | Contribution / API | Typical `engines.vscode` |
| --- | --- | --- |
| `@participant` in Chat view | `contributes.chatParticipants` + `vscode.chat.createChatParticipant` | `^1.90.0` |
| Call host LLMs from extension code | `vscode.lm.selectChatModels` + `model.sendRequest` | `^1.90.0` |
| Expose a tool to Copilot/agent mode | `contributes.languageModelTools` + `vscode.lm.registerTool` | `^1.95.0` |
| Provide dynamic MCP servers | `contributes.mcpServerDefinitionProviders` + `vscode.lm.registerMcpServerDefinitionProvider` | `^1.99.0` |
| Bundle Agent Skills in a VSIX | `contributes.chatSkills` | `^1.109.0` |

Read [references/ai-mcp-apis.md](references/ai-mcp-apis.md) for manifest schemas, `prepareInvocation` confirmation patterns, and MCP server definition examples.

## Key implementation rules

1. **Language Model Tools (`vscode.lm.registerTool`):**
   - Declare every tool in `contributes.languageModelTools` with `name`, `displayName`, `modelDescription`, and a strict JSON Schema `inputSchema` (`type: "object"`).
   - Implement `prepareInvocation` on tools with side effects so VS Code prompts the user for confirmation before execution.
   - Return `vscode.LanguageModelToolResult` with `LanguageModelTextPart` (or structured parts); never throw raw unhandled exceptions.
2. **MCP Server Definition Providers:**
   - Declare the provider in `contributes.mcpServerDefinitionProviders` (`id`, `label`).
   - Return `vscode.McpStdioServerDefinition` or `vscode.McpHttpServerDefinition` from `provideMcpServerDefinitions`.
   - Never hardcode API keys or tokens in server `env` or `headers`; use `vscode.SecretStorage` or `resolveMcpServerDefinition` interactive prompts.
3. **Contributing Agent Skills (`contributes.chatSkills`):**
   - Point each entry's `path` to a relative skill directory or `SKILL.md` inside the extension (for example, `./skills/vscode-extension-core/SKILL.md`).
   - Never use `..` path traversal or ship repository-contributor-only skills in a general extension VSIX.
4. **Telemetry & consent (`vscode.lm`):**
   - Handle `vscode.LanguageModelError` (blocked, no permissions, quota) gracefully and never bypass user consent dialogs for model access.

## Manifest check script

Run the zero-dependency ESM AI/MCP manifest checker before packaging:

```bash
node skills/vscode-extension-ai-mcp/scripts/check_ai_mcp_manifest.mjs path/to/package.json
```

## Guardrails

- Never hardcode secrets, PATs, or bearer tokens in MCP server definitions or tool defaults.
- Never ship `enabledApiProposals` in a public Marketplace or Open VSX build.
- Never expose destructive tools without a `prepareInvocation` confirmation message.
