#!/usr/bin/env node
/**
 * Architectural & anti-regression guard for AetherDesk (TS/Rust/CSS) and AetherDLL (C++).
 *
 * Enforces structural rules and ratchet budgets that single-file linters cannot see:
 * file-size ceilings, C++ per-function line ceilings, layering boundaries, dependency
 * cycles, C++ file-scope mutable globals outside AetherCoreState, CSS partial wiring
 * and `!important` ratchet, and Aether-specific anti-regression patterns.
 *
 * Usage:
 *   node Tools/check_architecture.mjs [--scope=all|desk|dll] [--root=<dir>] [--budget=<file>]
 *   node Tools/check_architecture.mjs --print-budget [--scope=all|desk|dll]
 *   node Tools/check_architecture.mjs --selftest
 */

import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, posix, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const defaultRoot = resolve(scriptDir, '..');

const DEFAULT_LIMITS = {
  rust: 650,
  rustCommand: 450,
  ts: 500,
  css: 650,
  styleEntry: 30,
  cpp: 600,
  cppFunction: 180,
};

const SKIP_DIRS = new Set(['node_modules', 'target', 'out', 'dist', 'build', '.git', '.vs', '_deps']);
const DIRWATCH_FORBIDDEN = /^(hooks|network|family|credentials|security|inject|diagnostics)\//;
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

function stripCommentsAndStrings(src, lang) {
  let out = '';
  let i = 0;
  const n = src.length;
  while (i < n) {
    const c = src[i];
    const c2 = src[i + 1];
    if (c === '/' && c2 === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' ';
        i += 1;
      }
      continue;
    }
    if (c === '/' && c2 === '*') {
      out += '  ';
      i += 2;
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
        out += src[i] === '\n' ? '\n' : ' ';
        i += 1;
      }
      if (i < n) {
        out += '  ';
        i += 2;
      }
      continue;
    }
    if (lang === 'rust' && c === 'r' && (c2 === '"' || c2 === '#')) {
      let hashes = 0;
      let j = i + 1;
      while (src[j] === '#') {
        hashes += 1;
        j += 1;
      }
      if (src[j] === '"') {
        out += ' '.repeat(j - i + 1);
        i = j + 1;
        const end = `"${'#'.repeat(hashes)}`;
        while (i < n && !src.startsWith(end, i)) {
          out += src[i] === '\n' ? '\n' : ' ';
          i += 1;
        }
        if (i < n) {
          out += ' '.repeat(end.length);
          i += end.length;
        }
        continue;
      }
    }
    if (c === '"' || (lang !== 'css' && c === "'") || (lang === 'ts' && c === '`')) {
      if (lang === 'rust' && c === "'" && /^[a-zA-Z_]/.test(src[i + 1] ?? '') && src[i + 2] !== "'") {
        out += c;
        i += 1;
        continue;
      }
      if (lang === 'cpp' && c === "'" && /^[0-9]/.test(src[i - 1] ?? '') && /^[0-9]/.test(src[i + 1] ?? '')) {
        out += c;
        i += 1;
        continue;
      }
      const quote = c;
      out += ' ';
      i += 1;
      while (i < n && src[i] !== quote) {
        if (src[i] === '\\' && i + 1 < n) {
          out += src[i + 1] === '\n' ? ' \n' : '  ';
          i += 2;
          continue;
        }
        out += src[i] === '\n' ? '\n' : ' ';
        i += 1;
      }
      if (i < n) {
        out += ' ';
        i += 1;
      }
      continue;
    }
    out += c;
    i += 1;
  }
  return out;
}

function stripCommentsOnly(src) {
  let out = '';
  let i = 0;
  const n = src.length;
  while (i < n) {
    if (src[i] === '/' && src[i + 1] === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' ';
        i += 1;
      }
      continue;
    }
    if (src[i] === '/' && src[i + 1] === '*') {
      out += '  ';
      i += 2;
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
        out += src[i] === '\n' ? '\n' : ' ';
        i += 1;
      }
      if (i < n) {
        out += '  ';
        i += 2;
      }
      continue;
    }
    out += src[i];
    i += 1;
  }
  return out;
}

function countLines(text) {
  if (!text) return 0;
  return text.split(/\r?\n/).length;
}

function rustProdSlice(raw) {
  const match = /^#\[cfg\(test\)\]/m.exec(raw);
  return match ? raw.slice(0, match.index) : raw;
}

