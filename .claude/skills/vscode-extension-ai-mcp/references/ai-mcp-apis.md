# VS Code AI & MCP Extension APIs Reference

Verified against VS Code `1.151` AI Extensibility documentation (`https://code.visualstudio.com/api/extension-guides/ai/tools`, `.../mcp`, `.../chat`).

## Language Model Tool manifest & registration

```json
"contributes": {
  "languageModelTools": [
    {
      "name": "myext_inspectTarget",
      "displayName": "Inspect Build Target",
      "modelDescription": "Reads build metadata for a Cargo or Node target without modifying files.",
      "canBeReferencedInPrompt": true,
      "inputSchema": {
        "type": "object",
        "properties": {
          "target": { "type": "string", "description": "Target name" }
        },
        "required": ["target"]
      }
    }
  ]
}
```

## MCP Server Definition Provider

```ts
context.subscriptions.push(
  vscode.lm.registerMcpServerDefinitionProvider('myext.mcpProvider', {
    onDidChangeMcpServerDefinitions: emitter.event,
    provideMcpServerDefinitions: async () => [
      new vscode.McpStdioServerDefinition(
        'local-tool-server',
        'node',
        [vscode.Uri.joinPath(context.extensionUri, 'dist', 'mcp.js').fsPath]
      ),
    ],
  })
);
```

## Contributing Agent Skills (`contributes.chatSkills`)

```json
"contributes": {
  "chatSkills": [
    { "path": "./skills/vscode-extension-core/SKILL.md" }
  ]
}
```
