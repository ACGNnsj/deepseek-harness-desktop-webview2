import { defineDshConfig } from '../builtin-plugin-config/src/index.ts'

export default defineDshConfig({
  // Client bundle inlines CJS deps (css-render/murmurhash) whose
  // `exports.default` triggers publint's __esModule+default false positive.
  publint: false,
  client: {
    dts: true,
    noExternal: ['@deepseek-ai/dsh-util-text-search'],
  },
})
