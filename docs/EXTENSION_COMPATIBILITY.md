# VS Code Extension Compatibility Guide

This guide explains how to detect and handle incompatible VS Code extensions across `vsp` presets and extension lists using `vsp dev compat`.

> **CLI integration**: `vsp dev compat` queries the VS Code Marketplace API directly against your local VS Code version (or an explicit `--vscode-version`) and exits `0` when all extensions are compatible, `1` on incompatibilities or missing extensions, `2` on missing profile/file targets, and `7` when Marketplace verification is unavailable.

## Quick Start

### Check All Presets

```bash
vsp dev compat --all
```

### Check a Specific Preset

```bash
vsp dev compat github-workflows
```

### Check Multiple Presets

```bash
vsp dev compat java-gradle astro
```

## Understanding Extension Compatibility

VS Code extensions specify which VS Code versions they support using the `engines.vscode` field in their `package.json`. For example:

- `^1.95.0` - Requires VS Code 1.95.0 or higher
- `>=1.90.0` - Requires VS Code 1.90.0 or higher
- `*` - Works with any VS Code version

### Common Compatibility Issues

1. **Extension too new**: Extension requires a newer VS Code version than you have installed
2. **Extension abandoned**: Extension hasn't been updated in years and may not work with modern VS Code
3. **Breaking changes**: VS Code API changes that make old extensions incompatible

## Using the Compatibility Checker

### Command Options

```text
Usage: vsp dev compat [options] [profile...]
Options:
  --all                      Audit all canonical presets in presets.jsonc
  --extensions-file <path>   Audit extension IDs from a file (newline-separated or JSON array)
  --vscode-version <ver>     Override detected local VS Code version (e.g. 1.151.0)
  --json                     Emit structured JSON report on stdout
  -h, --help                 Show help
```

### Examples

#### 1. Check a Single Preset

```bash
vsp dev compat github-workflows
```

**Output:**
```text
VS Code version: 1.151.0 | total=29 compatible=29 incompatible=0 not_found=0
```

#### 2. Check All Presets with an Explicit VS Code Version

```bash
vsp dev compat --all --vscode-version 1.151.0
```

Queries Marketplace engine metadata without requiring extensions to be installed locally.

#### 3. JSON Output for Automation

```bash
vsp dev compat --json github-workflows | jq '.summary'
```

**Output:**
```json
{
  "total": 29,
  "compatible": 29,
  "incompatible": 0,
  "not_found": 0
}
```

#### 4. Find Incompatible Extensions

```bash
vsp dev compat --json --all | \
  jq '.extensions[] | select(.status == "incompatible")'
```

#### 5. Audit an Extensions File with an Explicit VS Code Version

```bash
vsp dev compat \
  --extensions-file ./extensions.txt \
  --vscode-version 1.151.0 \
  --json
```

## Manual Compatibility Checking

### Method 1: Using VS Code CLI

Check if an extension can be installed:

```bash
code --install-extension github.copilot-chat
```

If incompatible, you'll see an error message.

### Method 2: Check Marketplace Website

1. Visit the [VS Code Marketplace](https://marketplace.visualstudio.com/)
2. Search for the extension
3. Check the "More Info" section for:
   - Last updated date
   - Required VS Code version
   - Download statistics

### Method 3: Check Extension Manifest

For installed extensions, check the `package.json`:

```bash
cat ~/.vscode/extensions/github.copilot-chat-*/package.json | jq '.engines.vscode'
```

## Handling Incompatible Extensions

### Option 1: Update VS Code

```bash
# Check current version
code --version

# Update via website or package manager
# macOS (Homebrew):
brew upgrade visual-studio-code
```

### Option 2: Find Alternatives

Search for alternative extensions that provide similar functionality:

```bash
# Example: Alternative code formatters
code --search "formatter"
```

### Option 3: Update the Pack Definition

Edit the owning pack under `packs/*.jsonc` and `catalog/extensions.jsonc`, then verify with:

```bash
vsp --catalog . dev validate
vsp --catalog . dev golden --check
```

### Option 4: Wait for Update

Check the extension's repository for:
- Open issues about compatibility
- Planned updates
- Community forks with fixes

## Automated Compatibility Checks

### Add to CI/CD Pipeline

```yaml
# .github/workflows/check-extensions.yml
name: Check Extension Compatibility

on: [push, pull_request]

jobs:
  compatibility:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v6

      - name: Check Extension Compatibility
        run: vsp dev compat --all --vscode-version 1.151.0 --json
```

## Live Marketplace Queries

`vsp dev compat` queries the VS Code Marketplace API directly in batches of up to 40 extensions. In headless or CI environments without a local `code` CLI, pass `--vscode-version <ver>` to specify the target VS Code version explicitly:

```bash
vsp dev compat --all --vscode-version 1.151.0 --json
```

## Troubleshooting

### Issue: "Extension not found in Marketplace"

**Cause:** Extension may have been:
- Removed from Marketplace
- Renamed
- Made private

**Solution:**
1. Check if extension is deprecated
2. Search for replacement
3. Update `catalog/extensions.jsonc` and the owning pack under `packs/`

### Issue: Network Timeout or Rate Limiting

**Cause:** Network issues or Marketplace API rate limiting (returns exit `7`, incomplete observation).

**Solution:**
```bash
# Audit a single preset to narrow down failures
vsp dev compat --vscode-version 1.151.0 rust
```