function tarjanScc(adj) {
  let idx = 0;
  const stack = [];
  const onStack = new Set();
  const index = new Map();
  const low = new Map();
  const sccs = [];

  function strongConnect(v) {
    index.set(v, idx);
    low.set(v, idx);
    idx += 1;
    stack.push(v);
    onStack.add(v);
    for (const w of adj.get(v) ?? []) {
      if (!index.has(w)) {
        strongConnect(w);
        low.set(v, Math.min(low.get(v), low.get(w)));
      } else if (onStack.has(w)) {
        low.set(v, Math.min(low.get(v), index.get(w)));
      }
    }
    if (low.get(v) === index.get(v)) {
      const comp = [];
      let w;
      do {
        w = stack.pop();
        onStack.delete(w);
        comp.push(w);
      } while (w !== v);
      if (comp.length >= 2) sccs.push(comp.sort());
    }
  }

  for (const v of [...adj.keys()].sort()) {
    if (!index.has(v)) strongConnect(v);
  }
  return sccs.map((c) => c.join(',')).sort();
}

function extractCppFunctionsAndGlobals(cleanSrc, { scanFunctions, scanGlobals }) {
  const functions = [];
  const globals = [];
  const stack = []; // 'namespace' | 'type' | 'func' | 'other'
  let statement = '';
  let stmtStartLine = 1;
  let line = 1;
  let activeFn = null;

  const isInFunc = () => stack.includes('func');
  const isInType = () => stack.includes('type');
  const isPreprocessorLine = (text) => /^\s*#/.test(text);

  function flushGlobal(rawStmt) {
    if (!scanGlobals || isInFunc() || isInType()) return;
    const stmt = rawStmt.replace(/\s+/g, ' ').trim();
    if (!stmt || isPreprocessorLine(stmt)) return;
    if (/^(?:extern|using|typedef|friend|static_assert|return|template|namespace|class|struct|enum)\b/.test(stmt)) {
      return;
    }
    const lhs = stmt.split('=')[0].trim();
    if (/\bconsteval\b|\bconstexpr\b/.test(lhs)) return;
    if (/\bconst\b/.test(lhs) && !/\bmutable\b/.test(lhs)) {
      // Allow `const T*`? No, check trailing qualifiers / direct const binding.
      if (!/\*\s*g_[A-Za-z0-9_]+/.test(lhs)) return;
    }
    if (/^(?:const\s+)?[A-Za-z_:]/.test(lhs) && /\bg_[A-Za-z0-9_]+\s*(\[[^\]]*\])?\s*(\{[^}]*\})?$/.test(lhs)) {
      const m = /\b(g_[A-Za-z0-9_]+)\s*(?:\[[^\]]*\])?\s*(?:\{[^}]*\})?$/.exec(lhs);
      if (!m) return;
      // Exclude function declarations returning a value whose name happens to start with g_
      if (/\([^)]*\)\s*$/.test(lhs.replace(/\{[^}]*\}\s*$/, '').trim())) return;
      // Exclude statements starting with assignment or call
      if (/^(?:g_[A-Za-z0-9_]+)\b/.test(lhs)) return;
      globals.push(m[1]);
    }
  }

  for (let i = 0; i < cleanSrc.length; i += 1) {
    const ch = cleanSrc[i];
    if (ch === '\n') {
      line += 1;
      if (isPreprocessorLine(statement)) {
        statement = '';
        stmtStartLine = line;
      } else {
        statement += ' ';
      }
      continue;
    }
    if (ch === ';') {
      flushGlobal(statement);
      statement = '';
      stmtStartLine = line;
      continue;
    }
    if (ch === '{') {
      const header = statement.replace(/\s+/g, ' ').trim();
      const inFunc = isInFunc();
      const inType = isInType();
      let kind = 'other';
      if (!inFunc && !inType) {
        if (/^(?:inline\s+)?namespace\b/.test(header)) {
          kind = 'namespace';
        } else if (/\b(?:class|struct|enum|union)\b/.test(header) && !header.includes('(')) {
          kind = 'type';
        } else if (header.includes('(') && header.includes(')') && !/\b(?:if|for|while|switch|catch)\s*\(/.test(header)) {
          kind = 'func';
          if (scanFunctions) {
            const beforeParen = header.slice(0, header.lastIndexOf('(')).replace(/^\s*template\s*<[^>]*>\s*/, '');
            // Walk back across nested parameter lists (e.g., function pointer params)
            let depth = 0;
            let openIdx = -1;
            for (let k = header.length - 1; k >= 0; k -= 1) {
              if (header[k] === ')') depth += 1;
              else if (header[k] === '(') {
                depth -= 1;
                if (depth === 0) {
                  openIdx = k;
                  break;
                }
              }
            }
            const prefix = openIdx > 0 ? header.slice(0, openIdx).trim() : beforeParen.trim();
            const nm = /([A-Za-z_~][A-Za-z0-9_:]*)$/.exec(prefix);
            const name = nm ? nm[1] : '<anonymous>';
            activeFn = { name, startLine: stmtStartLine, braceDepth: stack.length + 1 };
          }
        }
      }
      stack.push(kind);
      if (kind !== 'func') {
        flushGlobal(statement);
      }
      statement = '';
      stmtStartLine = line;
      continue;
    }
    if (ch === '}') {
      const popped = stack.pop();
      if (popped === 'func' && activeFn && stack.length + 1 === activeFn.braceDepth) {
        functions.push({ name: activeFn.name, startLine: activeFn.startLine, lines: line - activeFn.startLine + 1 });
        activeFn = null;
      }
      statement = '';
      stmtStartLine = line;
      continue;
    }
    if (!statement.trim()) stmtStartLine = line;
    statement += ch;
  }
  return { functions, globals };
}

