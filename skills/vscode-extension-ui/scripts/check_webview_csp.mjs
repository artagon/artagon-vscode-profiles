#!/usr/bin/env node
import { lstatSync, readdirSync, readFileSync } from 'node:fs';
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
  const st = lstatSync(full);
  if (st.isSymbolicLink()) {
    return;
  }
  if (st.isFile()) {
    if (CODE_EXTENSIONS.has(extname(full))) {
      out.push(full);
    }
    return;
  }
  if (st.isDirectory()) {
    for (const entry of readdirSync(full, { withFileTypes: true })) {
      if (entry.isSymbolicLink() || SKIP_DIRS.has(entry.name)) continue;
      collectFiles(join(full, entry.name), out);
    }
  }
}

function extractAttr(tag, attrName) {
  const re = new RegExp(
    `\\b${attrName}\\s*=\\s*(?:"([^"]*)"|'([^']*)'|\`([^\`]*)\`)`,
    'i'
  );
  const m = re.exec(tag);
  return m ? (m[1] ?? m[2] ?? m[3] ?? '') : null;
}

function parseDirectives(policy) {
  const directives = new Map();
  for (const rawPart of policy.split(';')) {
    const trimmed = rawPart.trim();
    if (!trimmed) continue;
    const tokens = trimmed.split(/\s+/);
    const name = tokens[0].toLowerCase();
    directives.set(name, tokens.slice(1));
  }
  return directives;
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

  const cspPolicies = [];
  const metaRegex = /<meta\b[^>]*>/gi;
  let metaMatch;
  while ((metaMatch = metaRegex.exec(content)) !== null) {
    const tag = metaMatch[0];
    const httpEquiv = extractAttr(tag, 'http-equiv');
    if (httpEquiv && httpEquiv.trim().toLowerCase() === 'content-security-policy') {
      const cspContent = extractAttr(tag, 'content');
      if (cspContent !== null) {
        cspPolicies.push(cspContent);
      }
    }
  }

  if ((assignsHtml || isHtmlDoc) && cspPolicies.length === 0) {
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

  for (const policy of cspPolicies) {
    const directives = parseDirectives(policy);
    const effectiveName = directives.has('script-src') ? 'script-src' : 'default-src';
    const sources = directives.get(effectiveName);

    if (!sources || sources.length === 0) {
      errors.push(
        `${filePath}: webview CSP must define script-src or default-src.`
      );
      continue;
    }

    for (const src of sources) {
      const lower = src.toLowerCase();
      if (lower === "'unsafe-inline'") {
        errors.push(`${filePath}: webview CSP ${effectiveName} must not allow 'unsafe-inline'.`);
      } else if (lower === "'unsafe-eval'") {
        errors.push(`${filePath}: webview CSP ${effectiveName} must not allow 'unsafe-eval'.`);
      } else if (lower === '*') {
        errors.push(`${filePath}: webview CSP ${effectiveName} must not allow wildcard '*'.`);
      } else if (lower === 'data:' || lower.startsWith('data:')) {
        errors.push(`${filePath}: webview CSP ${effectiveName} must not allow data: scripts.`);
      } else if (
        lower === 'http:' ||
        lower === 'https:' ||
        lower.startsWith('http://') ||
        lower.startsWith('https://')
      ) {
        errors.push(`${filePath}: webview CSP ${effectiveName} must not allow remote HTTP(S) origins.`);
      }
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
