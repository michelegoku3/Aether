#!/usr/bin/env node
/**
 * Cross-file copy-paste / duplicate-block detector for AetherDesk (TS/Rust) and AetherDLL (C++).
 *
 * Uses a zero-dependency lexical tokenizer (comments and import/use/#include lines removed)
 * and a rolling-hash sliding window (`MIN_TOKENS = 90`, `MIN_LINES = 15`), merging
 * contiguous matches into maximal duplicate pairs `(fileA:startA-endA, fileB:startB-endB)`.
 * Existing pairs are ratcheted in `Tools/duplicates-budget.json`; any new duplicate block
 * fails the gate immediately.
 *
 * Usage:
 *   node Tools/check_duplicates.mjs [--scope=all|desk|dll] [--root=<dir>] [--budget=<file>]
 *   node Tools/check_duplicates.mjs --print-budget [--scope=all|desk|dll]
 *   node Tools/check_duplicates.mjs --selftest
 */

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const defaultRoot = resolve(scriptDir, '..');

const DEFAULT_MIN_TOKENS = 90;
const DEFAULT_MIN_LINES = 15;
const SKIP_DIRS = new Set(['node_modules', 'target', 'out', 'dist', 'build', '.git', '.vs', '_deps']);
const CPP_TARGETS = ['AetherCore', 'AetherPayload', 'AetherXInput'];

function toPosix(root, absPath) {
  return relative(root, absPath).split(sep).join('/');
}

function walkFiles(dir, out = []) {
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (SKIP_DIRS.has(entry.name)) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) walkFiles(full, out);
    else out.push(full);
  }
  return out;
}

function rustProdSlice(raw) {
  const match = /^#\[cfg\(test\)\]/m.exec(raw);
  return match ? raw.slice(0, match.index) : raw;
}

function tokenize(src, lang) {
  const tokens = [];
  let line = 1;
  let i = 0;
  const n = src.length;

  const isLineStartImport = (pos) => {
    const lineEnd = src.indexOf('\n', pos);
    const slice = src.slice(pos, lineEnd === -1 ? n : lineEnd);
    if (lang === 'ts') return /^\s*(?:import|export\s+(?:type\s+)?\{[^}]*\}\s+from)\b/.test(slice);
    if (lang === 'rust') return /^\s*(?:pub(?:\([^)]*\))?\s+)?use\b/.test(slice);
    if (lang === 'cpp') return /^\s*#\s*(?:include|pragma)\b/.test(slice);
    return false;
  };

  let atLineStart = true;
  while (i < n) {
    const c = src[i];
    const c2 = src[i + 1];

    if (c === '\n') {
      line += 1;
      i += 1;
      atLineStart = true;
      continue;
    }
    if (/\s/.test(c)) {
      i += 1;
      continue;
    }
    if (c === '/' && c2 === '/') {
      while (i < n && src[i] !== '\n') i += 1;
      continue;
    }
    if (c === '/' && c2 === '*') {
      i += 2;
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
        if (src[i] === '\n') line += 1;
        i += 1;
      }
      i += 2;
      continue;
    }
    if (atLineStart && isLineStartImport(i)) {
      while (i < n && src[i] !== '\n') i += 1;
      continue;
    }
    atLineStart = false;

    // Raw string literals in Rust
    if (lang === 'rust' && c === 'r' && (c2 === '"' || c2 === '#')) {
      let hashes = 0;
      let j = i + 1;
      while (src[j] === '#') {
        hashes += 1;
        j += 1;
      }
      if (src[j] === '"') {
        const startLine = line;
        const end = `"${'#'.repeat(hashes)}`;
        let raw = src.slice(i, j + 1);
        i = j + 1;
        while (i < n && !src.startsWith(end, i)) {
          if (src[i] === '\n') line += 1;
          raw += src[i];
          i += 1;
        }
        if (i < n) {
          raw += end;
          i += end.length;
        }
        tokens.push({ text: raw, line: startLine });
        continue;
      }
    }

    // Quoted strings / chars / template literals
    if (c === '"' || c === "'" || (lang === 'ts' && c === '`')) {
      if (lang === 'rust' && c === "'" && /^[a-zA-Z_]/.test(src[i + 1] ?? '') && src[i + 2] !== "'") {
        tokens.push({ text: "'", line });
        i += 1;
        continue;
      }
      const quote = c;
      const startLine = line;
      let val = quote;
      i += 1;
      while (i < n && src[i] !== quote) {
        if (src[i] === '\\' && i + 1 < n) {
          if (src[i + 1] === '\n') line += 1;
          val += src[i] + src[i + 1];
          i += 2;
          continue;
        }
        if (src[i] === '\n') line += 1;
        val += src[i];
        i += 1;
      }
      if (i < n) {
        val += quote;
        i += 1;
      }
      tokens.push({ text: val, line: startLine });
      continue;
    }

    // Identifiers and keywords
    if (/[A-Za-z_$]/.test(c)) {
      let j = i + 1;
      while (j < n && /[A-Za-z0-9_$]/.test(src[j])) j += 1;
      tokens.push({ text: src.slice(i, j), line });
      i = j;
      continue;
    }

    // Numbers
    if (/[0-9]/.test(c)) {
      let j = i + 1;
      while (j < n && /[0-9A-Fa-fxXoObB_.']/.test(src[j])) j += 1;
      tokens.push({ text: src.slice(i, j), line });
      i = j;
      continue;
    }

    // Multi-char punctuation / operators
    const three = src.slice(i, i + 3);
    const two = src.slice(i, i + 2);
    if (['===', '!==', '>>=', '<<=', '...', '::='].includes(three)) {
      tokens.push({ text: three, line });
      i += 3;
    } else if (['==', '!=', '<=', '>=', '&&', '||', '=>', '->', '::', '++', '--', '+=', '-=', '*=', '/=', '<<', '>>', '??', '?.'].includes(two)) {
      tokens.push({ text: two, line });
      i += 2;
    } else {
      tokens.push({ text: c, line });
      i += 1;
    }
  }
  return tokens;
}

