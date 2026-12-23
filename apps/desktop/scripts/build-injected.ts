import { fileURLToPath } from 'node:url'
import { build } from 'vite'

interface InjectedEntry {
  name: string
  file: string
}

const desktopRoot = fileURLToPath(new URL('..', import.meta.url))

const entries: InjectedEntry[] = [
  { name: 'browser', file: 'src/injected/browser/index.ts' },
  { name: 'plugin_boot', file: 'src/injected/plugin-boot/index.ts' },
  { name: 'open_in_app', file: 'src/injected/open-in-app/index.ts' },
]

export async function buildInjected(): Promise<void> {
  for (const [index, entry] of entries.entries()) {
    await build({
      configFile: false,
      root: desktopRoot,
      publicDir: false,
      logLevel: 'warn',
      build: {
        outDir: 'dist.injected',
        emptyOutDir: index === 0,
        copyPublicDir: false,
        target: 'es2022',
        minify: false,
        sourcemap: false,
        rollupOptions: {
          input: fileURLToPath(new URL(`../${entry.file}`, import.meta.url)),
          output: {
            format: 'iife',
            entryFileNames: `${entry.name}.js`,
            banner: [
              '/* eslint-disable eslint-comments/no-unlimited-disable -- generated classic IIFE bundle */',
              '/* eslint-disable -- lint TypeScript sources instead */',
            ].join('\n'),
          },
        },
      },
    })
  }
}

await buildInjected()
