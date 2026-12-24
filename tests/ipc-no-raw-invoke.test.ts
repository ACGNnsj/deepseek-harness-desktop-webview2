import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

/**
 * IPC 唯一入口守卫：主源码（`apps/desktop/src`）禁止直接从
 * `@tauri-apps/api/core` 导入 `invoke` 裸调命令，必须经 `src/ipc/` 的
 * tauri-specta 生成绑定（`commands.*` + `unwrapIpc`）或手写二进制入口。
 * 注入脚本（`src/injected/`，走 `__TAURI_INTERNALS__` 原始通道）与
 * `src/ipc/` 本身不在禁令范围；测试文件用 `vi.mock` 接管 core 模块，也不在范围。
 *
 * 这是 `eslint.config.mjs` 的 `no-restricted-imports` 门禁的等价实现：
 * 该配置当前受本机配置保护 hook 限制无法自动补入，待人工补上后本测试可删。
 */
const SRC_ROOT = join(process.cwd(), 'apps/desktop/src')
const SKIP_DIRS = new Set(['ipc', 'injected'])
const FORBIDDEN_IMPORTS = [
  // named import: import { invoke } from '@tauri-apps/api/core'
  /import\s*\{[^}]*\binvoke\b[^}]*\}\s*from\s*['"]@tauri-apps\/api\/core['"]/,
  // namespace import: import * as core from '@tauri-apps/api/core' (core.invoke bypass)
  /import\s*\*\s*as\s*\w+\s*from\s*['"]@tauri-apps\/api\/core['"]/,
  // dynamic import: await import('@tauri-apps/api/core')
  /import\s*\(\s*['"]@tauri-apps\/api\/core['"]\s*\)/,
]

function collectViolations(dir: string, topLevel = false): string[] {
  const violations: string[] = []
  for (const name of readdirSync(dir)) {
    const path = join(dir, name)
    if (statSync(path).isDirectory()) {
      // skip dirs only apply at src top level (ipc/injected), not nested namesakes.
      if (!(topLevel && SKIP_DIRS.has(name)))
        violations.push(...collectViolations(path))
    }
    else if (/\.(?:ts|tsx)$/.test(name) && !name.includes('.test.')) {
      const source = readFileSync(path, 'utf8')
      if (FORBIDDEN_IMPORTS.some(pattern => pattern.test(source)))
        violations.push(path.slice(SRC_ROOT.length + 1))
    }
  }
  return violations
}

describe('ipc entry guard', () => {
  it('no raw invoke imports outside src/ipc', () => {
    expect(collectViolations(SRC_ROOT, true)).toEqual([])
  })
})