function hashWindow(tokens, start, len) {
  const h = createHash('sha1');
  for (let k = 0; k < len; k += 1) {
    h.update(tokens[start + k].text);
    h.update('\0');
  }
  return h.digest('hex');
}

function tokensEqual(a, ia, b, ib, len) {
  for (let k = 0; k < len; k += 1) {
    if (a[ia + k].text !== b[ib + k].text) return false;
  }
  return true;
}

function findLanguageDuplicates(files, minTokens, minLines) {
  // Hash every window of size `minTokens`
  const index = new Map();
  for (let fIdx = 0; fIdx < files.length; fIdx += 1) {
    const { tokens } = files[fIdx];
    if (tokens.length < minTokens) continue;
    for (let pos = 0; pos <= tokens.length - minTokens; pos += 1) {
      const h = hashWindow(tokens, pos, minTokens);
      let list = index.get(h);
      if (!list) {
        list = [];
        index.set(h, list);
      }
      list.push({ fIdx, pos });
    }
  }

  // Group matching starting seeds into maximal contiguous regions per file pair.
  const seenStarts = new Set();
  const rawClones = [];

  for (const bucket of index.values()) {
    if (bucket.length < 2) continue;
    if (bucket.length > 20) continue; // skip ultra-repetitive boilerplate tables
    for (let a = 0; a < bucket.length; a += 1) {
      for (let b = a + 1; b < bucket.length; b += 1) {
        const left = bucket[a];
        const right = bucket[b];
        if (left.fIdx === right.fIdx && Math.abs(left.pos - right.pos) < minTokens) continue;
        const fA = files[left.fIdx];
        const fB = files[right.fIdx];
        if (!tokensEqual(fA.tokens, left.pos, fB.tokens, right.pos, minTokens)) continue;

        // Only expand from the maximal left edge to avoid duplicate sub-windows.
        if (left.pos > 0 && right.pos > 0 && fA.tokens[left.pos - 1].text === fB.tokens[right.pos - 1].text) {
          continue;
        }
        const key = `${left.fIdx}:${left.pos}|${right.fIdx}:${right.pos}`;
        if (seenStarts.has(key)) continue;
        seenStarts.add(key);

        let len = minTokens;
        while (
          left.pos + len < fA.tokens.length &&
          right.pos + len < fB.tokens.length &&
          fA.tokens[left.pos + len].text === fB.tokens[right.pos + len].text &&
          !(left.fIdx === right.fIdx && left.pos + len >= right.pos && left.pos <= right.pos + len)
        ) {
          len += 1;
        }

        const startLineA = fA.tokens[left.pos].line;
        const endLineA = fA.tokens[left.pos + len - 1].line;
        const startLineB = fB.tokens[right.pos].line;
        const endLineB = fB.tokens[right.pos + len - 1].line;
        const linesA = endLineA - startLineA + 1;
        const linesB = endLineB - startLineB + 1;
        if (Math.min(linesA, linesB) < minLines) continue;

        const fpHash = createHash('sha1');
        for (let k = 0; k < minTokens; k += 1) {
          fpHash.update(fA.tokens[left.pos + k].text);
          fpHash.update('\0');
        }
        const [first, second] =
          fA.rel < fB.rel || (fA.rel === fB.rel && startLineA <= startLineB)
            ? [
                { rel: fA.rel, start: startLineA, end: endLineA, lines: linesA },
                { rel: fB.rel, start: startLineB, end: endLineB, lines: linesB },
              ]
            : [
                { rel: fB.rel, start: startLineB, end: endLineB, lines: linesB },
                { rel: fA.rel, start: startLineA, end: endLineA, lines: linesA },
              ];
        const fingerprint = `${first.rel}<->${second.rel}:${fpHash.digest('hex').slice(0, 12)}`;
        rawClones.push({ fingerprint, first, second, tokens: len });
      }
    }
  }

  rawClones.sort((x, y) => x.fingerprint.localeCompare(y.fingerprint));
  // Deduplicate identical fingerprints keeping the longest match
  const byFp = new Map();
  for (const c of rawClones) {
    const prev = byFp.get(c.fingerprint);
    if (!prev || c.tokens > prev.tokens) byFp.set(c.fingerprint, c);
  }
  return [...byFp.values()].sort((x, y) => x.fingerprint.localeCompare(y.fingerprint));
}

