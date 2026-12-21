/**
 * Oxlint configuration (with type-aware linting via oxlint-tsgolint).
 *
 * Level policy, designed to fit inside `build_desk.cmd`:
 *
 * - **error** -> what breaks behavior or contracts: hooks called outside the
 *   rules, unused variables/imports, constant conditions, fallthrough,
 *   unhandled floating/misused promises, and Oxlint's correctness category.
 *   `npm run lint:ci` (used by the build) runs with `--quiet`, so the build
 *   shows ONLY these and fails on them.
 * - **warn** -> worth seeing but must not block a release: missing effect
 *   dependencies (the code has deliberately documented mount-only effects)
 *   and `any` in `catch`, which here is a systematic choice to surface the
 *   IPC error message to the user. `npm run lint` shows them all.
 */
import { defineConfig } from 'oxlint';

export default defineConfig({
  ignorePatterns: ['dist/**', 'src-tauri/**', 'scripts/**', 'node_modules/**'],
  plugins: ['typescript', 'react'],
  options: {
    typeAware: true,
  },
  categories: {
    correctness: 'error',
  },
  rules: {
    'react/rules-of-hooks': 'error',
    'react/exhaustive-deps': 'warn',
    'react/set-state-in-effect': 'off',
    'react/refs': 'off',
    'react/immutability': 'off',
    'no-unused-vars': [
      'error',
      { argsIgnorePattern: '^_', varsIgnorePattern: '^_', caughtErrorsIgnorePattern: '^_' },
    ],
    'typescript/no-explicit-any': 'warn',
    'typescript/restrict-template-expressions': 'warn',
    'typescript/no-floating-promises': 'error',
    'typescript/no-misused-promises': ['error', { checksVoidReturn: { attributes: false } }],
    'no-constant-binary-expression': 'error',
    'no-fallthrough': 'error',
  },
});
