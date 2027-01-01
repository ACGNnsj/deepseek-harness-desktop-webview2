import type { HarnessStore } from './store-types'
import type {
  HarnessProcessExitedPayload,
  InternalPluginsPhasePayload,
  PatchRepairAction,
} from './types'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import i18next from 'i18next'
import { commands, events, unwrapIpc } from '@/ipc'

import { isHostedServiceDocument } from '@/utils/window-presentation'
import { recovery } from '../recovery'

import { isNativeCrashCode, runtimeExitMessageKey, shouldAcceptRuntimeExit } from './runtime'

import {
  PATCH_REPAIR_LOG,
  runtime,
  webviewReloadGate,
} from './store-state'
import {
  attachStartupDiagnostics,
  checkHealthViaProxy,
  consumePortConflictRestart,
  internalPluginReason,
  notifyPatchEntryStrip,
  notifyPatchQuarantine,
} from './utils'

export const recoveryActions = {
  async listenProcessExit() {
    try {
      await events.harnessProcessExited.listen((event) => {
        void this.handleProcessExit(event.payload)
      })
    }
    catch (err) {
      console.error('[Harness] failed to listen harness-process-exited:', err)
    }
  },

  /**
   * 订阅内嵌 guest 上报的启动失败卡片：`plugin_boot.js.inc` 把上游失败页逐项发出，
   * 壳层据此走与「文档即 DSH」相同的恢复流程。`dsh://` 事件按窗口投递，必须显式
   * 声明目标窗口，否则收不到。
   */
  async listenPluginBootFailure() {
    try {
      await listen<{ label?: string, detail?: string }>('dsh://plugin-boot:failed', ({ payload }) => {
        if (payload?.detail === undefined || payload.detail === '')
          return
        void this.handleWebviewBootFailure(payload.detail)
      }, { target: { kind: 'Window', label: getCurrentWindow().label } })
    }
    catch (err) {
      console.error('[Harness] failed to listen dsh://plugin-boot:failed:', err)
    }
  },

  /**
   * 处理运行期退出：先通过 ownership-aware 健康代理确认事件仍属于当前代，
   * 避免延迟事件覆盖已重启的新进程；确认后使旧启动链失效并展示可重试错误页。
   */
  async handleProcessExit(payload: HarnessProcessExitedPayload) {
    const observedToken = runtime.bootToken
    if (!shouldAcceptRuntimeExit({
      serviceHealthy: this.serviceHealthy,
      serviceRunning: this.serviceRunning,
      launching: this.launching,
      readinessCommitPending: runtime.readinessCommitToken === observedToken,
      busyAction: this.busyAction,
      observedToken,
      currentToken: runtime.bootToken,
      notOwned: true,
    })) {
      return
    }

    if (isHostedServiceDocument()) {
      try {
        if (await unwrapIpc(commands.getRemoteShellState()) !== null)
          return
      }
      catch (err) {
        console.warn('[Harness] failed to query remote shell state during exit handling:', err)
      }
    }

    const probe = await checkHealthViaProxy()
    if (!shouldAcceptRuntimeExit({
      serviceHealthy: this.serviceHealthy,
      serviceRunning: this.serviceRunning,
      launching: this.launching,
      readinessCommitPending: runtime.readinessCommitToken === observedToken,
      busyAction: this.busyAction,
      observedToken,
      currentToken: runtime.bootToken,
      notOwned: probe.notOwned,
    })) {
      return
    }

    const exitToken = ++runtime.bootToken
    this.processGeneration++
    this.resetFrontendPreload()
    const message = i18next.t(runtimeExitMessageKey(payload.exitCode), {
      code: payload.exitCode,
    })
    let exitDetail = '(exit code unavailable)'
    if (payload.exitCode != null)
      exitDetail = `(exit code ${payload.exitCode})`
    console.warn(
      `[Harness] owned process ${payload.pid} exited unexpectedly`,
      exitDetail,
    )
    webviewReloadGate.reset()
    if (runtime.webviewRefreshTimer !== undefined) {
      clearTimeout(runtime.webviewRefreshTimer)
      runtime.webviewRefreshTimer = undefined
    }
    this.serviceHealthy = false
    this.webviewLoaded = false
    this.webviewError = false
    this.webviewAliveKey = null

    const error = await attachStartupDiagnostics(new Error(message), true)
    if (exitToken !== runtime.bootToken)
      return
    await this.refreshStartupDiagnostics()
    if (exitToken !== runtime.bootToken)
      return
      // 端口被占用而崩：重启换一个端口即可自愈，不该停在错误页等用户点重试。
    if (consumePortConflictRestart(error.logLines ?? [])) {
      console.warn('[Harness] port in use; restarting to pick another port')
      await this.boot()
      return
    }

    this.fail(message)
    if (isNativeCrashCode(payload.exitCode)) {
      // ponytail: 原生访问冲突不写日志，服务端日志尾无法指认插件；保留既有弹窗只会误伤健康插件（#279）
      recovery.clear()
    }
    else {
      await recovery.reviewStartupRecovery(
        error.logLines ?? error.logs ?? [],
        () => exitToken === runtime.bootToken,
      )
      if (exitToken !== runtime.bootToken)
        return
    }
    this.fail(
      error.message,
      error.logs,
      error.pluginConflictHint,
      error.inotifyLimitHint,
      undefined,
      error.patchLayerHint,
      error.heapOomHint,
    )
  },

  /**
   * 订阅后端「内置插件核对阶段」推送：`internal-plugins-phase` 事件
   * （loading / progress / done），加载屏据此在「Loading internal plugins…」与
   * 「Loading plugins…」之间切换。事件在服务启动前发出，健康轮询期间到达。
   */
  async listenInternalPhase() {
    try {
      await events.internalPluginsPhase.listen((event) => {
        const payload = event.payload as unknown as InternalPluginsPhasePayload
        runtime.pluginActivitySequence++
        runtime.pluginActivityReason = internalPluginReason(payload, runtime.pluginActivityReason, key => i18next.t(key))
        if (payload.phase !== 'done') {
          this.startupPhase = 'plugin-install'
          this.startupReason = runtime.pluginActivityReason
        }
      })
    }
    catch (err) {
      console.error('[Harness] failed to listen internal-plugins-phase:', err)
    }
  },

  /** 刷新 webview：清除加载态并延迟重新挂载 */
  async quarantineBrokenPatchLayers() {
    await this.runPatchRepair('quarantine', async () => {
      const report = await unwrapIpc(commands.quarantineBrokenPatchLayers())
      notifyPatchQuarantine(report)
    })
  },

  /**
   * 移除补丁层里解析不到包的 insert 条目并重启：错误页在「补丁层引用了未安装的
   * 包」时的专用恢复入口（与语法错误的「隔离」入口互斥，见 setup.tsx）。
   *
   * 判定与启动前预检完全一致，只剥离悬空条目——同一条目里的其它 insert、其它
   * 条目与其它配置原样保留，因此不会顺手删掉还能用的插件。改写前先把原文件备份
   * 成 `.bak-<时间戳>`，结果用 toast 告知备份路径。
   */
  async stripUnresolvedPatchEntries() {
    await this.runPatchRepair('strip', async () => {
      const report = await unwrapIpc(commands.stripUnresolvedPatchEntries())
      notifyPatchEntryStrip(report)
    })
  },

  /**
   * 补丁层修复动作的共用骨架：在第一个 await 之前就占住忙态并推进 runtime.bootToken。
   * 修复本身可能耗到秒级，这期间退出处理器的自动恢复若照常判定，就会把用户刚
   * 点下的这次修复覆盖掉（它自己随后也要重启）；推进令牌让在飞的启动链与自动
   * 恢复一次性作废。忙态在交给 restart 之前释放——restart 自己会重新占住它。
   */
  async runPatchRepair(action: PatchRepairAction, repair: () => Promise<void>) {
    if (this.busyAction)
      return
    const token = ++runtime.bootToken
    this.resetFrontendPreload()
    this.busyAction = 'repair'
    try {
      await repair()
    }
    catch (err) {
      console.error(action === 'quarantine' ? PATCH_REPAIR_LOG.quarantine : PATCH_REPAIR_LOG.strip, err)
      const error = await attachStartupDiagnostics(err)
      if (token !== runtime.bootToken)
        return
      this.fail(
        error.message,
        error.logs,
        error.pluginConflictHint,
        error.inotifyLimitHint,
        undefined,
        error.patchLayerHint,
      )
      return
    }
    finally {
      this.busyAction = null
    }
    if (token !== runtime.bootToken)
      return
    await this.restart()
  },

  async refreshStartupDiagnostics() {
    const token = runtime.bootToken
    try {
      const diagnostics = await commands.getStartupDiagnostics()
      if (token === runtime.bootToken)
        this.startupDiagnostics = diagnostics
    }
    catch (err) {
      console.error('[Harness] failed to read startup diagnostics:', err)
      if (token === runtime.bootToken)
        this.startupDiagnostics = null
    }
  },

  async recoverWithFallbackCore() {
    if (this.busyAction)
      return
    const fallback = this.startupDiagnostics?.fallbackCore
    if (!fallback)
      return
    this.busyAction = 'start'
    this.startupRecoveryError = ''
    try {
      await unwrapIpc(commands.setActiveCore(fallback.id))
    }
    catch (err) {
      this.startupRecoveryError = err instanceof Error ? err.message : String(err)
      this.busyAction = null
      return
    }
    try {
      await this.boot()
    }
    finally {
      this.busyAction = null
    }
  },

  /** 停止服务并回到停止态界面 */
} satisfies ThisType<HarnessStore>