function collectFiles(root, scope) {
  const groups = { ts: [], rust: [], cpp: [] };
  if (scope === 'all' || scope === 'desk') {
    const tsRoot = join(root, 'AetherDesk', 'src');
    for (const abs of walkFiles(tsRoot)) {
      if (!/\.(ts|tsx)$/.test(abs)) continue;
      const rel = toPosix(root, abs);
      if (/\.test\.(ts|tsx)$/.test(rel) || rel.includes('/src/test/')) continue;
      groups.ts.push({ rel, tokens: tokenize(readFileSync(abs, 'utf8'), 'ts') });
    }
    const rustRoot = join(root, 'AetherDesk', 'src-tauri', 'src');
    for (const abs of walkFiles(rustRoot)) {
      if (!abs.endsWith('.rs')) continue;
      const inner = toPosix(rustRoot, abs);
      if (inner.startsWith('tests/') || inner.endsWith('_tests.rs') || inner === 'tests.rs') continue;
      const rel = toPosix(root, abs);
      groups.rust.push({ rel, tokens: tokenize(rustProdSlice(readFileSync(abs, 'utf8')), 'rust') });
    }
  }
  if (scope === 'all' || scope === 'dll') {
    for (const target of CPP_TARGETS) {
      const dir = join(root, 'AetherDLL', target);
      for (const abs of walkFiles(dir)) {
        if (!/\.(cpp|h|hpp|inl)$/.test(abs)) continue;
        const rel = toPosix(root, abs);
        if (rel.includes('/proto/generated/')) continue;
        groups.cpp.push({ rel, tokens: tokenize(readFileSync(abs, 'utf8'), 'cpp') });
      }
    }
  }
  for (const key of Object.keys(groups)) {
    groups[key].sort((a, b) => a.rel.localeCompare(b.rel));
  }
  return groups;
}

