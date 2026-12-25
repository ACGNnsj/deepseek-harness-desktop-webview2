import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

/**
 * 后端事件订阅守卫：主源码（`apps/desktop/src`）不得直接 import `@tauri-apps/api/event`
 * 的 `listen` 订阅 Rust 后端事件，必须经 `src/ipc/generated.ts` 的 `events.*.listen`
 * 或 `useTypedListen(events.*, handler)`。
 *
 * 允许保留裸 `listen` / `useListen` 的场景仅限：`ipc/generated.ts`、`hooks/use-listen.ts`
 * 以及订阅 `tauri://*` 系统事件或前端注入脚本发出的 `dsh://*` 事件。
 */
const SRC_ROOT = join(process.cwd(), 'apps/desktop/src')
const ALLOWED_FILES = new Set(['hooks/use-listen.ts', 'ipc/generated.ts'])
const ALLOWED_PREFIXES = ['tauri://', 'dsh://']
const RAW_LISTEN_IMPORT = /import\s*\{[^}]*\blisten\b[^}]*\}\s*from\s*['"]@tauri-apps\/api\/event['"]/
const RAW_NAMESPACE_IMPORT = /import\s*\*\s*as\s*\w+\s*from\s*['"]@tauri-apps\/api\/event['"]/
const RAW_DYNAMIC_IMPORT = /import\s*\(\s*['"]@tauri-apps\/api\/event['"]\s*\)/
const USE_LISTEN_NON_LITERAL = /\buseListen(?:<[^>]*>)?\s*\(\s*[^'"\s)]/
const USE_LISTEN_CALL = /\buseListen(?:<[^>]*>)?\s*\(\s*(['"])([^'"]*)\1/g
const LISTEN_CALL = /\blisten(?:<[^>]*>)?\s*\(\s*(['"])([^'"]*)\1/g

function collectViolations(dir: string, topLevel = false): string[] {
  const violations: string[] = []
  for (const name of readdirSync(dir)) {
    const path = join(dir, name)
    const rel = path.slice(SRC_ROOT.length + 1).replace(/\\/g, '/')
    if (statSync(path).isDirectory()) {
      if (!(topLevel && (name === 'ipc' || name === 'injected')))
        violations.push(...collectViolations(path))
    }
    else if (/\.(?:ts|tsx)$/.test(name) && !name.includes('.test.')) {
      if (ALLOWED_FILES.has(rel))
        continue

      const source = readFileSync(path, 'utf8')
      const hasRawImport = RAW_LISTEN_IMPORT.test(source)
        || RAW_NAMESPACE_IMPORT.test(source)
        || RAW_DYNAMIC_IMPORT.test(source)
      const listenNames = [...source.matchAll(LISTEN_CALL)].map(match => match[2])
      const useListenNames = [...source.matchAll(USE_LISTEN_CALL)].map(match => match[2])
      const allowed = (name: string) => ALLOWED_PREFIXES.some(prefix => name.startsWith(prefix))

      if (hasRawImport && (listenNames.length === 0 || !listenNames.every(allowed)))
        violations.push(rel)
      if (USE_LISTEN_NON_LITERAL.test(source) || !useListenNames.every(allowed))
        violations.push(rel)
    }
  }
  return violations
}

describe('ipc typed event guard', () => {
  it('no raw backend event listen outside ipc/generated.ts and use-listen.ts', () => {
    expect(collectViolations(SRC_ROOT, true)).toEqual([])
  })
})
