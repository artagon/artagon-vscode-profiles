#!/usr/bin/env node
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const CONTRIBUTION_MIN_ENGINES = {
  chatParticipants: '1.90.0',
  languageModelTools: '1.95.0',
  mcpServerDefinitionProviders: '1.99.0',
  chatSkills: '1.109.0',
};

function parseArgs(argv) {
  const opts = {
    manifestPath: 'package.json',
    allowDependencies: false,
    allowProposed: false,
    minEngine: null,
    json: false,
  };
  const positional = [];
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--allow-dependencies') {
      opts.allowDependencies = true;
    } else if (arg === '--allow-proposed') {
      opts.allowProposed = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--min-engine') {
      i += 1;
      if (i >= argv.length) {
        throw new Error('--min-engine requires a semver argument');
      }
      opts.minEngine = argv[i];
    } else if (arg === '-h' || arg === '--help') {
      console.log(
        'Usage: lint_manifest.mjs [--allow-dependencies] [--allow-proposed] [--min-engine X.Y.Z] [--json] [package.json]'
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

function parseSemver(raw) {
  if (typeof raw !== 'string') return null;
  const cleaned = raw.trim().replace(/^[~^>=<\s]+/, '');
  const match = /^(\d+)\.(\d+)\.(\d+)/.exec(cleaned);
  if (!match) return null;
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

function cmpSemver(a, b) {
  for (let i = 0; i < 3; i += 1) {
    if (a[i] !== b[i]) return a[i] - b[i];
  }
  return 0;
}

function lintManifest(manifest, opts) {
  const errors = [];

  const activationEvents = Array.isArray(manifest.activationEvents)
    ? manifest.activationEvents
    : [];
  for (const event of activationEvents) {
    if (event === '*' || event === 'onStartupFinished') {
      errors.push(
        `Disallowed startup activationEvent "${event}": use narrow lazy activation events.`
      );
    }
  }

  const contributes =
    manifest.contributes && typeof manifest.contributes === 'object'
      ? manifest.contributes
      : {};

  const configs = Array.isArray(contributes.configuration)
    ? contributes.configuration
    : contributes.configuration && typeof contributes.configuration === 'object'
      ? [contributes.configuration]
      : [];
  for (const cfg of configs) {
    const props =
      cfg && cfg.properties && typeof cfg.properties === 'object'
        ? cfg.properties
        : {};
    for (const [key, schema] of Object.entries(props)) {
      if (!schema || typeof schema.scope !== 'string' || schema.scope.trim() === '') {
        errors.push(`Configuration setting "${key}" is missing required "scope".`);
      }
    }
  }

  const commands = Array.isArray(contributes.commands)
    ? contributes.commands
    : [];
  for (const cmd of commands) {
    const id = cmd && cmd.command ? cmd.command : '<unknown>';
    if (!cmd || typeof cmd.title !== 'string' || cmd.title.trim() === '') {
      errors.push(`Command "${id}" is missing required "title".`);
    }
    if (!cmd || typeof cmd.category !== 'string' || cmd.category.trim() === '') {
      errors.push(`Command "${id}" is missing required "category".`);
    }
  }

  if (!opts.allowDependencies) {
    if (Array.isArray(manifest.extensionPack) && manifest.extensionPack.length > 0) {
      errors.push(
        `Manifest declares extensionPack (${manifest.extensionPack.join(', ')}): requires explicit user approval.`
      );
    }
    if (
      Array.isArray(manifest.extensionDependencies) &&
      manifest.extensionDependencies.length > 0
    ) {
      errors.push(
        `Manifest declares extensionDependencies (${manifest.extensionDependencies.join(', ')}): requires explicit user approval.`
      );
    }
  }

  if (!opts.allowProposed && Array.isArray(manifest.enabledApiProposals) && manifest.enabledApiProposals.length > 0) {
    errors.push(
      `Manifest declares enabledApiProposals (${manifest.enabledApiProposals.join(', ')}): disallowed for public registry builds.`
    );
  }

  const engineStr = manifest.engines && manifest.engines.vscode;
  const engineVer = parseSemver(engineStr);
  if (!engineVer) {
    errors.push(`Manifest engines.vscode ("${engineStr ?? ''}") is missing or unparseable.`);
  } else {
    for (const [contribKey, minStr] of Object.entries(CONTRIBUTION_MIN_ENGINES)) {
      if (contributes[contribKey] !== undefined) {
        const minVer = parseSemver(minStr);
        if (cmpSemver(engineVer, minVer) < 0) {
          errors.push(
            `engines.vscode "${engineStr}" is older than minimum ${minStr} required by contributes.${contribKey}.`
          );
        }
      }
    }
    if (opts.minEngine) {
      const reqVer = parseSemver(opts.minEngine);
      if (!reqVer) {
        errors.push(`Invalid --min-engine value "${opts.minEngine}".`);
      } else if (cmpSemver(engineVer, reqVer) < 0) {
        errors.push(
          `engines.vscode "${engineStr}" is older than required minimum ${opts.minEngine}.`
        );
      }
    }
  }

  return errors;
}

try {
  const opts = parseArgs(process.argv.slice(2));
  const fullPath = resolve(opts.manifestPath);
  const raw = readFileSync(fullPath, 'utf8');
  const manifest = JSON.parse(raw);
  const errors = lintManifest(manifest, opts);

  if (opts.json) {
    console.log(JSON.stringify({ file: fullPath, ok: errors.length === 0, errors }, null, 2));
  } else if (errors.length > 0) {
    console.error(`lint_manifest: ${fullPath} failed with ${errors.length} error(s):`);
    for (const err of errors) {
      console.error(`  - ${err}`);
    }
  } else {
    console.log(`lint_manifest: ${fullPath} OK`);
  }

  process.exit(errors.length === 0 ? 0 : 1);
} catch (err) {
  console.error(`lint_manifest error: ${err.message}`);
  process.exit(2);
}