function scanDuplicates(root, scope, budget) {
  const minTokens = budget?.minTokens ?? DEFAULT_MIN_TOKENS;
  const minLines = budget?.minLines ?? DEFAULT_MIN_LINES;
  const groups = collectFiles(root, scope);
  const measured = {
    minTokens,
    minLines,
    maxByLanguage: { ts: 0, rust: 0, cpp: 0 },
    allowedFingerprints: [],
  };
  const problems = [];
  const allowed = new Set(budget?.allowedFingerprints ?? []);
  const langs = scope === 'desk' ? ['ts', 'rust'] : scope === 'dll' ? ['cpp'] : ['ts', 'rust', 'cpp'];

  for (const lang of langs) {
    const clones = findLanguageDuplicates(groups[lang], minTokens, minLines);
    measured.maxByLanguage[lang] = clones.length;
    if (budget && clones.length > (budget.maxByLanguage?.[lang] ?? 0)) {
      problems.push(`[dup:${lang}] clone count ${clones.length} exceeds ratchet budget ${budget.maxByLanguage?.[lang] ?? 0}`);
    }
    for (const c of clones) {
      measured.allowedFingerprints.push(c.fingerprint);
      if (budget && !allowed.has(c.fingerprint)) {
        problems.push(
          `[dup:${lang}] ${c.first.rel}:${c.first.start}-${c.first.end} <-> ${c.second.rel}:${c.second.start}-${c.second.end} (${c.tokens} tokens, ${Math.min(c.first.lines, c.second.lines)} lines) [${c.fingerprint}]`
        );
      }
    }
  }
  measured.allowedFingerprints.sort();
  return { problems, measured };
}

function writeTemp(base, rel, content) {
  const full = join(base, rel);
  mkdirSync(dirname(full), { recursive: true });
  writeFileSync(full, content, 'utf8');
}

function runSelftest() {
  const base = mkdtempSync(join(tmpdir(), 'aether-dup-selftest-'));
  let failures = 0;
  try {
    const emptyBudget = {
      minTokens: DEFAULT_MIN_TOKENS,
      minLines: DEFAULT_MIN_LINES,
      maxByLanguage: { ts: 0, rust: 0, cpp: 0 },
      allowedFingerprints: [],
    };
    writeTemp(base, 'AetherDesk/src/a.ts', 'export function alpha(x: number) { return x + 1; }\n');
    writeTemp(base, 'AetherDesk/src/b.ts', 'export function beta(y: string) { return y.trim(); }\n');
    const clean = scanDuplicates(base, 'all', emptyBudget);
    if (clean.problems.length !== 0) {
      console.error('[dup:selftest] FAIL: clean fixture failed:', clean.problems);
      failures += 1;
    }

    const body = Array.from({ length: 18 }, (_, i) => `  const step_${i} = computeValue(input, ${i + 1}, factor) + offset;`).join('\n');
    const dupFn = `export function duplicated(input: number, factor: number, offset: number): number {\n${body}\n  return step_0 + step_17;\n}\n`;
    writeTemp(base, 'AetherDesk/src/dupA.ts', dupFn);
    writeTemp(base, 'AetherDesk/src/dupB.ts', dupFn);
    const bad = scanDuplicates(base, 'desk', emptyBudget);
    if (!bad.problems.some((p) => p.includes('dupA.ts') && p.includes('dupB.ts'))) {
      console.error('[dup:selftest] FAIL: planted duplicate was not caught:', bad.problems);
      failures += 1;
    }
    if (failures === 0) {
      console.log('[dup:selftest] OK — clean fixture passed and planted duplicate block caught.');
    }
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
  process.exit(failures === 0 ? 0 : 1);
}

const args = process.argv.slice(2);
if (args.includes('--selftest')) {
  runSelftest();
}
const scopeArg = args.find((a) => a.startsWith('--scope='));
const scope = scopeArg ? scopeArg.slice('--scope='.length) : 'all';
if (!['all', 'desk', 'dll'].includes(scope)) {
  console.error(`[dup] Invalid --scope=${scope} (expected all, desk, or dll)`);
  process.exit(2);
}
const rootArg = args.find((a) => a.startsWith('--root='));
const root = rootArg ? resolve(rootArg.slice('--root='.length)) : defaultRoot;
const budgetArg = args.find((a) => a.startsWith('--budget='));
const budgetPath = budgetArg ? resolve(budgetArg.slice('--budget='.length)) : join(root, 'Tools', 'duplicates-budget.json');
const printBudget = args.includes('--print-budget');

const budget = !printBudget && existsSync(budgetPath) ? JSON.parse(readFileSync(budgetPath, 'utf8')) : null;
const { problems, measured } = scanDuplicates(root, scope, budget);

if (printBudget) {
  console.log(JSON.stringify(measured, null, 2));
  process.exit(0);
}

if (problems.length > 0) {
  console.error(`[dup] FAIL (${scope}) — ${problems.length} duplicate issue(s):`);
  for (const p of problems) console.error(`  - ${p}`);
  process.exit(1);
}

console.log(`[dup] OK (${scope}) — duplicate budgets satisfied.`);
