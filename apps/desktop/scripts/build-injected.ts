import { resolve } from 'node:path'
import process from 'node:process'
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
  try {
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
  catch (error) {
    console.error('[build-injected] failed', error)
    throw error
  }
}

const entryPath = process.argv[1] ? resolve(process.argv[1]) : ''
const selfPath = fileURLToPath(import.meta.url)
const isMain = entryPath !== '' && (process.platform === 'win32'
  ? entryPath.toLowerCase() === selfPath.toLowerCase()
  : entryPath === selfPath)

if (isMain) {
  try {
    await buildInjected()
  }
  catch {
    process.exitCode = 1
  }
}
