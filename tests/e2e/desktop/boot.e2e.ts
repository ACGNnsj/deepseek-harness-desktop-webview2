import type { Page } from 'playwright'
import type { RuntimeInfo } from '../setup/harness'
import { randomUUID } from 'node:crypto'
import process from 'node:process'
import { beforeAll, describe, expect, it } from 'vitest'
import { waitHealthy } from '../setup/harness'
import { ASSEMBLY_TIMEOUT_MS, collectPageErrors, completePreinstall, diagnose, installErrorCollector, invoke, NAVBAR_MENU_CONFIG, NAVBAR_MENU_POPOVER, pageErrors, SHELL_ROOT, shellAppScope, WINDOW_TIMEOUT_MS } from '../setup/shell'

const app = shellAppScope()

async function probeDialogDismissal(page: Page) {
  const state = () => page.evaluate(() => {
    const find = (selector: string): HTMLElement | null => {
      const walk = (root: Document | ShadowRoot): HTMLElement | null => {
        const hit = root.querySelector(selector) as HTMLElement | null
        if (hit)
          return hit
        for (const host of Array.from(root.querySelectorAll('*'))) {
          const shadow = (host as HTMLElement).shadowRoot
          if (shadow) {
            const nested = walk(shadow)
            if (nested)
              return nested
          }
        }
        return null
      }
      return walk(document)
    }
    const describe = (element: Element | null): string => {
      if (!element)
        return 'none'
      const style = getComputedStyle(element)
      const rect = element.getBoundingClientRect()
      return [
        element.tagName,
        element.getAttribute('data-slot') ?? '',
        element.getAttribute('data-testid') ?? '',
        (element.className || '').toString().slice(0, 60),
        `${Math.round(rect.x)},${Math.round(rect.y)},${Math.round(rect.width)}x${Math.round(rect.height)}`,
        style.pointerEvents,
        style.zIndex,
      ].join('|')
    }
    const dialog = find('[data-testid="dsh-config-dialog"]')
    const close = find('[data-testid="dsh-config-dialog-close"]')
    const events = (globalThis as { __dshCloseEvents?: string[] }).__dshCloseEvents ?? []
    return {
      dialog: dialog ? { exiting: dialog.getAttribute('data-exiting'), opacity: getComputedStyle(dialog).opacity } : null,
      close: close
        ? {
            rect: close.getBoundingClientRect().toJSON(),
            inertAncestor: close.closest('[inert]') !== null,
            style: { pointerEvents: getComputedStyle(close).pointerEvents, zIndex: getComputedStyle(close).zIndex },
            top: describe(document.elementFromPoint(close.getBoundingClientRect().x + 12, close.getBoundingClientRect().y + 12)),
            stack: document.elementsFromPoint(close.getBoundingClientRect().x + 12, close.getBoundingClientRect().y + 12).slice(0, 6).map(describe),
          }
        : null,
      events,
    }
  })
  await page.evaluate(() => {
    const find = (selector: string): HTMLElement | null => {
      const walk = (root: Document | ShadowRoot): HTMLElement | null => {
        const hit = root.querySelector(selector) as HTMLElement | null
        if (hit)
          return hit
        for (const host of Array.from(root.querySelectorAll('*'))) {
          const shadow = (host as HTMLElement).shadowRoot
          if (shadow) {
            const nested = walk(shadow)
            if (nested)
              return nested
          }
        }
        return null
      }
      return walk(document)
    }
    const close = find('[data-testid="dsh-config-dialog-close"]')
    if (!close)
      return
    const log = ((globalThis as { __dshCloseEvents?: string[] }).__dshCloseEvents = [])
    for (const type of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click'])
      close.addEventListener(type, event => log.push(`${type}:${event.eventPhase}`), true)
  })
  const afterPointer = await state()
  await page.waitForTimeout(1000)
  const afterWait = await state()
  const direct = await page.evaluate(() => {
    const walk = (root: Document | ShadowRoot): HTMLElement | null => {
      const hit = root.querySelector('[data-testid="dsh-config-dialog-close"]') as HTMLElement | null
      if (hit)
        return hit
      for (const host of Array.from(root.querySelectorAll('*'))) {
        const shadow = (host as HTMLElement).shadowRoot
        if (shadow) {
          const nested = walk(shadow)
          if (nested)
            return nested
        }
      }
      return null
    }
    walk(document)?.click()
    return ((globalThis as { __dshCloseEvents?: string[] }).__dshCloseEvents ?? []).join(',')
  })
  await page.waitForTimeout(1000)
  const afterDirect = await state()
  await page.keyboard.press('Escape')
  await page.waitForTimeout(1000)
  const afterEscape = await state()
  return { afterPointer, afterWait, direct, afterDirect, afterEscape }
}

beforeAll(async () => {
  try {
    await completePreinstall(app.get().window.page, ASSEMBLY_TIMEOUT_MS)
  }
  catch (error) {
    console.error('[e2e-assembly] 原始错误', error)
    try {
      console.error(`[e2e-assembly] ${await diagnose(app.get())}`)
    }
    catch (diagnosticError) {
      console.error('[e2e-assembly] 诊断不可用', String(diagnosticError))
    }
    throw error
  }
}, ASSEMBLY_TIMEOUT_MS + 120_000)

describe('desktop boot and profile lifecycle', () => {
  it('boots an isolated wry shell with a ready Harness runtime', async () => {
    const shell = app.get()
    await shell.window.page.context().addInitScript(collectPageErrors)
    await installErrorCollector(shell.window.page)
    await expect.poll(() => shell.window.page.locator(SHELL_ROOT).isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: '壳层必须完成首屏渲染' }).toBe(true)

    const health = await waitHealthy(shell.window.page)
    const info = await invoke<RuntimeInfo>(shell.window.page, 'get_runtime_info')
    expect(info.app_version, '运行时必须返回桌面应用版本').toBeTruthy()
    expect(info.node_version, '运行时必须返回 Node 版本').toBeTruthy()
    expect(info.service_url, '运行时必须返回 Harness 服务地址').toBe(health.service_url)
    expect(info.data_dir, '运行时必须返回隔离数据目录').toContain(shell.home)
    expect(info.log_path, '运行时必须返回服务日志路径').toContain(shell.downloadCacheDir)
    expect(info.platform, '运行时必须返回平台').toBe(process.platform === 'win32' ? 'windows' : process.platform === 'darwin' ? 'macos' : 'linux')
    expect(info.arch, '运行时必须返回架构').toBeTruthy()
    expect(await pageErrors(shell.window.page), '启动过程不应产生页面异常').toEqual([])
  })

  it('exposes the host path bridge to the Harness page', async () => {
    const shell = app.get()
    const health = await waitHealthy(shell.window.page)
    const origin = new URL(health.service_url).origin
    const processes = await invoke<{ pid: number, kind: string }[]>(shell.window.page, 'get_task_manager_processes')
    expect(processes.some(process => process.kind === 'desktop'), '托管壳层任务管理器必须可读取本应用进程').toBe(true)
    let harness: Page | undefined
    await expect.poll(() => {
      harness = shell.browser.contexts().flatMap(context => context.pages()).find(page => page.url().startsWith(`${origin}/`))
      return Boolean(harness)
    }, { timeout: WINDOW_TIMEOUT_MS, message: '健康服务必须对应真实的 Harness 页面' }).toBe(true)
    const page = harness!
    await expect.poll(() => page.evaluate(() => document.readyState), { timeout: WINDOW_TIMEOUT_MS, message: 'Harness 页面必须完成加载' }).toBe('complete')
    expect(await page.evaluate(() => typeof (globalThis as { __DSH_HOST_PATHS__?: { pathFor: (file: File) => string } }).__DSH_HOST_PATHS__?.pathFor)).toBe('function')
    expect(await page.evaluate(() => {
      const bridge = (globalThis as { __DSH_HOST_PATHS__?: { pathFor: (file: File) => string } }).__DSH_HOST_PATHS__
      return bridge === undefined ? 'missing' : bridge.pathFor(new File([], 'synthetic.txt'))
    }), '无宿主路径的文件必须回落为空串，而不是抛错').toBe('')
  })

  it.runIf(process.platform !== 'darwin')('keeps the hosted DSH document intact while shell popovers open and close', async () => {
    const shell = app.get()
    const main = shell.window.page
    await installErrorCollector(main)
    const health = await waitHealthy(main)
    const origin = new URL(health.service_url).origin
    let guest: Page | undefined
    await expect.poll(() => {
      guest = shell.browser.contexts().flatMap(context => context.pages()).find(page => page.url().startsWith(`${origin}/`))
      return Boolean(guest)
    }, { timeout: WINDOW_TIMEOUT_MS, message: '健康服务必须对应真实的原生 Harness 页面' }).toBe(true)
    const native = guest!
    await expect.poll(() => native.evaluate(() => document.readyState), { timeout: WINDOW_TIMEOUT_MS, message: '原生 Harness 页面必须完成加载' }).toBe('complete')
    const url = native.url()
    const nonce = randomUUID()
    const viewport = await native.evaluate(async (value) => {
      (window as Window & { __dshE2eMenuNonce?: string }).__dshE2eMenuNonce = value
      await new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))
      return { width: innerWidth, height: innerHeight, scale: devicePixelRatio }
    }, nonce)
    expect(viewport.width, '原生页面必须具有真实视口宽度').toBeGreaterThan(100)
    expect(viewport.height, '原生页面必须具有真实视口高度').toBeGreaterThan(100)
    await expect.poll(() => main.locator(NAVBAR_MENU_CONFIG).isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: '壳层菜单必须可见' }).toBe(true)

    try {
      await main.locator(NAVBAR_MENU_CONFIG).click({ timeout: WINDOW_TIMEOUT_MS })
      await expect.poll(() => main.locator(NAVBAR_MENU_POPOVER).isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: '必须打开真实的壳层菜单' }).toBe(true)
      await main.locator('[data-testid="dsh-navbar-item-application"]').click()
      await expect.poll(() => main.locator('[data-testid="dsh-config-dialog"]').isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: '点击 Application 菜单项必须打开设置对话框' }).toBe(true)
      expect(main.url().startsWith(origin), '打开壳层菜单不得把主窗口导航走').toBe(true)
      await main.locator('[data-testid="dsh-config-dialog-close"]').click()
      const closeProbe = await probeDialogDismissal(main)
      console.warn(`[e2e-dialog] ${JSON.stringify(closeProbe)}`)
      await expect.poll(() => main.locator('[data-testid="dsh-config-dialog"]').isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: `关闭设置对话框必须执行实际关闭动作 ${JSON.stringify(closeProbe)}` }).toBe(false)
    }
    finally {
      await main.keyboard.press('Escape')
    }
    await expect.poll(() => main.locator(NAVBAR_MENU_POPOVER).isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: 'Escape 必须关闭壳层菜单' }).toBe(false)
    expect(native.url(), '菜单开关不得导航原生页面').toBe(url)
    const preservedNonce = await native.evaluate(() => {
      const host = window as Window & { __dshE2eMenuNonce?: string }
      const value = host.__dshE2eMenuNonce
      delete host.__dshE2eMenuNonce
      return value
    })
    expect(preservedNonce, '菜单开关不得重载或替换原生页面').toBe(nonce)
    expect(await pageErrors(main), '菜单开关不应产生壳层页面异常').toEqual([])
  })

  it('reloads the hosted page on F5 without restarting the core service', async () => {
    const shell = app.get()
    const main = shell.window.page
    await main.context().addInitScript(collectPageErrors)
    const health = await waitHealthy(main)
    const corePid = (await invoke<{ pid: number, kind: string }[]>(main, 'get_task_manager_processes')).find(process => process.kind === 'harness')?.pid
    expect(corePid, '刷新前必须能读到本应用托管的核心进程').toBeTruthy()
    await expect.poll(() => main.locator(SHELL_ROOT).isVisible(), { timeout: WINDOW_TIMEOUT_MS, message: 'F5 必须由壳层接管，先等首屏渲染完成' }).toBe(true)

    await main.evaluate((value) => {
      (window as Window & { __dshE2eReloadNonce?: string }).__dshE2eReloadNonce = value
    }, randomUUID())
    await main.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())
    await main.keyboard.press('F5')

    await expect.poll(async () => {
      try {
        return await main.evaluate(() => (window as Window & { __dshE2eReloadNonce?: string }).__dshE2eReloadNonce === undefined)
      }
      catch {
        return false
      }
    }, { timeout: WINDOW_TIMEOUT_MS, message: 'F5 必须真正重新加载当前文档，而不是只切换壳层状态' }).toBe(true)

    const reloaded = await waitHealthy(main)
    expect(reloaded.service_url, 'F5 刷新不得更换核心服务地址').toBe(health.service_url)
    expect((await invoke<{ pid: number, kind: string }[]>(main, 'get_task_manager_processes')).find(process => process.kind === 'harness')?.pid, 'F5 刷新不得重启核心进程').toBe(corePid)
    expect(await pageErrors(main), 'F5 刷新不应产生页面异常').toEqual([])
  })
})
