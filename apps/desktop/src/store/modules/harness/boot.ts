import type { UnlistenFn } from '@tauri-apps/api/event'
import type { PolicyBlockedVersion } from '../preinstall'
import type { ReadinessProbeResult } from './readiness'
import type { HarnessStore } from './store-types'
import type {
  StartupError,
} from './types'
import i18next from 'i18next'
import semver from 'semver'
import { queryClient } from '@/config/client'
import { queryKeys } from '@/config/query-keys'
import { commands, events, unwrapIpc } from '@/ipc'
import { installPercent } from '@/utils/install-percent'

import { toast } from '@/utils/toast'
import { isHostedDocument, isHostedServiceDocument } from '@/utils/window-presentation'
import { harnessUpdater } from '../harness-updater'
import { parseBlockedRefusal } from '../plugins'
import { errorCode } from '../plugins/utils'
import { preinstall } from '../preinstall'
import { recovery } from '../recovery'
import { setting } from '../setting'
import {
  PLUGIN_ABSOLUTE_TIMEOUT,
  PLUGIN_ACTIVITY_CHECK_INTERVAL,
  PLUGIN_INACTIVITY_TIMEOUT,
  STARTUP_ABSOLUTE_TIMEOUT,
} from './constants'
import { waitForActivityTask } from './readiness'

import {
  initialInstaller,
  isVersionFailure,
  pluginVersionFailure,
  runtime,
  webviewReloadGate,
} from './store-state'
import {
  attachStartupDiagnostics,
  generateTimestampedUrl,
  pollHarnessReadiness,
  resetPortConflictRestarts,
  startupError,
} from './utils'

