#!/usr/bin/env node
import { lstatSync, readdirSync, readFileSync } from 'node:fs';
import { basename, join, relative, resolve } from 'node:path';

const SECRET_PATTERNS = [
  /^\.env$/i,
  /^\.env\.(?!example$|template$|sample$).+/i,
  /\.(?:pem|key|p12|pfx|jks|keystore)$/i,
  /^(?:id_rsa|id_dsa|id_ecdsa|id_ed25519)(?:\.pub)?$/i,
  /^\.(?:npmrc|pypirc|netrc|dockercfg)$/i,
  /(?:^|\/|\\)[^/\\]*(?:credentials|secret|secrets|token|auth)[^/\\]*\.(?:json|ya?ml|txt|toml|ini|conf)$/i,
];

function parseArgs(argv) {
  const opts = {
    current: null,
    previous: null,
    dir: null,
    json: false,
  };
  const positional = [];
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--current' || arg === '--previous' || arg === '--dir') {
      if (i + 1 >= argv.length || argv[i + 1].startsWith('--')) {
        throw new Error(`${arg} requires a value`);
      }
      opts[arg.slice(2)] = argv[++i];
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '-h' || arg === '--help') {
      console.log(
        'Usage: check_vsix_contents.mjs [--current <listing.txt> | --dir <unpacked-dir>] [--previous <prev-listing.txt>] [--json]'
      );
      process.exit(0);
    } else if (arg.startsWith('-')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      positional.push(arg);
    }
  }
  if (!opts.current && !opts.dir && positional.length > 0) {
    opts.current = positional[0];
  }
  if (!opts.current && !opts.dir) {
    throw new Error('Provide --current <listing.txt>, --dir <dir>, or a positional listing file.');
  }
  return opts;
}

function readListing(filePath) {
  const raw = readFileSync(resolve(filePath), 'utf8');
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith('#'))
    .map((line) => line.replace(/^\.\//, ''))
    .sort();
}

function walkDir(rootDir) {
  const root = resolve(rootDir);
  const rootStat = lstatSync(root);
  if (rootStat.isSymbolicLink() || !rootStat.isDirectory()) {
    throw new Error(`Not a non-symlink directory: ${root}`);
  }
  const files = [];
  function visit(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = join(dir, entry.name);
      if (entry.isSymbolicLink()) {
        throw new Error(`Symlink not allowed inside VSIX directory: ${full}`);
      }
      if (entry.isDirectory()) {
        visit(full);
      } else {
        files.push(relative(root, full).replace(/\\/g, '/'));
      }
    }
  }
  visit(root);
  return files.sort();
}

function isSecretFile(relPath) {
  const base = basename(relPath);
  return SECRET_PATTERNS.some((re) => re.test(base) || re.test(relPath));
}

try {
  const opts = parseArgs(process.argv.slice(2));
  const currentFiles = opts.dir ? walkDir(opts.dir) : readListing(opts.current);
  const previousFiles = opts.previous ? readListing(opts.previous) : null;

  const secretHits = currentFiles.filter(isSecretFile);
  let added = [];
  let removed = [];
  if (previousFiles) {
    const prevSet = new Set(previousFiles);
    const currSet = new Set(currentFiles);
    added = currentFiles.filter((f) => !prevSet.has(f));
    removed = previousFiles.filter((f) => !currSet.has(f));
  }

  const ok = secretHits.length === 0;
  if (opts.json) {
    console.log(
      JSON.stringify(
        { ok, totalFiles: currentFiles.length, secretHits, added, removed },
        null,
        2
      )
    );
  } else {
    if (previousFiles) {
      console.log(`check_vsix_contents: ${added.length} added, ${removed.length} removed.`);
      for (const f of added) console.log(`  + ${f}`);
      for (const f of removed) console.log(`  - ${f}`);
    }
    if (!ok) {
      console.error(`check_vsix_contents: found ${secretHits.length} secret-matching file(s):`);
      for (const f of secretHits) console.error(`  ! ${f}`);
    } else {
      console.log(`check_vsix_contents: ${currentFiles.length} file(s) OK`);
    }
  }

  process.exit(ok ? 0 : 1);
} catch (err) {
  console.error(`check_vsix_contents error: ${err.message}`);
  process.exit(2);
}
