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
  plugins: ['typescript', 'react', 'import'],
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
    'import/no-cycle': 'error',
    'max-params': ['error', { max: 6 }],
    'max-depth': ['error', { max: 4 }],
    'max-nested-callbacks': ['error', { max: 4 }],
    complexity: ['error', { max: 25 }],
    'max-lines-per-function': ['error', { max: 180, skipBlankLines: true, skipComments: true, IIFEs: true }],
    'no-console': ['error', { allow: ['warn', 'error', 'debug'] }],
  },
  overrides: [
    {
      files: ['src/util/smLogger.ts'],
      rules: {
        'no-console': 'off',
      },
    },
    {
      files: ['src/views/**/*.tsx', 'src/modals/**/*.tsx', 'src/App.tsx'],
      rules: {
        'max-lines-per-function': ['error', { max: 380, skipBlankLines: true, skipComments: true, IIFEs: true }],
        complexity: ['error', { max: 40 }],
      },
    },
    // Legacy ratchet ceilings: existing files may only shrink; new files use the strict defaults above.
    {
      files: ['src/views/backup/useBackupController.ts'],
      rules: {
        'max-lines-per-function': ['error', { max: 710, skipBlankLines: true, skipComments: true, IIFEs: true }],
      },
    },
    {
      files: ['src/views/settings/useSettingsController.ts'],
      rules: {
        'max-lines-per-function': ['error', { max: 420, skipBlankLines: true, skipComments: true, IIFEs: true }],
        complexity: ['error', { max: 52 }],
      },
    },
    {
      files: [
        'src/hooks/cloudSaves/useCloudOperationRunner.ts',
        'src/hooks/useDlcManager.ts',
        'src/hooks/useLibraryGames.ts',
      ],
      rules: {
        'max-lines-per-function': ['error', { max: 300, skipBlankLines: true, skipComments: true, IIFEs: true }],
        complexity: ['error', { max: 34 }],
      },
    },
    {
      files: ['src/views/aetherViewMachine.ts', 'src/modals/onlineChoiceState.ts'],
      rules: {
        complexity: ['error', { max: 46 }],
      },
    },
    {
      files: [
        'src/views/AetherView.tsx',
        'src/views/HomeView.tsx',
        'src/modals/AddDlcModal.tsx',
        'src/modals/AchievementsModal.tsx',
      ],
      rules: {
        'max-lines-per-function': ['error', { max: 550, skipBlankLines: true, skipComments: true, IIFEs: true }],
        complexity: ['error', { max: 46 }],
      },
    },
    {
      files: ['src/modals/GameInfoModal.tsx', 'src/modals/OnlinePanel.tsx'],
      rules: {
        complexity: ['error', { max: 62 }],
      },
    },
    // Kept last so view/modal overrides never re-enable strict caps on test suites.
    {
      files: ['src/**/*.test.{ts,tsx}', 'src/test/**/*.{ts,tsx}'],
      rules: {
        'max-lines-per-function': 'off',
        'max-nested-callbacks': 'off',
        complexity: 'off',
        'max-params': 'off',
        'max-depth': 'off',
        'no-console': 'off',
      },
    },
  ],
});
