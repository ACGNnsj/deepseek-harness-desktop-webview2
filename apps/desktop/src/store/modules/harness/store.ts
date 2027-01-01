import type { StartupPhase } from './readiness'
import type { SetupStatus, SidebarBusyAction, StartupDiagnostics } from './types'
import i18next from 'i18next'
import { defineStore } from 'valtio-define'
import { commands, unwrapIpc } from '@/ipc'
import { toast } from '@/utils/toast'
import { bootActions } from './boot'
import { recoveryActions } from './recovery'
import { restartActions } from './restart'
import { initialInstaller, STARTUP_STATUS_KEYS } from './store-state'
import { installWebviewWatchdog, webviewActions } from './webview'

/**
 * 桌面外壳核心业务模块：安装/启动流程、服务生命周期与 webview 状态。
 *
 * 领域实现拆分到 `boot.ts` / `restart.ts` / `recovery.ts` / `webview.ts`，
 * 跨领域会话变量集中在 `store-state.ts`；本文件只保留状态、计算属性、
 * 薄门面与看门狗注册，对外导出的 `harness` 方法签名与状态字段完全不变。
 */
export const harness = defineStore({
  state: () => ({
    status: 'ready' as SetupStatus,
    installer: initialInstaller,
    errorMsg: '',
    errorLogs: [] as string[],
    pluginConflictHint: '',
    inotifyLimitHint: '',
    patchLayerHint: '',
    heapOomHint: '',
    startupDiagnostics: null as StartupDiagnostics | null,
    startupRecoveryError: '',
    launching: false,
    serviceUrl: 'http://127.0.0.1:3080',
    webviewSrc: '',
    frontendGeneration: 0,
    frontendBootHtml: null as string | null,
    webviewLoaded: false,
    webviewError: false,
    webviewAliveKey: null as number | null,
    webviewKey: 0,
    processGeneration: 0,
    restartPending: false,
    serviceHealthy: false,
    serviceRunning: false,
    startupPhase: 'plugin-install' as StartupPhase,
    startupReason: '',
    busyAction: null as SidebarBusyAction,
  }),
  getters: {
    /** 当前启动阶段对应的加载文案 i18n 键 */
    startupStatusKey(): string {
      return STARTUP_STATUS_KEYS[this.startupPhase]
    },
    /** 服务健康但 webview 加载失败：页面覆盖层展示重试入口 */
    showWebviewError(): boolean {
      return this.serviceHealthy && this.webviewError
    },
    /** 当前这一代 webview 是否已自报承载 dsh 文档（重挂即失效，见 `webviewAliveKey`） */
    webviewAlive(): boolean {
      return this.webviewAliveKey === this.webviewKey
    },
    /**
     * 内嵌页面加载失败的补充说明：服务已就绪却没有任何帧内消息，说明帧里根本没
     * 起来 dsh 页面（典型是一张浏览器内部错误页），而不是服务没跑起来。
     */
    webviewErrorHint(): string {
      return this.webviewAlive ? '' : i18next.t('ui.webview_unreachable_hint')
    },
  },
  actions: {
    ...webviewActions,
    ...restartActions,
    ...bootActions,
    ...recoveryActions,

    /** 在系统浏览器中打开服务地址 */
    async openBrowser() {
      if (this.busyAction)
        return
      this.busyAction = 'openBrowser'
      try {
        await unwrapIpc(commands.openInBrowser())
      }
      catch (err) {
        console.error('[Harness] open in browser failed:', err)
        toast(i18next.t('messages.open_link_failed'), { variant: 'danger' })
      }
      finally {
        this.busyAction = null
      }
    },
  },
})

installWebviewWatchdog(harness)