export const bootActions = {
  startup() {
    if (runtime.bootStarted)
      return
    runtime.bootStarted = true
    void this.initialize()
  },

  async initialize() {
    await Promise.all([
      recovery.listen(),
      this.listenInternalPhase(),
      this.listenProcessExit(),
      this.listenPluginBootFailure(),
    ])
    if (isHostedServiceDocument()) {
      // 文档即 DSH 时不走 boot，boot 收尾的更新检查也一并消失，核心新版因此
      // 一直推不出来（导航栏与设置页全靠 updateInfo 渲染入口）。这里补上同一步。
      await setting.refresh()
      if (setting.$state.installed)
        void harnessUpdater.checkForUpdate()
      return
    }
    await this.restoreRestartOperation()
    if (runtime.restartOperationId !== undefined && (runtime.restartPhase === 'leaving' || runtime.restartPhase === 'stopping')) {
      this.busyAction = 'restart'
      try {
        if (!await unwrapIpc(commands.resumeHarnessRestart(runtime.restartOperationId)))
          throw new Error('HARNESS_RESTART_RESUME_REJECTED')
        runtime.restartPhase = 'loading'
      }
      catch (error) {
        this.fail(String(error))
        return
      }
      finally {
        this.busyAction = null
      }
    }
    await this.boot()
  },

  /** 订阅当前持有的 Harness 根进程退出事件，及时撤下失效 webview。 */
  async listenInstallProgress(): Promise<UnlistenFn> {
    return events.installProgress.listen((e) => {
      const payload = e.payload
      const percentage = installPercent(payload.percentage, this.installer.percentage)
      if (percentage < this.installer.percentage)
        return
      const logs = payload.log
        ? [...this.installer.logs, payload.log].slice(-5)
        : this.installer.logs
      this.installer = {
        title: payload.title || this.installer.title,
        detail: payload.detail || this.installer.detail,
        percentage,
        logs,
      }
    })
  },

  /** 服务探测通过后的统一收尾；token 用于阻止旧启动流程覆盖新状态 */
  async completeReadiness(token: number, probe?: ReadinessProbeResult): Promise<boolean> {
    if (!Object.is(token, runtime.bootToken))
      return false

    // poll 通过与 ready 提交之间仍可能退出，因此提交窗口开启前复核一次 ownership；
    // 但不再为此重跑全量探测（实测 93 个 / 18MB / 311ms，纯粹推迟 webview 挂载）：
    // ownership 只取决于后端进程槽位与启动守卫，纯内存查询即可判定。上一轮 poll 已
    // 确认就绪，故只有 ownership 丢失才推翻结果，短暂 IPC 失败不降级。
    let ownershipFailure: string | null = null
    try {
      await unwrapIpc(commands.harnessOwnership())
    }
    catch (err) {
      ownershipFailure = String(err)
    }
    if (!Object.is(token, runtime.bootToken))
      return false
    if (ownershipFailure?.includes('HARNESS_NOT_OWNED')) {
      this.serviceRunning = false
      throw startupError('process-boot', ownershipFailure, 'exited')
    }

    const readyInfo = await unwrapIpc(commands.getRuntimeInfo())
    if (!Object.is(token, runtime.bootToken))
      return false

    this.serviceUrl = readyInfo.service_url
    this.webviewSrc = generateTimestampedUrl(readyInfo.service_url)
    this.frontendBootHtml = probe?.bootOrigin === readyInfo.service_url ? probe.bootHtml ?? null : null
    resetPortConflictRestarts()
    this.serviceHealthy = true
    this.serviceRunning = true
    this.status = 'ready'
    this.errorMsg = ''
    this.errorLogs = []
    this.pluginConflictHint = ''
    this.inotifyLimitHint = ''
    this.patchLayerHint = ''
    this.heapOomHint = ''
    preinstall.error = ''
    // 服务（重）启动成功：清空插件异常修复态（若曾进入），并重置已「暂不处理」的插件
    recovery.reset()
    webviewReloadGate.reset()
    if (runtime.webviewRefreshTimer !== undefined) {
      clearTimeout(runtime.webviewRefreshTimer)
      runtime.webviewRefreshTimer = undefined
    }
    // 服务（重）启动成功后，dsh 版本/端口/CLI 链接状态等运行时信息可能已变化
    // （典型：Harness 更新后旧版本缓存仍在，调试侧边栏需刷新页面才显示新版本）。
    // 使侧边栏相关查询缓存失效，重新打开/已挂载时自动拉取最新值。
    void queryClient.invalidateQueries({ queryKey: queryKeys.info })
    void queryClient.invalidateQueries({ queryKey: queryKeys.heapLimitInfo })
    void queryClient.invalidateQueries({ queryKey: queryKeys.cliStatus })
    // 档案/核心切换后重启：当前档案的插件列表、核心来源状态一并刷新
    void queryClient.invalidateQueries({ queryKey: queryKeys.plugins })
    void queryClient.invalidateQueries({ queryKey: queryKeys.profiles })
    void queryClient.invalidateQueries({ queryKey: queryKeys.cores })
    return true
  },

  /** 拉起服务并等待健康检查通过，通过后才允许挂载 webview */
  async launchAndWait(token?: number) {
    const launchToken = token ?? ++runtime.bootToken
    if (launchToken !== runtime.bootToken)
      return
    if (typeof token === 'undefined')
      this.resetFrontendPreload()
    this.frontendBootHtml = null
    this.status = 'ready'
    this.installer = initialInstaller
    this.errorMsg = ''
    this.errorLogs = []
    this.pluginConflictHint = ''
    this.inotifyLimitHint = ''
    this.patchLayerHint = ''
    this.heapOomHint = ''
    recovery.reset()
    this.serviceHealthy = false
    this.webviewLoaded = false
    this.webviewError = false
    this.webviewAliveKey = null
    this.startupPhase = 'process-boot'
    this.startupReason = i18next.t('status.loading_process')
    const mark = (stage: string) => {
      console.warn(`[Harness] launch stage: ${stage}`)
      if (typeof document !== 'undefined')
        document.documentElement.dataset.dshLaunch = stage
    }
    try {
      mark('launch-harness')
      await unwrapIpc(commands.launchHarness())
      if (launchToken !== runtime.bootToken)
        return
      mark('launched')
      this.serviceRunning = true
      this.startupPhase = 'process-boot'
      this.startupReason = i18next.t('status.loading_process')
      // 后端遇到端口占用时会自动递增并持久化端口，启动后重新读取真实地址。
      const runtimeInfo = await unwrapIpc(commands.getRuntimeInfo())
      if (launchToken !== runtime.bootToken)
        return
      this.serviceUrl = runtimeInfo.service_url
      this.webviewSrc = generateTimestampedUrl(runtimeInfo.service_url)

      mark('poll-readiness')
      const result = await pollHarnessReadiness(
        STARTUP_ABSOLUTE_TIMEOUT,
        () => launchToken === runtime.bootToken,
        (probe) => {
          if (probe.phase) {
            this.startupPhase = probe.phase
          }
          this.startupReason = probe.reason ?? ''
        },
      )
      if (launchToken !== runtime.bootToken) {
        return
      }
      if (!result.healthy) {
        const phase = result.phase ?? this.startupPhase
        const reason = result.reason ?? (this.startupReason || i18next.t('errors.no_readiness_reason'))
        if (result.notOwned) {
          this.serviceRunning = false
          throw startupError(phase, reason, 'exited')
        }
        if (result.timeout) {
          throw startupError(phase, reason, result.timeout)
        }
        throw startupError(phase, reason, 'failed')
      }
      // 服务已就绪后再取一次真实地址：`launch_harness` 可能因后端已在并发拉起
      // （auto_start）而提前返回，此刻端口若尚未落库，上面读到的 service_url 会是
      // 旧端口；健康检查通过意味着服务已在最终端口就绪，此时读取必然准确。
      // 避免 webview 挂载到一个无人监听的地址（表现为首次加载失败、刷新后恢复）。
      mark('readiness-ok')
      const readinessToken = launchToken
      runtime.readinessCommitToken = readinessToken
      try {
        const committed = await this.completeReadiness(readinessToken, result)
        mark('readiness-committed')
        return committed
      }
      finally {
        if (runtime.readinessCommitToken === readinessToken)
          runtime.readinessCommitToken = null
      }
    }
    catch (err) {
      mark(`failed:${String(err).slice(0, 80)}`)
      await this.failStartup(err, launchToken)
    }
  },

  /** 启动流程：检测环境/安装依赖 → 拉起服务 → 已安装时后台检查更新 */
  async boot() {
    console.warn('[Harness] boot() invoked', {
      href: typeof location === 'undefined' ? '' : location.href,
      hosted: isHostedDocument(),
      hostedService: isHostedServiceDocument(),
    })
    const token = ++runtime.bootToken
    const mark = (stage: string) => {
      console.warn(`[Harness] boot stage: ${stage}`)
      if (typeof document !== 'undefined')
        document.documentElement.dataset.dshBoot = stage
    }
    mark('begin')
    this.resetFrontendPreload()
    if (runtime.policyApprovalKey !== undefined) {
      toast.close(runtime.policyApprovalKey)
      runtime.policyApprovalKey = undefined
    }
    webviewReloadGate.reset()
    if (runtime.webviewRefreshTimer !== undefined) {
      clearTimeout(runtime.webviewRefreshTimer)
      runtime.webviewRefreshTimer = undefined
    }
    // 回到加载态：已安装时不再显示检测/启动界面，直接进入页面加载状态
    this.serviceHealthy = false
    this.webviewLoaded = false
    this.webviewError = false
    this.webviewAliveKey = null
    // 重新启动/进入启动流程时先退出上一轮的错误与修复态（重启可能由插件修复、
    // 配置切换触发），避免旧的「启动失败 / Preview」等信息在启动期间闪现。
    // 注意：保留 attempts 计数，连续失败仍能命中「频繁失败」提示。
    this.errorMsg = ''
    this.errorLogs = []
    this.pluginConflictHint = ''
    this.inotifyLimitHint = ''
    this.patchLayerHint = ''
    this.heapOomHint = ''
    recovery.clear()
    this.status = 'ready'
    let unlistenInstall: UnlistenFn | null = null
    let policyApproval: { versions: PolicyBlockedVersion[], profile: string } | undefined

    try {
      // 不应阻断启动流程，因此容错跳过。
      try {
        unlistenInstall = await this.listenInstallProgress()
      }
      catch (err) {
        console.error('[Harness] failed to listen install-progress:', err)
      }
      // 已安装过则跳过安装界面，避免每次启动都闪现"正在安装依赖..."
      // 设置由 setting store 持有（与 Rust 共享同一份 .store.dat）。必须先等水合
      // 完成再读，否则会把默认值当成真实安装状态：多跑一次安装，还漏掉更新检查。
      // 每次启动都做纯本地运行时检查：旧版本升级后 installed 仍为 true，但新版
      // 可能新增依赖（如 Windows 空白环境需要的 MinGit），必须进入幂等自愈。
      // 已全部就绪时不调用安装命令，因此不会联网，也不会闪现安装界面。
      if (!Object.is(token, runtime.bootToken))
        return
      const [runtimeInfo, , ready] = await Promise.all([
        unwrapIpc(commands.getRuntimeInfo()),
        setting.refresh(),
        unwrapIpc(commands.runtimeReady()),
      ])
      if (!Object.is(token, runtime.bootToken))
        return
      this.serviceUrl = runtimeInfo.service_url
      this.webviewSrc = generateTimestampedUrl(runtimeInfo.service_url)
      mark('runtime-info')
      mark('settings')
      // 取快照：后面的 `install_dependencies` 会把 installed 置位并广播，
      // 而本次 boot 的判断应当基于「启动开始时是否已安装」
      const config = { ...setting.$state }
      mark(`runtime-ready:${ready}`)
      const pkgRepairPending = ready && config.installed && config.core_asar === false
        ? await commands.pkgDirectoryRepairPending()
        : false
      if (!Object.is(token, runtime.bootToken))
        return
      if (!ready || !config.installed || pkgRepairPending) {
        if (!ready || pkgRepairPending) {
          this.status = 'installing'
          this.installer = { ...initialInstaller, title: i18next.t('status.installing') }
        }
        await unwrapIpc(commands.installDependencies())
        if (!Object.is(token, runtime.bootToken))
          return
      }

      // 内置插件自愈是独立、显式且有界的启动阶段。后端 heartbeat 只延长无活动
      // deadline，绝对上限不会延长；旧启动 token 失效时立即停止采纳结果。
      mark('install-deps')
      this.startupPhase = 'plugin-install'
      this.startupReason = i18next.t('status.loading_internal')
      runtime.pluginActivitySequence++
      runtime.pluginActivityReason = i18next.t('status.internal_waiting')
      // 直接用 runtime_info 携带的生效档案 id，避免启动期全量扫描所有档案目录。
      const installProfile = runtimeInfo.active_profile
      mark('profiles')
      try {
        const result = await waitForActivityTask({
          task: unwrapIpc(commands.ensureInternalPlugins()),
          getActivity: () => ({
            sequence: runtime.pluginActivitySequence,
            reason: runtime.pluginActivityReason,
          }),
          inactivityTimeoutMs: PLUGIN_INACTIVITY_TIMEOUT,
          absoluteTimeoutMs: PLUGIN_ABSOLUTE_TIMEOUT,
          intervalMs: PLUGIN_ACTIVITY_CHECK_INTERVAL,
          shouldContinue: () => Object.is(token, runtime.bootToken),
        })
        if (result.cancelled) {
          return
        }
        if (result.timeout) {
          try {
            await unwrapIpc(commands.cancelInternalPlugins())
          }
          catch (cancelError) {
            console.error('[Harness] failed to cancel timed-out internal plugin install:', cancelError)
            throw startupError('plugin-install', String(cancelError), 'failed')
          }
          console.warn('[Harness] internal plugin install timed out; continuing startup:', result.reason)
        }
      }
      catch (err) {
        if (err instanceof Error && (err as StartupError).phase) {
          throw err
        }
        if (!Object.is(token, runtime.bootToken))
          return
        const message = err instanceof Error ? err.message : String(err)
        if (isVersionFailure(err))
          throw err
        if ([
          'PNPM_PROBE_TREE_CLEANUP_FAILED:',
          'PNPM_PROBE_CLEANUP_',
          'PLUGIN_PROCESS_',
          'PREINSTALL_WAIT:',
          'INTERNAL_PLUGIN_PROCESS_REAP_TIMEOUT:',
          'INTERNAL_PLUGIN_ENSURE_DROPPED:',
        ].some(prefix => message.startsWith(prefix))) {
          throw startupError('plugin-install', message, 'failed')
        }
        const policyMessage = message.replace(/^INTERNAL_PLUGIN_INSTALL_FAILED: /, '')
        if (errorCode(err) === 'PLUGIN_POLICY_BLOCKED') {
          const refusal = !policyMessage.includes('\n') ? parseBlockedRefusal(err) : null
          if (refusal?.kind !== 'policy' || !Array.isArray(refusal.versions)
            || !refusal.versions.every(item => typeof item.name === 'string' && item.name.trim() !== ''
              && typeof item.version === 'string' && semver.valid(item.version))) {
            throw startupError('plugin-install', message, 'failed')
          }
          const profiles = await unwrapIpc(commands.getProfiles())
          if (!Object.is(token, runtime.bootToken))
            return
          const profile = profiles.find(item => item.active)?.id
          if (!installProfile || profile !== installProfile)
            throw startupError('plugin-install', message, 'failed')
          policyApproval = { versions: refusal.versions, profile }
        }
        else {
          console.warn('[Harness] internal plugin install failed; continuing startup:', err)
        }
      }
      // 预装插件引导：首次安装、老版本升级（无指纹基线）或清单 plugins 节
      // 内容变更（社区新增推荐插件）时重新进入预设流程，装完/跳过后才拉起服务。
      // 清单随安装包发布、每次安装被强制覆盖，旧内容不可比对，
      // 由 Rust 侧记录内容指纹到 app-data（.store.dat），启动时比对是否有变更。
      mark('internal-plugins')
      const preinstallPending = await unwrapIpc(commands.getPreinstallPending())
      if (!Object.is(token, runtime.bootToken))
        return
      mark(`preinstall-pending:${preinstallPending}`)
      if (preinstallPending) {
        this.status = 'preinstall'
        preinstall.isFirstTime = true
        await preinstall.load()
        mark('preinstall-loaded')
        return
      }

      mark('launch')
      const launched = await this.launchAndWait(token)
      if (!launched || token !== runtime.bootToken)
        return
        // 已安装时后台静默检查新版，发现后提示用户
      if (config.installed) {
        void harnessUpdater.checkForUpdate()
      }
    }
    catch (err) {
      if (!Object.is(token, runtime.bootToken))
        return
      console.error('[Harness] startup failed:', err)
      await this.failStartup(err, token)
    }
    finally {
      unlistenInstall?.()
      if (policyApproval && token === runtime.bootToken) {
        const { versions, profile } = policyApproval
        let granting = false
        const key = toast(i18next.t('plugins.blocked_policy_title', { name: versions.map(item => item.name).join('、') }), {
          variant: 'warning',
          timeout: 0,
          sticky: true,
          description: i18next.t('plugins.blocked_policy_desc', { blocked: versions.map(item => `${item.name}@${item.version}`).join('、') }),
          actionProps: {
            children: i18next.t('buttons.authorize'),
            onPress: async () => {
              if (granting || token !== runtime.bootToken || this.busyAction || preinstall.installing)
                return
              granting = true
              try {
                const profiles = await unwrapIpc(commands.getProfiles())
                if (token !== runtime.bootToken || profiles.find(item => item.active)?.id !== profile) {
                  toast.close(key)
                  return
                }
                if (!await preinstall.allowPolicyVersions(versions, profile)) {
                  toast(i18next.t('plugins.authorize_failed'), { variant: 'danger', description: preinstall.error })
                  return
                }
                toast.close(key)
                if (Object.is(token, runtime.bootToken))
                  await this.restart()
              }
              catch (error) {
                toast(i18next.t('plugins.authorize_failed'), { variant: 'danger', description: String(error) })
              }
              finally {
                granting = false
              }
            },
          },
        })
        runtime.policyApprovalKey = key
      }
    }
  },

  /** 进入安装态（手动更新前复用，标题区分"安装/更新"） */
  prepareInstall(title: string) {
    this.status = 'installing'
    this.installer = { ...initialInstaller, title }
  },

  async failStartup(err: unknown, token: number) {
    const current = () => Object.is(token, runtime.bootToken)
    if (!current())
      return
    const message = err instanceof Error ? (err as StartupError).lastReason || err.message : String(err)
    if (isVersionFailure(err)) {
      await recovery.reviewStartupRecovery([message], current)
      if (current())
        this.fail(pluginVersionFailure(err))
      return
    }
    const error = await attachStartupDiagnostics(err, message.includes('HARNESS_NOT_OWNED') || message.includes('Harness exited early'))
    if (!current())
      return
    const lines = [...message.split('\n'), ...(error.logLines ?? error.logs ?? [])]
    await recovery.reviewStartupRecovery(lines, current)
    if (current())
      this.fail(error.message, error.logs, error.pluginConflictHint, error.inotifyLimitHint, this.serviceRunning, error.patchLayerHint, error.heapOomHint)
  },

  /** 进入错误态（供本模块与 harness-updater 模块共用） */
  fail(message?: string, logs?: string[], pluginConflictHint?: string, inotifyLimitHint?: string, keepServiceRunning = false, patchLayerHint?: string, heapOomHint?: string) {
    // 空消息会让错误页只剩一个空白面板，用户与 E2E 都无从判断发生了什么。
    this.errorMsg = (message ?? '').trim() === '' ? 'errors.unknown_startup_failure' : (message ?? '')
    this.errorLogs = logs ?? []
    this.pluginConflictHint = pluginConflictHint ?? ''
    this.inotifyLimitHint = inotifyLimitHint ?? ''
    this.patchLayerHint = patchLayerHint ?? ''
    this.heapOomHint = heapOomHint ?? ''
    this.status = 'error'
    this.serviceRunning = keepServiceRunning
    if (runtime.restartOperationId !== undefined)
      void this.finishRestartOperation('error')
  },

} satisfies ThisType<HarnessStore>
