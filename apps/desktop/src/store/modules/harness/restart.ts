import type { HarnessStore } from './store-types'

import i18next from 'i18next'
import { hooks } from '@/config/hooks'
import { commands, unwrapIpc } from '@/ipc'
import { toast } from '@/utils/toast'
import { isHostedServiceDocument } from '@/utils/window-presentation'
import { recovery } from '../recovery'

import {
  finishRestartFlight,
  restartFlight,
  restoreRestartFlight,
  runtime,
} from './store-state'

export const restartActions = {
  restoreRestartOperation(): Promise<boolean> {
    return restoreRestartFlight.run(async () => {
      if (typeof runtime.restartOperationId === 'string')
        return true
      try {
        const operation = await unwrapIpc(commands.getHarnessRestart())
        if (typeof runtime.restartOperationId === 'string')
          return true
        if (!operation)
          return false
        runtime.restartOperationId = operation.id
        runtime.restartPhase = operation.phase
        this.restartPending = true
        return true
      }
      catch (error) {
        console.error('[Harness] restore restart operation failed:', error)
        return false
      }
    })
  },

  completeRestartDocument(): Promise<boolean> {
    return this.finishRestartOperation('success')
  },

  /** 只收尾原生重启操作：失败详情由错误页（`fail()` 已置 error 态）承载，再弹同文 toast 只会重复遮屏（#1707）。 */
  finishRestartOperation(outcome: 'success' | 'error'): Promise<boolean> {
    return finishRestartFlight.run(async () => {
      await this.restoreRestartOperation()
      const id = runtime.restartOperationId
      if (id === undefined)
        return false
      try {
        const accepted = await unwrapIpc(commands.finishHarnessRestart(id, outcome))
        if (!accepted || runtime.restartOperationId !== id)
          return false
        runtime.restartOperationId = undefined
        this.restartPending = false
      }
      catch (error) {
        console.error('[Harness] settle restart operation failed:', error)
        return false
      }
      return true
    })
  },

  async switchProfile(id: string) {
    if (this.busyAction)
      return
    this.busyAction = 'start'
    ++runtime.bootToken
    this.resetFrontendPreload()
    const healthy = this.serviceHealthy
    this.serviceHealthy = false
    try {
      await unwrapIpc(commands.setActiveProfile(id))
    }
    catch (error) {
      this.serviceHealthy = healthy
      this.busyAction = null
      throw error
    }
    try {
      this.serviceRunning = false
      void hooks['config.dialog.hidden'].trigger()
      await this.boot()
    }
    finally {
      this.busyAction = null
    }
  },

  /** 重启服务：先强杀再拉起，最终回到就绪/错误态 */
  restart(): Promise<void> {
    return restartFlight.run(async () => {
      if (this.busyAction)
        return
      this.busyAction = 'restart'
      const previouslyHealthy = this.serviceHealthy
      this.serviceHealthy = false
      try {
        const operation = await unwrapIpc(commands.beginHarnessRestart())
        runtime.restartOperationId = operation.id
        this.restartPending = true
      }
      catch (error) {
        this.busyAction = null
        this.serviceHealthy = previouslyHealthy
        toast(i18next.t('messages.harness_restart_failed'), {
          placement: 'bottom end',
          variant: 'danger',
          description: String(error),
        })
        return
      }
      ++runtime.bootToken
      this.resetFrontendPreload()
      // 重启旧进程前先撤下旧 webview；这样延迟到达的旧进程退出事件不会被
      // 误当成新一代启动失败。新进程通过 completeReadiness 后再恢复 healthy。
      this.serviceHealthy = false
      this.webviewLoaded = false
      this.webviewError = false
      // 手动重启（含修复界面上的「重启 Harness」）：先退出恢复态，
      // 若重启仍失败，boot 的 catch 会重新定位问题插件并再次弹出。
      recovery.hide()
      const leaving = isHostedServiceDocument()
      try {
        void hooks['config.dialog.hidden'].trigger()
        if (!await unwrapIpc(commands.prepareHarnessRestart(runtime.restartOperationId)))
          throw new Error('HARNESS_RESTART_PREPARE_REJECTED')
        if (leaving)
          return
        if (!await unwrapIpc(commands.resumeHarnessRestart(runtime.restartOperationId)))
          throw new Error('HARNESS_RESTART_RESUME_REJECTED')
        runtime.restartPhase = 'loading'
        this.serviceRunning = false
        await this.boot()
      }
      catch (error) {
        this.fail(String(error), undefined, undefined, undefined, this.serviceRunning)
      }
      finally {
        if (!leaving || this.status === 'error')
          this.busyAction = null
      }
    })
  },

  /**
   * 隔离解析不了的补丁层（当前档案层 + home 层）并重启：错误页在补丁层语法
   * 错误时的专用恢复入口，让用户留在自己的档案里恢复，不切档案、不动插件。
   * 补丁文件只改名保存为 `.broken-<时间戳>` 备份，修好语法后改回原名即可恢复。
   */
  async shutdown() {
    if (this.busyAction)
      return
    this.busyAction = 'shutdown'
    ++runtime.bootToken
    this.resetFrontendPreload()
    // 停止服务后应用回到「已停止」态，配置弹窗已无意义，与 restart 一致地关闭它
    void hooks['config.dialog.hidden'].trigger()
    try {
      await unwrapIpc(commands.shutdownHarness())
    }
    catch (err) {
      console.error('[Harness] shutdown failed:', err)
    }
    finally {
      this.busyAction = null
    }
    this.serviceRunning = false
    this.status = 'error'
    this.errorMsg = i18next.t('ui.stopped')
    this.errorLogs = []
    this.pluginConflictHint = ''
    this.inotifyLimitHint = ''
    this.patchLayerHint = ''
    this.heapOomHint = ''
    this.startupDiagnostics = null
    this.startupRecoveryError = ''
    this.launching = false
    recovery.reset()
  },

  /** 在系统浏览器中打开服务地址 */
} satisfies ThisType<HarnessStore>
