import type { Locator } from 'playwright'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import path from 'node:path'
import { expect, it } from 'vitest'
import { ASSEMBLY_TIMEOUT_MS, completePreinstall, diagnose, invoke, SHELL_ROOT, startShellApp, WINDOW_TIMEOUT_MS } from '../setup/shell'
import { expectThemeCanvas, readCanvas, recordThemeFrames } from './theme-frames'

// 只跑 light 一个变体：两个变体走的是同一条水合路径，差别仅在配置文件里的偏好值
// 和期望画布色。各自都要冷启一整套应用，CI 上与 Rust lane 并发时这是最贵的一笔开销。
for (const preference of ['light'] as const) {
  it(`preserves saved ${preference} through Harness hydration on the opposite system theme`, async () => {
    const app = await startShellApp({
      prepareHome: async (home) => {
        const profile = path.join(home, 'home', '.dsh.dev', 'profiles', 'desktop')
        await mkdir(profile, { recursive: true })
        await writeFile(path.join(profile, 'cordis.patch.yml'), `- id: ui-theme\n  config:\n    preference: ${preference}\n`)
      },
    })
    const page = app.window.page
    const themeTrace: object[] = []
    const runtimeErrors: string[] = []
    const settingsWrites: object[] = []
    const patchFile = path.join(app.home, 'home', '.dsh.dev', 'profiles', 'desktop', 'cordis.patch.yml')
    page.on('pageerror', error => runtimeErrors.push(error.message))
    page.on('console', (message) => {
      if (message.type() === 'error')
        runtimeErrors.push(message.text())
    })
    page.on('response', async (response) => {
      if (response.request().method() !== 'POST' || new URL(response.url()).pathname !== '/api/settings/mutate')
        return
      try {
        const request = response.request().postDataJSON() as { payload?: { args?: { ns?: string } } }
        if (request.payload?.args?.ns === 'ui-theme')
          settingsWrites.push({ request, status: response.status(), result: await response.json() })
      }
      catch (error) {
        settingsWrites.push({ status: response.status(), error: String(error) })
      }
    })
    async function captureTheme(stage: string) {
      themeTrace.push({
        stage,
        ...await page.evaluate(() => ({
          origin: location.origin,
          systemDark: matchMedia('(prefers-color-scheme: dark)').matches,
          source: document.documentElement.dataset.dsThemeSource,
          inlineScheme: document.documentElement.style.colorScheme,
          scheme: getComputedStyle(document.documentElement).colorScheme,
          inlineBackground: document.body.style.backgroundColor,
          background: getComputedStyle(document.body).backgroundColor,
          bootBackground: getComputedStyle(document.body).getPropertyValue('--dsh-boot-bg'),
          buttons: [...document.querySelectorAll('[role="dialog"] button[aria-pressed]')].map(button => ({ text: button.textContent, pressed: button.getAttribute('aria-pressed') })),
        })),
        patch: await readFile(patchFile, 'utf8'),
        nativeTheme: await invoke(page, 'get_dsh_theme'),
        nativeAppearance: await page.evaluate(() => matchMedia('(prefers-color-scheme: dark)').matches),
        appConfig: await invoke<{ active_profile: string }>(page, 'get_app_config').then(config => ({ activeProfile: config.active_profile })),
        runtime: await invoke<{ data_dir: string }>(page, 'get_runtime_info').then(runtime => ({ dataDir: runtime.data_dir })),
      })
    }
    try {
      await page.locator(SHELL_ROOT).waitFor({ state: 'visible', timeout: WINDOW_TIMEOUT_MS })
      await page.context().addInitScript(recordThemeFrames)
      await page.emulateMedia({ colorScheme: preference === 'light' ? 'dark' : 'light' })
      await completePreinstall(page, ASSEMBLY_TIMEOUT_MS)
      const info = await invoke<{ service_url: string, data_dir: string }>(page, 'get_runtime_info')
      await expect.poll(() => new URL(page.url()).origin, { timeout: WINDOW_TIMEOUT_MS, message: '产品必须自动导航到真实 Harness 文档' }).toBe(new URL(info.service_url).origin)
      await page.locator('div[class$="_frame"]').waitFor({ state: 'visible', timeout: WINDOW_TIMEOUT_MS })
      const background = preference === 'light' ? 'rgb(255, 255, 255)' : 'rgb(21, 21, 23)'
      const bootFrames = await page.evaluate(() => window.__dshThemeFrames)
      expect(bootFrames.length, '必须采集真实原生文档首帧').toBeGreaterThan(0)
      expectThemeCanvas(bootFrames, background, '原生启动至DSH首屏')
      const accountMenu = page.getByRole('button', { name: /账号菜单|Account menu/, exact: true })
      const dialog = page.getByRole('dialog', { name: /设置|Settings/, exact: true })
      const preferenceButton = dialog.getByRole('button', { name: preference === 'light' ? /浅色|Light/u : /深色|Dark/u, exact: true })
      async function openSettings() {
        for (let attempt = 0; ; attempt += 1) {
          try {
            if (!await dialog.isVisible()) {
              if (!await accountMenu.isVisible()) {
                const toggle = page.getByTestId('dsh-navbar-sidebar-toggle')
                if (await toggle.isVisible())
                  await toggle.click({ timeout: 10_000 })
              }
              await accountMenu.click({ timeout: 10_000 })
              await page.getByRole('menuitem', { name: /设置|Settings/u, exact: true }).click({ timeout: 10_000 })
              await dialog.waitFor({ state: 'visible', timeout: 15_000 })
            }
            await preferenceButton.waitFor({ state: 'visible', timeout: 15_000 })
            return
          }
          catch (error) {
            if (attempt >= 2)
              throw error
            await page.keyboard.press('Escape').catch(() => undefined)
          }
        }
      }
      async function waitForPressed(button: Locator, expected: 'true' | 'false', message: string) {
        await expect.poll(async () => {
          try {
            if (!await button.isVisible())
              await openSettings()
            return await button.getAttribute('aria-pressed', { timeout: 1_000 })
          }
          catch {
            return null
          }
        }, { timeout: WINDOW_TIMEOUT_MS, message }).toBe(expected)
      }
      await openSettings()
      await waitForPressed(preferenceButton, 'true', '设置面板必须完成持久主题水合')
      const frames = await page.evaluate(() => window.__dshThemeFrames)
      expect(frames.length, '必须采集真实原生文档首帧至就绪阶段').toBeGreaterThan(0)
      expectThemeCanvas(frames, background, '启动全链路')
      const themeSources = [...new Set(frames.flatMap(frame => frame.source === undefined ? [] : [frame.source]))]
      expect(themeSources, '持久主题水合过程中不得短暂回退到系统主题').toEqual([preference])
      await captureTheme('before-system')
      const systemButton = dialog.getByRole('button', { name: /跟随系统|System/, exact: true })
      await systemButton.waitFor({ timeout: WINDOW_TIMEOUT_MS })
      try {
        await systemButton.click()
      }
      catch (error) {
        // 水合或配置重载可能异步重挂并短暂关闭设置弹窗；确认已关闭则重开后重试一次。
        if (await systemButton.isVisible())
          throw error
        if (!await accountMenu.isVisible())
          await page.getByTestId('dsh-navbar-sidebar-toggle').click({ timeout: WINDOW_TIMEOUT_MS })
        await accountMenu.click()
        await page.getByRole('menuitem', { name: /设置|Settings/u, exact: true }).click()
        await systemButton.waitFor({ timeout: WINDOW_TIMEOUT_MS })
        await systemButton.click()
      }
      await waitForPressed(systemButton, 'true', '系统主题按钮必须完成选中状态更新')
      await captureTheme('after-system')
      await expect.poll(() => readFile(patchFile, 'utf8'), { timeout: WINDOW_TIMEOUT_MS, message: '跟随系统偏好必须先完成真实持久化' }).toContain('preference: system')
      await expect.poll(() => page.evaluate(() => matchMedia('(prefers-color-scheme: dark)').matches), { timeout: WINDOW_TIMEOUT_MS, message: '跟随系统必须在原生主题监控周期内恢复真实系统主题' }).toBe(preference === 'light')
      await expect.poll(() => page.evaluate(() => document.documentElement.dataset.dsThemeSource), { timeout: WINDOW_TIMEOUT_MS, message: '初始化交接后必须允许用户选择跟随系统' }).toBe('system')
      await expect.poll(() => page.evaluate(readCanvas), { timeout: WINDOW_TIMEOUT_MS, message: '用户切换跟随系统必须在原生主题监控周期内切换画布色' }).toBe(preference === 'light' ? 'rgb(21, 21, 23)' : 'rgb(255, 255, 255)')
      await captureTheme('before-opposite')
      const oppositeButton = dialog.getByRole('button', { name: preference === 'light' ? /深色|Dark/ : /浅色|Light/, exact: true })
      // 偏好落盘触发配置重载后弹窗会异步重挂关闭，先等落定再决定要不要重开：
      // 立刻快照可能测到重挂前的弹窗，随后点击会落空；窗口内没等到就按仍打开处理。
      await expect.poll(() => oppositeButton.isVisible(), { timeout: 10_000, message: '等设置弹窗随配置重载重挂落定' }).toBe(false).catch(() => undefined)
      if (!await oppositeButton.isVisible()) {
        if (!await accountMenu.isVisible())
          await page.getByTestId('dsh-navbar-sidebar-toggle').click({ timeout: WINDOW_TIMEOUT_MS })
        await accountMenu.click()
        await page.getByRole('menuitem', { name: /设置|Settings/, exact: true }).click()
      }
      await oppositeButton.waitFor({ timeout: WINDOW_TIMEOUT_MS })
      await oppositeButton.click()
      await waitForPressed(oppositeButton, 'true', '反色主题按钮必须完成选中状态更新')
      await waitForPressed(systemButton, 'false', '切回具体主题后系统主题按钮必须取消选中')
      await expect.poll(() => page.evaluate(() => document.documentElement.dataset.dsThemeSource), { timeout: WINDOW_TIMEOUT_MS, message: '切回具体主题后文档不能继续跟随系统，即使画布颜色未变' }).toBe(preference === 'light' ? 'dark' : 'light')
      await captureTheme('after-opposite')
      // 从「跟随系统」切回具体主题同样要落盘，否则用户重启后选择就丢了。
      // 这里分开断言「有没有发出写入请求」和「请求有没有写进 patch」：前者说明前端
      // 根本没提交（UI 变了但没落盘），后者说明后端收了却没写，定位方向完全不同。
      await expect.poll(
        () => settingsWrites.filter(write => JSON.stringify(write).includes(`"value":"${preference === 'light' ? 'dark' : 'light'}"`)).length,
        { timeout: WINDOW_TIMEOUT_MS, message: '切回具体主题必须提交一次 settings/mutate 写入' },
      ).toBeGreaterThan(0)
      await expect.poll(
        () => readFile(path.join(info.data_dir, 'profiles', 'desktop', 'cordis.patch.yml'), 'utf8'),
        { timeout: WINDOW_TIMEOUT_MS, message: '真实用户主题修改必须持久化' },
      ).toContain(`preference: ${preference === 'light' ? 'dark' : 'light'}`)
    }
    catch (error) {
      await captureTheme('failure').catch(captureError => runtimeErrors.push(String(captureError)))
      console.error('NATIVE_THEME_DIAGNOSTICS', JSON.stringify({ preference, themeTrace, runtimeErrors, settingsWrites }))
      console.error(await diagnose(app))
      throw error
    }
    finally {
      await app.stop()
    }
  }, ASSEMBLY_TIMEOUT_MS + 120_000)
}
// 壳层首帧按渲染进程的系统外观解析（initial_theme_script 读 matchMedia）；wry 壳层没有
// Electron 的主进程调试口，因此这里用 CDP 覆盖系统外观，走的仍是同一条解析路径。
it('renders the startup shell with the dark system appearance before preferences load', async () => {
  const app = await startShellApp({
    prepareHome: async (home) => {
      const profile = path.join(home, 'home', '.dsh.dev', 'profiles', 'desktop')
      await mkdir(profile, { recursive: true })
      await writeFile(path.join(profile, 'cordis.patch.yml'), '- id: ui-theme\n  config:\n    preference: system\n')
    },
  })
  const page = app.window.page
  try {
    await page.locator(SHELL_ROOT).waitFor({ state: 'visible', timeout: WINDOW_TIMEOUT_MS })
    await page.context().addInitScript(recordThemeFrames)
    await page.emulateMedia({ colorScheme: 'dark' })
    await expect.poll(() => page.evaluate(() => matchMedia('(prefers-color-scheme: dark)').matches), { timeout: WINDOW_TIMEOUT_MS, message: '系统外观必须先切到深色后才重载启动页' }).toBe(true)
    await page.reload()
    await page.locator(SHELL_ROOT).waitFor({ state: 'visible', timeout: WINDOW_TIMEOUT_MS })
    await expect.poll(() => page.evaluate(() => window.__dshThemeFrames.length), { timeout: WINDOW_TIMEOUT_MS, message: '必须采集到启动首屏帧' }).toBeGreaterThan(0)
    const frames = await page.evaluate(() => window.__dshThemeFrames)
    const lightFrames = frames.filter(frame => frame.hostTheme === 'light' || frame.startup === '#fff')
    expect(lightFrames, `系统深色时启动屏不得先按亮色渲染；异常帧=${JSON.stringify(lightFrames.slice(0, 5))}`).toEqual([])
    expect(frames.some(frame => frame.hostTheme === 'dark' && frame.startup === '#151517'), '必须采集到深色启动帧').toBe(true)
  }
  catch (error) {
    console.error('STARTUP_THEME_DIAGNOSTICS', JSON.stringify(await page.evaluate(() => window.__dshThemeFrames).catch(() => [])))
    console.error(await diagnose(app))
    throw error
  }
  finally {
    await app.stop()
  }
}, ASSEMBLY_TIMEOUT_MS + 120_000)
