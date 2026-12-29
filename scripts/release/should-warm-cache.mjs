#!/usr/bin/env node
// Decides whether Warm Release Cache needs to run for a push to main.
// Exits 0 when release dependencies or build setup changed (cache should warm),
// and exits 1 when only source code or workspace version bumps changed.
//
//   node scripts/release/should-warm-cache.mjs --base <sha> --head <sha>
import { execFileSync } from 'node:child_process';
import { pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';

export const WORKSPACE_CRATES = [
  'tokvane-collectors',
  'tokvane-core',
  'tokvane-desktop',
  'tokvane-ffi',
];

const workspaceVersionRe = /(\[workspace\.package\][^[]*?\nversion\s*=\s*")([^"]+)(")/;

export function normalizeWorkspaceCargoToml(text) {
  return text.replace(workspaceVersionRe, '$1<workspace>$3');
}

export function normalizeCargoLock(text) {
  let out = text;
  for (const name of WORKSPACE_CRATES) {
    const re = new RegExp(`(\\[\\[package\\]\\]\\r?\\nname = "${name}"\\r?\\nversion = ")([^"]+)(")`, 'g');
    out = out.replace(re, '$1<workspace>$3');
  }
  return out;
}

export function shouldWarmFromChanges({ changedFiles, readAt }) {
  for (const file of changedFiles) {
    if (
      file.startsWith('.github/actions/setup-desktop-build/') ||
      file === 'rust-toolchain' ||
      file === 'rust-toolchain.toml'
    ) {
      return { shouldWarm: true, reason: `${file} changed` };
    }
    if (file === 'Cargo.toml') {
      const base = readAt('base', file);
      const head = readAt('head', file);
      if (base == null || head == null || normalizeWorkspaceCargoToml(base) !== normalizeWorkspaceCargoToml(head)) {
        return { shouldWarm: true, reason: 'Cargo.toml changed beyond workspace version' };
      }
      continue;
    }
    if (file === 'Cargo.lock') {
      const base = readAt('base', file);
      const head = readAt('head', file);
      if (base == null || head == null || normalizeCargoLock(base) !== normalizeCargoLock(head)) {
        return { shouldWarm: true, reason: 'Cargo.lock external dependencies changed' };
      }
      continue;
    }
    if (file.endsWith('/Cargo.toml')) {
      return { shouldWarm: true, reason: `${file} changed` };
    }
  }
  return { shouldWarm: false, reason: 'no external Rust dependency or build setup changes' };
}

function gitShow(rev, file) {
  try {
    return execFileSync('git', ['show', `${rev}:${file}`], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      maxBuffer: 16 * 1024 * 1024,
    });
  } catch {
    return null;
  }
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { values } = parseArgs({
    options: {
      base: { type: 'string' },
      head: { type: 'string', default: 'HEAD' },
    },
  });
  if (!values.base) {
    console.error('Usage: node scripts/release/should-warm-cache.mjs --base <sha> [--head <sha>]');
    process.exit(2);
  }
  let changedFiles;
  try {
    const raw = execFileSync('git', ['diff', '--name-only', values.base, values.head], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    changedFiles = raw.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  } catch (err) {
    console.log(`Could not diff ${values.base}..${values.head} (${err.message}); warming conservatively.`);
    process.exit(0);
  }
  const result = shouldWarmFromChanges({
    changedFiles,
    readAt: (which, file) => gitShow(which === 'base' ? values.base : values.head, file),
  });
  console.log(`should-warm=${result.shouldWarm}: ${result.reason}`);
  process.exit(result.shouldWarm ? 0 : 1);
}
