import type { HarnessState, HarnessStore } from './store-types'

import i18next from 'i18next'
import { isHostedDocument, isHostedServiceDocument } from '@/utils/window-presentation'
import { recovery } from '../recovery'
import {
  WEBVIEW_FRAME_GRACE_TIMEOUT,
  WEBVIEW_LOAD_TIMEOUT,
  WEBVIEW_RECOVERY_ABSOLUTE_TIMEOUT,
} from './constants'

import {
  runtime,
  webviewReloadGate,
} from './store-state'
import {
  attachStartupDiagnostics,
  pollHarnessReadiness,
  startupError,
} from './utils'

export const webviewActions = {
  resetFrontendPreload() {
    this.frontendGeneration++
    this.frontendBootHtml = null
  },

  /** 首次挂载时自动启动（StrictMode 重复挂载下保证只执行一次） */
  refreshWebview() {
    this.webviewLoaded = false
    this.webviewError = false
    this.webviewAliveKey = null
    if (runtime.webviewRefreshTimer !== undefined) {
      clearTimeout(runtime.webviewRefreshTimer)
    }
    runtime.webviewRefreshTimer = setTimeout(() => {
      runtime.webviewRefreshTimer = undefined
      if (isHostedDocument())
        location.reload()
      else
        this.webviewKey++
    }, 800)
  },

  /** webview 加载成功/失败时由视图回调更新状态 */
  markWebviewLoaded() {
    this.webviewLoaded = true
    this.webviewError = false
  },

  markWebviewError() {
    this.webviewError = true
    this.webviewLoaded = false
  },

  markWebviewAlive(generation: number) {
    if (generation !== this.webviewKey)
      return
    this.webviewAliveKey = generation
  },

  markWebviewLeaving() {
    this.webviewAliveKey = null
    this.webviewLoaded = false
  },

  /**
   * 文档即 DSH：本 webview 本身就是服务产物，启动流程被跳过，这里把运行时状态
   * 直接推进到「已就绪」，否则 `status` / `serviceHealthy` 会停在初值，
   * 依赖它们的导航栏控件（侧栏开关、远程/本地切换）全部不渲染。
   */
  markHostedReady() {
    this.serviceHealthy = true
    this.serviceRunning = true
    this.status = 'ready'
    this.errorMsg = ''
  },

  markWebviewBootReady() {
    webviewReloadGate.markReady()
    if (runtime.webviewRefreshTimer !== undefined) {
      clearTimeout(runtime.webviewRefreshTimer)
      runtime.webviewRefreshTimer = undefined
    }
  },

  async recoverWebviewBoot() {
    const generation = this.webviewKey
    const token = runtime.bootToken
    const current = () => token === runtime.bootToken && generation === this.webviewKey && this.serviceRunning
    const decision = webviewReloadGate.request(generation)
    if (decision === 'duplicate' || decision === 'ready')
      return
    if (decision === 'exhausted') {
      const reason = i18next.t('errors.client_boot_stalled')
      const error = startupError('client-modules', reason, 'absolute')
      this.fail(error.message, undefined, undefined, undefined, this.serviceRunning)
      return
    }

    const result = await pollHarnessReadiness(WEBVIEW_RECOVERY_ABSOLUTE_TIMEOUT, current)
    if (!current())
      return
    if (result.healthy) {
      this.refreshWebview()
      return
    }

    const phase = result.phase ?? 'client-modules'
    const reason = result.reason ?? i18next.t('errors.no_readiness_reason')
    const kind = result.notOwned ? 'exited' : result.timeout ?? 'failed'
    const error = startupError(phase, reason, kind)
    if (result.reason)
      await recovery.reviewStartupRecovery(result.reason.split('\n'), current)
    if (current())
      this.fail(error.message, undefined, undefined, undefined, !result.notOwned)
  },

  async handleWebviewBootFailure(detail?: string) {
    // 下面两次异步等待期间可能已经重启/重挂：沿用旧结论会把新一轮启动改成错误态。
    const generation = this.webviewKey
    const token = runtime.bootToken
    const current = () => generation === this.webviewKey && token === runtime.bootToken
    const message = detail && detail.includes('Failed to load plugins')
      ? detail
      : i18next.t('errors.client_boot_failed')
    const error = await attachStartupDiagnostics(new Error(message))
    // 失败页文本是最直接的证据，优先作为日志行参与插件定位（pending 行正则
    // 可命中 `dsh-tauri-rightclick: pending (waiting for service: remote.session)`）
    const reported = detail ? detail.split(/\n/).filter(line => line.trim() !== '') : []
    const lines = [...reported, ...(error.logLines ?? error.logs ?? [])]
    await recovery.reviewStartupRecovery(lines, current)
    if (!current())
      return
      // 服务日志里往往没有这张失败页（插件在客户端激活失败，宿主侧无异常行），
      // 因此错误页必须展示失败页原文，否则用户只看到「客户端报告了失败」。
    this.fail(
      error.message,
      reported.length > 0 ? reported : error.logs,
      error.pluginConflictHint,
      error.inotifyLimitHint,
      this.serviceRunning,
      error.patchLayerHint,
      error.heapOomHint,
    )
  },

  async handleHostedDocumentTimeout() {
    if (this.status !== 'ready' || !this.serviceHealthy || this.restartPending || this.webviewAlive || !isHostedServiceDocument())
      return
    const token = runtime.bootToken
    const error = await attachStartupDiagnostics(new Error(i18next.t('errors.hosted_document_timeout')))
    if (token !== runtime.bootToken || this.status !== 'ready' || !this.serviceHealthy || this.restartPending || this.webviewAlive || !isHostedServiceDocument())
      return
    this.fail(
      error.message,
      error.logs,
      error.pluginConflictHint,
      error.inotifyLimitHint,
      this.serviceRunning,
      error.patchLayerHint,
      error.heapOomHint,
    )
  },

  /** 安装进度流：只前进不后退，供首次安装/手动更新共用 */
  reloadWebview() {
    if (!this.serviceRunning)
      return
    webviewReloadGate.reset()
    if (isHostedDocument()) {
      globalThis.location.reload()
      return
    }
    this.refreshWebview()
  },
} satisfies ThisType<HarnessStore>