function scanRepo(root, scope, budget) {
  const defaults = { ...DEFAULT_LIMITS, ...(budget?.defaults ?? {}) };
  const problems = [];
  const measured = {
    defaults,
    fileLineBudgets: {},
    cppFunctionLineBudgets: {},
    allowedCommandImports: [],
    allowedRustModuleCycles: [],
    allowedCppUtilsHooksIncludes: [],
    allowedCppSubsystemCycles: [],
    allowedCppGlobals: [],
    allowedRawCreateNoWindowFiles: [],
    allowedAsyncBlockingDialogs: [],
    maxUncommentedAllows: 0,
    maxCssImportant: 0,
  };

  const checkDesk = scope === 'all' || scope === 'desk';
  const checkDll = scope === 'all' || scope === 'dll';

  // --- Desk (Rust, TypeScript, CSS) -----------------------------------------
  if (checkDesk) {
    const rustRoot = join(root, 'AetherDesk', 'src-tauri', 'src');
    const rustFiles = walkFiles(rustRoot).filter((f) => f.endsWith('.rs'));
    const rustAdj = new Map();
    let uncommentedAllows = 0;

    for (const abs of rustFiles) {
      const rel = toPosix(root, abs);
      const inner = toPosix(rustRoot, abs);
      const isTest = inner.startsWith('tests/') || inner.endsWith('_tests.rs') || inner === 'tests.rs';
      if (isTest) continue;

      const raw = readFileSync(abs, 'utf8');
      const prod = rustProdSlice(raw);
      const clean = stripCommentsAndStrings(prod, 'rust');
      const prodLines = countLines(prod);

      const isCmd = inner.startsWith('commands/');
      const limit = isCmd ? defaults.rustCommand : defaults.rust;
      if (prodLines > limit) {
        measured.fileLineBudgets[rel] = prodLines;
        const max = budget?.fileLineBudgets?.[rel];
        if (max === undefined) {
          problems.push(`[file-size] ${rel}: ${prodLines} prod lines exceeds default limit ${limit}`);
        } else if (prodLines > max) {
          problems.push(`[file-size] ${rel}: ${prodLines} prod lines exceeds ratchet budget ${max}`);
        }
      }

      if (inner !== 'main.rs') {
        const mod = inner.includes('/') ? inner.split('/')[0] : inner.replace(/\.rs$/, '');
        if (!rustAdj.has(mod)) rustAdj.set(mod, new Set());
        for (const m of clean.matchAll(/\bcrate::([a-z_][a-z0-9_]*)\b/g)) {
          if (m[1] !== mod && m[1] !== 'tests') rustAdj.get(mod).add(m[1]);
        }
      }

      if (!isCmd && inner !== 'main.rs' && /\bcrate::commands\b/.test(clean)) {
        measured.allowedCommandImports.push(rel);
        if (!(budget?.allowedCommandImports ?? []).includes(rel)) {
          problems.push(`[layer] ${rel}: domain module must not import crate::commands`);
        }
      }

      if (inner !== 'steam/loginusers.rs' && /\b76_?561_?197_?960_?265_?728(?![0-9_])/.test(clean)) {
        problems.push(`[pattern] ${rel}: duplicate SteamID64 base constant (use steam::loginusers::STEAM_ID64_INDIVIDUAL_BASE)`);
      }

      if (inner !== 'util/process.rs' && /\b0x0800_?0000(?![0-9a-fA-F_])/i.test(clean)) {
        measured.allowedRawCreateNoWindowFiles.push(rel);
        if (!(budget?.allowedRawCreateNoWindowFiles ?? []).includes(rel)) {
          problems.push(`[pattern] ${rel}: duplicate CREATE_NO_WINDOW literal (use util::process::CREATE_NO_WINDOW)`);
        }
      }

      // Check blocking_pick_ / blocking_save_ directly inside async fn without spawn_blocking
      const prodLinesArr = prod.split(/\r?\n/);
      const cleanLinesArr = clean.split(/\r?\n/);
      for (let i = 0; i < cleanLinesArr.length; i += 1) {
        if (/\.\s*blocking_(?:pick|save)_/.test(cleanLinesArr[i])) {
          const ctx = cleanLinesArr.slice(Math.max(0, i - 25), i + 1).join('\n');
          const lastFn = [...ctx.matchAll(/\b(async\s+)?fn\s+[a-zA-Z0-9_]+/g)].at(-1);
          const hasSpawn = /spawn_blocking/.test(cleanLinesArr.slice(Math.max(0, i - 15), i + 1).join('\n'));
          if (lastFn && lastFn[1] && !hasSpawn) {
            const key = `${rel}:${i + 1}`;
            measured.allowedAsyncBlockingDialogs.push(key);
            if (!(budget?.allowedAsyncBlockingDialogs ?? []).includes(key)) {
              problems.push(`[pattern] ${key}: blocking dialog call inside async fn without spawn_blocking`);
            }
          }
        }
      }

      for (let i = 0; i < prodLinesArr.length; i += 1) {
        if (/^\s*#!?\s*\[allow\((?:dead_code|clippy::)/.test(prodLinesArr[i])) {
          const sameLine = prodLinesArr[i].includes('//');
          const prevLine = i > 0 && /^\s*(\/\/|\/\*|\*)/.test(prodLinesArr[i - 1]);
          if (!sameLine && !prevLine) uncommentedAllows += 1;
        }
      }
    }

    measured.maxUncommentedAllows = uncommentedAllows;
    if (budget && uncommentedAllows > (budget.maxUncommentedAllows ?? 0)) {
      problems.push(
        `[pattern] Rust uncommented #[allow(dead_code|clippy::...)] count ${uncommentedAllows} exceeds ratchet ${budget.maxUncommentedAllows ?? 0}`
      );
    }

    const rustCycles = tarjanScc(rustAdj);
    measured.allowedRustModuleCycles = rustCycles;
    const allowedRustCycles = new Set(budget?.allowedRustModuleCycles ?? []);
    for (const c of rustCycles) {
      if (!allowedRustCycles.has(c)) {
        problems.push(`[cycle] Rust top-level module cycle detected: ${c}`);
      }
    }

    // Cargo.toml banned crates
    const cargoPath = join(root, 'AetherDesk', 'src-tauri', 'Cargo.toml');
    if (existsSync(cargoPath)) {
      const cargo = readFileSync(cargoPath, 'utf8');
      const depSections = cargo
        .split(/\r?\n/)
        .reduce(
          (acc, line) => {
            const sec = /^\s*\[([^\]]+)\]\s*$/.exec(line);
            if (sec) acc.inDeps = /dependencies/.test(sec[1]);
            else if (acc.inDeps && !/^\s*#/.test(line)) acc.lines.push(line);
            return acc;
          },
          { inDeps: false, lines: [] }
        )
        .lines.join('\n');
      for (const banned of ['once_cell', 'lazy_static']) {
        if (new RegExp(`^\\s*${banned}\\s*=`, 'm').test(depSections)) {
          problems.push(`[pattern] Cargo.toml declares banned dependency '${banned}' (use std::sync::LazyLock)`);
        }
      }
    }

    // Frontend TS/TSX
    const tsRoot = join(root, 'AetherDesk', 'src');
    const tsFiles = walkFiles(tsRoot).filter((f) => /\.(ts|tsx)$/.test(f));
    for (const abs of tsFiles) {
      const rel = toPosix(root, abs);
      const inner = toPosix(tsRoot, abs);
      if (/\.test\.(ts|tsx)$/.test(inner) || inner.startsWith('test/')) continue;

      const raw = readFileSync(abs, 'utf8');
      const lines = countLines(raw);
      if (lines > defaults.ts) {
        measured.fileLineBudgets[rel] = lines;
        const max = budget?.fileLineBudgets?.[rel];
        if (max === undefined) {
          problems.push(`[file-size] ${rel}: ${lines} lines exceeds default limit ${defaults.ts}`);
        } else if (lines > max) {
          problems.push(`[file-size] ${rel}: ${lines} lines exceeds ratchet budget ${max}`);
        }
      }

      const noComments = stripCommentsOnly(raw);
      for (const m of noComments.matchAll(/\b(?:import|export)\s+(?:type\s+)?(?:[\s\S]*?\bfrom\s+)?['"](\.[^'"]+)['"]/g)) {
        const resolved = posix.normalize(posix.join(posix.dirname(inner), m[1]));
        const srcTop = inner.split('/')[0];
        const dstTop = resolved.split('/')[0];
        if (
          ['types', 'constants', 'util'].includes(srcTop) &&
          ['hooks', 'views', 'modals', 'app', 'layout'].includes(dstTop)
        ) {
          problems.push(`[layer] ${rel}: ${srcTop}/ must not import from ${dstTop}/ (${resolved})`);
        }
        if (srcTop === 'ui' && ['views', 'modals', 'app'].includes(dstTop)) {
          problems.push(`[layer] ${rel}: ui/ must not import from ${dstTop}/ (${resolved})`);
        }
        if (srcTop === 'views' && dstTop === 'views') {
          const srcParts = inner.split('/');
          const dstParts = resolved.split('/');
          if (srcParts.length >= 3 && dstParts.length >= 3 && srcParts[1] !== dstParts[1]) {
            problems.push(`[layer] ${rel}: view '${srcParts[1]}' must not import from view '${dstParts[1]}' (${resolved})`);
          }
        }
      }
    }

    // CSS modularity and !important ratchet
    const styleEntryPath = join(tsRoot, 'style.css');
    const stylesDir = join(tsRoot, 'styles');
    if (existsSync(styleEntryPath)) {
      const rawEntry = readFileSync(styleEntryPath, 'utf8');
      const entryLines = countLines(rawEntry);
      if (entryLines > defaults.styleEntry) {
        problems.push(`[css] AetherDesk/src/style.css has ${entryLines} lines (max ${defaults.styleEntry}; keep it @import-only)`);
      }
      const cleanEntry = stripCommentsOnly(rawEntry);
      if (cleanEntry.includes('{') || cleanEntry.includes('}')) {
        problems.push('[css] AetherDesk/src/style.css must contain only @import statements and comments');
      }
      const imported = new Set(
        [...cleanEntry.matchAll(/@import\s+['"]\.\/styles\/([^'"]+)['"]\s*;/g)].map((m) => m[1])
      );
      let importantCount = 0;
      if (existsSync(stylesDir)) {
        const partials = walkFiles(stylesDir).filter((f) => f.endsWith('.css'));
        for (const abs of partials) {
          const rel = toPosix(root, abs);
          const name = toPosix(stylesDir, abs);
          if (!imported.has(name)) {
            problems.push(`[css] ${rel} is not imported by AetherDesk/src/style.css`);
          }
          const rawCss = readFileSync(abs, 'utf8');
          const lines = countLines(rawCss);
          if (lines > defaults.css) {
            measured.fileLineBudgets[rel] = lines;
            const max = budget?.fileLineBudgets?.[rel];
            if (max === undefined) {
              problems.push(`[file-size] ${rel}: ${lines} lines exceeds default limit ${defaults.css}`);
            } else if (lines > max) {
              problems.push(`[file-size] ${rel}: ${lines} lines exceeds ratchet budget ${max}`);
            }
          }
          const cleanCss = stripCommentsOnly(rawCss);
          importantCount += (cleanCss.match(/!important\b/g) ?? []).length;
        }
      }
      measured.maxCssImportant = importantCount;
      if (budget && importantCount > (budget.maxCssImportant ?? 0)) {
        problems.push(
          `[css] !important count ${importantCount} exceeds ratchet budget ${budget.maxCssImportant ?? 0}`
        );
      }
    }
  }

  // --- AetherDLL (C++) ------------------------------------------------------
  if (checkDll) {
    const cppAdj = new Map();
    const cppFiles = [];
    for (const target of CPP_TARGETS) {
      const dir = join(root, 'AetherDLL', target);
      for (const f of walkFiles(dir)) {
        if (/\.(cpp|h|hpp|inl)$/.test(f)) cppFiles.push({ abs: f, target });
      }
    }

    for (const { abs, target } of cppFiles) {
      const rel = toPosix(root, abs);
      if (rel.includes('/proto/generated/')) continue;
      const raw = readFileSync(abs, 'utf8');
      const clean = stripCommentsAndStrings(raw, 'cpp');
      const cleanNoComments = stripCommentsOnly(raw);
      const lines = countLines(raw);

      if (lines > defaults.cpp) {
        measured.fileLineBudgets[rel] = lines;
        const max = budget?.fileLineBudgets?.[rel];
        if (max === undefined) {
          problems.push(`[file-size] ${rel}: ${lines} lines exceeds default limit ${defaults.cpp}`);
        } else if (lines > max) {
          problems.push(`[file-size] ${rel}: ${lines} lines exceeds ratchet budget ${max}`);
        }
      }

      if (/\bluaL_dofile\s*\(/.test(clean)) {
        problems.push(`[pattern] ${rel}: luaL_dofile breaks UTF-8 Windows paths (use winfile::ToPath + luaL_loadbuffer)`);
      }

      if (
        target === 'AetherCore' &&
        rel !== 'AetherDLL/AetherCore/core/HookManager.cpp' &&
        /\bMH_(?:Create|Enable|Disable|Remove)Hook\b/.test(clean)
      ) {
        problems.push(`[pattern] ${rel}: direct MinHook call outside HookManager.cpp`);
      }

      if (rel !== 'AetherDLL/AetherCore/core/SteamTypes.h' && /\b76561197960265728\w*/.test(clean)) {
        problems.push(`[pattern] ${rel}: duplicate SteamID64 base literal (use kSteamId64IndividualBase)`);
      }

      const isCoreState =
        rel === 'AetherDLL/AetherCore/core/AetherCoreState.h' || rel === 'AetherDLL/AetherCore/core/AetherCoreState.cpp';
      const scanFunctions = target === 'AetherCore' || target === 'AetherPayload' || target === 'AetherXInput';
      const { functions, globals } = extractCppFunctionsAndGlobals(clean, {
        scanFunctions: scanFunctions && rel.endsWith('.cpp'),
        scanGlobals: target === 'AetherCore' && !isCoreState && (rel.endsWith('.cpp') || rel.endsWith('.h')),
      });

      for (const fn of functions) {
        if (fn.lines > defaults.cppFunction) {
          const key = `${rel}::${fn.name}`;
          const prev = measured.cppFunctionLineBudgets[key] ?? 0;
          measured.cppFunctionLineBudgets[key] = Math.max(prev, fn.lines);
          const max = budget?.cppFunctionLineBudgets?.[key];
          if (max === undefined) {
            problems.push(`[cpp-fn-size] ${key} (line ${fn.startLine}): ${fn.lines} lines exceeds default limit ${defaults.cppFunction}`);
          } else if (fn.lines > max) {
            problems.push(`[cpp-fn-size] ${key} (line ${fn.startLine}): ${fn.lines} lines exceeds ratchet budget ${max}`);
          }
        }
      }

      for (const g of globals) {
        const key = `${rel}:${g}`;
        measured.allowedCppGlobals.push(key);
        if (!(budget?.allowedCppGlobals ?? []).includes(key)) {
          problems.push(`[cpp-global] ${key}: mutable file-scope global outside AetherCoreState`);
        }
      }

      if (target === 'AetherCore') {
        const inner = rel.slice('AetherDLL/AetherCore/'.length);
        const sub = inner.includes('/') ? inner.split('/')[0] : 'root';
        if (!cppAdj.has(sub)) cppAdj.set(sub, new Set());
        for (const m of cleanNoComments.matchAll(/#include\s+"([^"]+)"/g)) {
          const inc = m[1];
          const targetSub = inc.includes('/') ? (inc.startsWith('hooks/') ? 'hooks' : inc.split('/')[0]) : sub;
          if (targetSub !== sub && !['pch.h', 'common', 'proto'].includes(targetSub)) {
            cppAdj.get(sub).add(targetSub);
          }
        }

        if (inner === 'scripting/DirWatch.h' || inner === 'scripting/DirWatch.cpp') {
          for (const m of cleanNoComments.matchAll(/#include\s+"([^"]+)"/g)) {
            if (DIRWATCH_FORBIDDEN.test(m[1])) {
              problems.push(`[layer] ${rel}: DirWatch must stay pure transport and not include ${m[1]}`);
            }
          }
        }

        if (inner.startsWith('utils/')) {
          for (const m of cleanNoComments.matchAll(/#include\s+"(hooks\/[^"]+)"/g)) {
            const edge = `${rel} -> ${m[1]}`;
            measured.allowedCppUtilsHooksIncludes.push(edge);
            if (!(budget?.allowedCppUtilsHooksIncludes ?? []).includes(edge)) {
              problems.push(`[layer] ${rel}: utils/ must not include ${m[1]}`);
            }
          }
        }
      }
    }

    const cppCycles = tarjanScc(cppAdj);
    measured.allowedCppSubsystemCycles = cppCycles;
    const allowedCppCycles = new Set(budget?.allowedCppSubsystemCycles ?? []);
    for (const c of cppCycles) {
      if (!allowedCppCycles.has(c)) {
        problems.push(`[cycle] AetherCore subsystem cycle detected: ${c}`);
      }
    }
  }

  measured.allowedCommandImports.sort();
  measured.allowedCppUtilsHooksIncludes.sort();
  measured.allowedCppGlobals = [...new Set(measured.allowedCppGlobals)].sort();
  measured.allowedRawCreateNoWindowFiles.sort();
  measured.allowedAsyncBlockingDialogs.sort();
  measured.fileLineBudgets = Object.fromEntries(Object.entries(measured.fileLineBudgets).sort());
  measured.cppFunctionLineBudgets = Object.fromEntries(Object.entries(measured.cppFunctionLineBudgets).sort());

  return { problems, measured };
}

function writeTemp(base, rel, content) {
  const full = join(base, rel);
  mkdirSync(dirname(full), { recursive: true });
  writeFileSync(full, content, 'utf8');
}

function runSelftest() {
  const base = mkdtempSync(join(tmpdir(), 'aether-arch-selftest-'));
  let failures = 0;
  try {
    const emptyBudget = {
      defaults: DEFAULT_LIMITS,
      fileLineBudgets: {},
      cppFunctionLineBudgets: {},
      allowedCommandImports: [],
      allowedRustModuleCycles: [],
      allowedCppUtilsHooksIncludes: [],
      allowedCppSubsystemCycles: [],
      allowedCppGlobals: [],
      allowedRawCreateNoWindowFiles: [],
      allowedAsyncBlockingDialogs: [],
      maxUncommentedAllows: 0,
      maxCssImportant: 0,
    };

    // Clean tree baseline
    writeTemp(base, 'AetherDesk/src-tauri/Cargo.toml', '[dependencies]\ntauri = "2"\n');
    writeTemp(base, 'AetherDesk/src-tauri/src/core/mod.rs', 'pub fn ok() {}\n');
    writeTemp(base, 'AetherDesk/src/style.css', "@import './styles/base.css';\n");
    writeTemp(base, 'AetherDesk/src/styles/base.css', '.a { color: red; }\n');
    writeTemp(base, 'AetherDesk/src/types/a.ts', 'export type A = string;\n');
    writeTemp(base, 'AetherDLL/AetherCore/core/SteamTypes.h', 'constexpr unsigned long long kSteamId64IndividualBase = 76561197960265728ull;\n');
    writeTemp(base, 'AetherDLL/AetherCore/scripting/DirWatch.cpp', '#include "pch.h"\nvoid ok() {}\n');
    const clean = scanRepo(base, 'all', emptyBudget);
    if (clean.problems.length !== 0) {
      console.error('[arch:selftest] FAIL: clean fixture failed:', clean.problems);
      failures += 1;
    }

    // Plant violations covering every rule category
    writeTemp(base, 'AetherDesk/src-tauri/Cargo.toml', '[dependencies]\nonce_cell = "1"\n');
    writeTemp(base, 'AetherDesk/src-tauri/src/commands/bad.rs', 'pub fn c() {}\n');
    writeTemp(
      base,
      'AetherDesk/src-tauri/src/core/bad.rs',
      [
        'use crate::commands::bad;',
        '#[allow(dead_code)]',
        'fn x() { let _ = 0x0800_0000u32; let _ = 76561197960265728u64; }',
        'async fn dlg() { let _ = p.blocking_pick_file(); }',
        ...Array.from({ length: 655 }, (_, i) => `fn f${i}() {}`),
      ].join('\n')
    );
    writeTemp(base, 'AetherDesk/src-tauri/src/alpha/mod.rs', 'use crate::beta::b;\npub fn a() { b(); }\n');
    writeTemp(base, 'AetherDesk/src-tauri/src/beta/mod.rs', 'use crate::alpha::a;\npub fn b() { a(); }\n');
    writeTemp(base, 'AetherDesk/src/types/bad.ts', "import { x } from '../hooks/x';\nexport const y = x;\n");
    writeTemp(base, 'AetherDesk/src/styles/orphan.css', '.b { color: blue !important; }\n');
    writeTemp(
      base,
      'AetherDLL/AetherCore/utils/bad.cpp',
      [
        '#include "hooks/wire/Foo.h"',
        'static int g_badCounter = 0;',
        'void BadFn() {',
        '  luaL_dofile(nullptr, "x");',
        '  MH_CreateHook(nullptr, nullptr, nullptr);',
        '  auto base = 76561197960265728ull;',
        ...Array.from({ length: 185 }, (_, i) => `  int v${i} = ${i};`),
        '}',
      ].join('\n')
    );
    writeTemp(base, 'AetherDLL/AetherCore/scripting/DirWatch.cpp', '#include "hooks/wire/Foo.h"\n');
    writeTemp(base, 'AetherDLL/AetherCore/foo/a.h', '#include "bar/b.h"\n');
    writeTemp(base, 'AetherDLL/AetherCore/bar/b.h', '#include "foo/a.h"\n');

    const bad = scanRepo(base, 'all', emptyBudget);
    const expectedSubstrings = [
      'banned dependency',
      'must not import crate::commands',
      'duplicate CREATE_NO_WINDOW',
      'duplicate SteamID64 base',
      'blocking dialog call inside async fn',
      'uncommented #[allow',
      'prod lines exceeds default limit',
      'Rust top-level module cycle',
      'types/ must not import from hooks/',
      'is not imported by AetherDesk/src/style.css',
      '!important count 1 exceeds ratchet',
      'utils/ must not include hooks/wire/Foo.h',
      'mutable file-scope global',
      'luaL_dofile',
      'direct MinHook call',
      'cpp-fn-size',
      'DirWatch must stay pure transport',
      'AetherCore subsystem cycle',
    ];
    for (const needle of expectedSubstrings) {
      if (!bad.problems.some((p) => p.includes(needle))) {
        console.error(`[arch:selftest] FAIL: missing expected diagnostic containing '${needle}'`);
        failures += 1;
      }
    }
    if (failures === 0) {
      console.log(`[arch:selftest] OK — clean fixture passed and all ${expectedSubstrings.length} planted violations caught.`);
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
  console.error(`[arch] Invalid --scope=${scope} (expected all, desk, or dll)`);
  process.exit(2);
}
const rootArg = args.find((a) => a.startsWith('--root='));
const root = rootArg ? resolve(rootArg.slice('--root='.length)) : defaultRoot;
const budgetArg = args.find((a) => a.startsWith('--budget='));
const budgetPath = budgetArg ? resolve(budgetArg.slice('--budget='.length)) : join(root, 'Tools', 'architecture-budget.json');
const printBudget = args.includes('--print-budget');

const budget = !printBudget && existsSync(budgetPath) ? JSON.parse(readFileSync(budgetPath, 'utf8')) : null;
const { problems, measured } = scanRepo(root, scope, budget);

if (printBudget) {
  console.log(JSON.stringify(measured, null, 2));
  process.exit(0);
}

if (problems.length > 0) {
  console.error(`[arch] FAIL (${scope}) — ${problems.length} violation(s):`);
  for (const p of problems) console.error(`  - ${p}`);
  process.exit(1);
}

console.log(`[arch] OK (${scope}) — architecture rules and ratchet budgets satisfied.`);
