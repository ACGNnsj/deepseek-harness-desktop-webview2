import type { StartupPhase } from './readiness'
import type {
  InstallerState,
  PatchRepairAction,
} from './types'
import i18next from 'i18next'
import { parseBlockedRefusal } from '../plugins'
import { errorCode } from '../plugins/utils'
import {
  WEBVIEW_RELOAD_MAX_ATTEMPTS,
} from './constants'
import { BoundedReloadGate, SingleFlight } from './readiness'

/** 启动阶段 → 加载文案 i18n 键（webview 的 Loadable 副标题） */
export const STARTUP_STATUS_KEYS: Record<StartupPhase, string> = {
  'plugin-install': 'status.loading_internal',
  'process-boot': 'status.loading_process',
  'client-modules': 'status.loading_client_modules',
}

/** 补丁层修复动作的失败日志前缀（保留各入口原有的可检索文案） */
export const PATCH_REPAIR_LOG: Record<PatchRepairAction, string> = {
  quarantine: '[Harness] quarantine broken patch layers failed:',
  strip: '[Harness] strip unresolved patch entries failed:',
}

export const initialInstaller: InstallerState = {
  title: '',
  detail: '',
  percentage: 0,
  logs: [],
}

export const restartFlight = new SingleFlight<void>()
export const webviewReloadGate = new BoundedReloadGate(WEBVIEW_RELOAD_MAX_ATTEMPTS)
export const restoreRestartFlight = new SingleFlight<boolean>()
export const finishRestartFlight = new SingleFlight<boolean>()

export const VERSION_FAILURE = /^(?:INTERNAL_PLUGIN_INSTALL_FAILED: )*PLUGIN_VERSION_INCOMPATIBLE:/

export function isVersionFailure(error: unknown): boolean {
  if (errorCode(error) === 'PLUGIN_VERSION_INCOMPATIBLE')
    return true
  const detail = typeof error === 'object' && error !== null
    ? (error as { detail?: unknown }).detail
    : null
  if (detail && typeof detail === 'object' && 'PLUGIN_VERSION_INCOMPATIBLE' in detail)
    return true
  return VERSION_FAILURE.test(error instanceof Error ? error.message : String(error))
}

export function pluginVersionFailure(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error)
  const refusal = parseBlockedRefusal(error)
  if (refusal?.kind !== 'incompatible' || !Array.isArray(refusal.versions)
    || !refusal.versions.every(item => [item.name, item.version, item.runtime_version].every(value => typeof value === 'string' && value.trim()))) {
    return message
  }
  return refusal.versions.map(({ name, version, runtime_version }) => {
    const title = i18next.t('plugins.blocked_incompatible_title', { name: `${name}@${version}` })
    return `${title} (dsh ${runtime_version})`
  }).join('\n')
}

export const runtime = {
  /** 启动流程令牌：boot 并发/重复调用时只采纳最后一次的结果 */
  bootToken: 0,
  launchAttempt: 0,
  /** 最终健康复核到 ready 提交之间的启动代；退出事件可使该提交失效。 */
  readinessCommitToken: null as number | null,
  /** 首次自动启动去重（React StrictMode 会重复挂载 effect） */
  bootStarted: false,
  /** 看门狗计时器与是否正在观察的那一代 webview 状态 */
  webviewWatch: null as { key: number, loaded: boolean, timer: ReturnType<typeof setTimeout> } | null,
  webviewRefreshTimer: undefined as ReturnType<typeof setTimeout> | undefined,
  policyApprovalKey: undefined as string | undefined,
  restartOperationId: undefined as string | undefined,
  restartPhase: undefined as 'leaving' | 'stopping' | 'loading' | undefined,
  pluginActivitySequence: 0,
  pluginActivityReason: '',
}