export function installWebviewWatchdog(harness: HarnessStore & { $subscribe: (fn: () => void) => void, $state: HarnessState }) {
  harness.$subscribe(() => {
  // 主窗口文档即 DSH 时没有原生子视图，`harness-webview-state` 不会回来；看门狗在这种
  // 形态下必然误判，把已经正常显示的页面切成错误页（issue #1426 的反复闪烁）。
    if (isHostedDocument())
      return
    const { status, serviceHealthy, webviewKey, webviewLoaded, webviewError } = harness.$state
    const watching = status === 'ready' && serviceHealthy && !harness.webviewAlive && !webviewError
    const context = {
      status,
      serviceHealthy,
      serviceRunning: harness.serviceRunning,
      webviewKey: harness.webviewKey,
      webviewLoaded,
      webviewAlive: harness.webviewAlive,
      webviewError,
    }
    if (!watching) {
      if (runtime.webviewWatch) {
        console.warn('[Harness] webview watchdog cancelled', context)
        clearTimeout(runtime.webviewWatch.timer)
        runtime.webviewWatch = null
      }
      return
    }
    if (runtime.webviewWatch?.key === webviewKey && runtime.webviewWatch.loaded === webviewLoaded)
      return
    if (runtime.webviewWatch) {
      clearTimeout(runtime.webviewWatch.timer)
    }
    const timeoutMs = webviewLoaded ? WEBVIEW_FRAME_GRACE_TIMEOUT : WEBVIEW_LOAD_TIMEOUT
    console.warn('[Harness] webview watchdog armed', { ...context, timeoutMs })
    runtime.webviewWatch = {
      key: webviewKey,
      loaded: webviewLoaded,
      timer: setTimeout(() => {
        if (harness.webviewKey !== webviewKey || harness.status !== 'ready' || !harness.serviceHealthy || harness.webviewAlive || harness.webviewError)
          return
        runtime.webviewWatch = null
        console.warn('[Harness] webview watchdog expired', {
          status: harness.status,
          serviceHealthy: harness.serviceHealthy,
          serviceRunning: harness.serviceRunning,
          webviewKey: harness.webviewKey,
          webviewLoaded: harness.webviewLoaded,
          webviewAlive: harness.webviewAlive,
          webviewError: harness.webviewError,
          timeoutMs,
        })
        harness.webviewLoaded = false
        harness.webviewError = true
      }, timeoutMs),
    }
  })
}
