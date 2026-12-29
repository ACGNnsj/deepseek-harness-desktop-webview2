import antfu from '@antfu/eslint-config'

export default antfu({
  react: true,
  ignores: ['AGENTS.*', 'docs', 'skills', 'node_modules', 'dist', '**/dist.shell/**', 'target', 'apps/desktop/src-tauri', 'apps/native/android', 'apps/native/ios', 'apps/native/.expo', 'packages/*/skills', 'packages/builtin-plugin-ui/src/client/styles/index.ts', 'apps/native/src/uniwind-types.d.ts'],
}, {
  files: ['packages/**/*.{ts,tsx,jsx,mts,cts}'],
  rules: { 'react-refresh/only-export-components': 'off' },
}, {
  rules: { 'antfu/reasonable-newline': 'off', 'unicorn/prefer-type-error': 'off' },
}, {
  files: ['tests/**/*.{ts,tsx}'],
  rules: { 'style/max-statements-per-line': 'off' },
}, {
  files: ['apps/desktop/src/**/*.{ts,tsx}'],
  rules: {
    'no-restricted-imports': ['error', {
      patterns: [{
        group: ['**/packages/builtin-plugin-*', '**/packages/builtin-plugin-*/**'],
        message: 'Use explicit workspace subpath aliases (e.g. dsh-tauri/*, dsh-tauri-ui/*) instead of relative imports into packages/builtin-plugin-*.',
      }],
    }],
  },
})
