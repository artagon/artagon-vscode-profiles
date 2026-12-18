#!/usr/bin/env node
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { extname, join, resolve } from 'node:path';

const CODE_EXTENSIONS = new Set(['.ts', '.tsx', '.js', '.jsx', '.mjs', '.cjs', '.html']);
const SKIP_DIRS = new Set(['node_modules', '.git', 'dist', 'out', 'target']);

function parseArgs(argv) {
  const targets = [];
  let json = false;
  for (const arg of argv) {
    if (arg === '--json') {
      json = true;
    } else if (arg === '-h' || arg === '--help') {
      console.log('Usage: check_webview_csp.mjs [--json] <file-or-dir> [...]');
      process.exit(0);
    } else if (arg.startsWith('-')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      targets.push(arg);
    }
  }
  if (targets.length === 0) {
    targets.push('.');
  }
  return { targets, json };
}

function collectFiles(targetPath, out) {
  const full = resolve(targetPath);
  const st = statSync(full);
  if (st.isFile()) {
    if (CODE_EXTENSIONS.has(extname(full))) {
      out.push(full);
    }
    return;
  }
  if (st.isDirectory()) {
    for (const entry of readdirSync(full, { withFileTypes: true })) {
      if (SKIP_DIRS.has(entry.name)) continue;
      collectFiles(join(full, entry.name), out);
    }
  }
}

function checkFile(filePath) {
  const content = readFileSync(filePath, 'utf8');
  const errors = [];

  const createsWebview =
    /createWebviewPanel\s*\(/.test(content) ||
    /registerWebviewViewProvider\s*\(/.test(content);

  if (createsWebview && !/localResourceRoots\s*:/.test(content)) {
    errors.push(
      `${filePath}: creates a webview without restricting localResourceRoots.`
    );
  }

  const assignsHtml = /\.html\s*=/.test(content);
  const isHtmlDoc = extname(filePath) === '.html' && /<html|<head|<body|<script/i.test(content);
  const hasCsp = /http-equiv\s*=\s*["']Content-Security-Policy["']/i.test(content);

  if ((assignsHtml || isHtmlDoc) && !hasCsp) {
    errors.push(
      `${filePath}: webview HTML is missing a Content-Security-Policy meta tag.`
    );
  }

  const remoteScriptMatch = /<script\b[^>]*\bsrc\s*=\s*["'](?:https?:)?\/\/[^"']+["']/i.exec(
    content
  );
  if (remoteScriptMatch) {
    errors.push(
      `${filePath}: webview HTML loads a remote script (${remoteScriptMatch[0]}).`
    );
  }

  const cspContentRegex = /http-equiv\s*=\s*["']Content-Security-Policy["'][^>]*content\s*=\s*["'`]([^"'`]+)["'`]/gi;
  let match;
  while ((match = cspContentRegex.exec(content)) !== null) {
    const policy = match[1];
    if (/script-src[^;]*'unsafe-inline'/i.test(policy)) {
      errors.push(`${filePath}: webview CSP script-src must not allow 'unsafe-inline'.`);
    }
    if (/script-src[^;]*'unsafe-eval'/i.test(policy)) {
      errors.push(`${filePath}: webview CSP script-src must not allow 'unsafe-eval'.`);
    }
    if (/script-src[^;]*(?:https?:\/\/|https:|http:)/i.test(policy)) {
      errors.push(`${filePath}: webview CSP script-src must not allow remote HTTP(S) origins.`);
    }
  }

  return errors;
}

try {
  const { targets, json } = parseArgs(process.argv.slice(2));
  const files = [];
  for (const t of targets) {
    collectFiles(t, files);
  }
  const errors = files.flatMap(checkFile);

  if (json) {
    console.log(JSON.stringify({ checkedFiles: files.length, ok: errors.length === 0, errors }, null, 2));
  } else if (errors.length > 0) {
    console.error(`check_webview_csp: found ${errors.length} violation(s):`);
    for (const err of errors) {
      console.error(`  - ${err}`);
    }
  } else {
    console.log(`check_webview_csp: ${files.length} file(s) OK`);
  }

  process.exit(errors.length === 0 ? 0 : 1);
} catch (err) {
  console.error(`check_webview_csp error: ${err.message}`);
  process.exit(2);
}
