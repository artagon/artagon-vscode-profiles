#!/usr/bin/env node
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

function parseArgs(argv) {
  const opts = {
    manifestPath: 'package.json',
    allowProposed: false,
    json: false,
  };
  const positional = [];
  for (const arg of argv) {
    if (arg === '--allow-proposed') {
      opts.allowProposed = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '-h' || arg === '--help') {
      console.log(
        'Usage: check_ai_mcp_manifest.mjs [--allow-proposed] [--json] [package.json]'
      );
      process.exit(0);
    } else if (arg.startsWith('-')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      positional.push(arg);
    }
  }
  if (positional.length > 0) {
    opts.manifestPath = positional[0];
  }
  return opts;
}

function isSafeRelativeSkillPath(p) {
  if (typeof p !== 'string' || !p.trim()) return false;
  if (p.includes('\0')) return false;
  if (p.startsWith('/') || p.startsWith('\\')) return false;
  if (/^[A-Za-z]:/.test(p)) return false;
  const segments = p.split(/[/\\]/);
  return !segments.some((seg) => seg === '..');
}

function checkManifest(manifest, opts) {
  const errors = [];
  const contributes =
    manifest.contributes && typeof manifest.contributes === 'object'
      ? manifest.contributes
      : {};

  if (
    !opts.allowProposed &&
    Array.isArray(manifest.enabledApiProposals) &&
    manifest.enabledApiProposals.length > 0
  ) {
    errors.push(
      `Manifest declares enabledApiProposals (${manifest.enabledApiProposals.join(', ')}): disallowed for public builds.`
    );
  }

  if (contributes.languageModelTools !== undefined) {
    if (!Array.isArray(contributes.languageModelTools)) {
      errors.push('contributes.languageModelTools must be an array.');
    } else {
      for (const [idx, tool] of contributes.languageModelTools.entries()) {
        const label = tool && tool.name ? tool.name : `[${idx}]`;
        if (!tool || typeof tool.name !== 'string' || !tool.name.trim()) {
          errors.push(`languageModelTools${label}: missing required "name".`);
        }
        if (!tool || typeof tool.displayName !== 'string' || !tool.displayName.trim()) {
          errors.push(`languageModelTools(${label}): missing required "displayName".`);
        }
        if (
          !tool ||
          typeof tool.modelDescription !== 'string' ||
          !tool.modelDescription.trim()
        ) {
          errors.push(
            `languageModelTools(${label}): missing required "modelDescription".`
          );
        }
        if (
          !tool ||
          !tool.inputSchema ||
          typeof tool.inputSchema !== 'object' ||
          tool.inputSchema.type !== 'object'
        ) {
          errors.push(
            `languageModelTools(${label}): "inputSchema" must be an object schema with type "object".`
          );
        }
      }
    }
  }

  if (contributes.chatParticipants !== undefined) {
    if (!Array.isArray(contributes.chatParticipants)) {
      errors.push('contributes.chatParticipants must be an array.');
    } else {
      for (const [idx, part] of contributes.chatParticipants.entries()) {
        const label = part && part.id ? part.id : `[${idx}]`;
        if (!part || typeof part.id !== 'string' || !part.id.trim()) {
          errors.push(`chatParticipants[${idx}]: missing required "id".`);
        }
        if (!part || typeof part.name !== 'string' || !part.name.trim()) {
          errors.push(`chatParticipants(${label}): missing required "name".`);
        }
        if (!part || typeof part.description !== 'string' || !part.description.trim()) {
          errors.push(`chatParticipants(${label}): missing required "description".`);
        }
      }
    }
  }

  if (contributes.mcpServerDefinitionProviders !== undefined) {
    if (!Array.isArray(contributes.mcpServerDefinitionProviders)) {
      errors.push('contributes.mcpServerDefinitionProviders must be an array.');
    } else {
      for (const [idx, prov] of contributes.mcpServerDefinitionProviders.entries()) {
        const label = prov && prov.id ? prov.id : `[${idx}]`;
        if (!prov || typeof prov.id !== 'string' || !prov.id.trim()) {
          errors.push(`mcpServerDefinitionProviders[${idx}]: missing required "id".`);
        }
        if (!prov || typeof prov.label !== 'string' || !prov.label.trim()) {
          errors.push(`mcpServerDefinitionProviders(${label}): missing required "label".`);
        }
      }
    }
  }

  if (contributes.chatSkills !== undefined) {
    if (!Array.isArray(contributes.chatSkills)) {
      errors.push('contributes.chatSkills must be an array.');
    } else {
      for (const [idx, skill] of contributes.chatSkills.entries()) {
        const p = skill && skill.path;
        if (typeof p !== 'string' || !p.trim()) {
          errors.push(`chatSkills[${idx}]: missing required "path".`);
        } else if (!isSafeRelativeSkillPath(p)) {
          errors.push(
            `chatSkills[${idx}] ("${p}"): path must be extension-relative without "..", leading "/" or "\\", drive prefixes, or NUL bytes.`
          );
        }
      }
    }
  }

  return errors;
}

try {
  const opts = parseArgs(process.argv.slice(2));
  const fullPath = resolve(opts.manifestPath);
  const manifest = JSON.parse(readFileSync(fullPath, 'utf8'));
  const errors = checkManifest(manifest, opts);

  if (opts.json) {
    console.log(JSON.stringify({ file: fullPath, ok: errors.length === 0, errors }, null, 2));
  } else if (errors.length > 0) {
    console.error(`check_ai_mcp_manifest: ${fullPath} failed with ${errors.length} error(s):`);
    for (const err of errors) {
      console.error(`  - ${err}`);
    }
  } else {
    console.log(`check_ai_mcp_manifest: ${fullPath} OK`);
  }

  process.exit(errors.length === 0 ? 0 : 1);
} catch (err) {
  console.error(`check_ai_mcp_manifest error: ${err.message}`);
  process.exit(2);
}
