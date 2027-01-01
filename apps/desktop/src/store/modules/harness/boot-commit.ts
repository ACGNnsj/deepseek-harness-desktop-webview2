import type { ReadinessProbeResult } from './readiness'
import type { HarnessStore } from './store-types'
import { queryClient } from '@/config/client'
import { queryKeys } from '@/config/query-keys'
import { commands, unwrapIpc } from '@/ipc'
import { preinstall } from '../preinstall'
import { recovery } from '../recovery'
import { runtime, webviewReloadGate } from './store-state'
import {
  generateTimestampedUrl,
  resetPortConflictRestarts,
  startupError,
} from './utils'

/** 统一清空上一轮启动或运行期残留的诊断提示与日志，避免新启动期间闪现旧错误。 */
export function clearBootDiagnostics(store: Pick<
  HarnessStore,
  'errorMsg' | 'errorLogs' | 'pluginConflictHint' | 'inotifyLimitHint' | 'patchLayerHint' | 'heapOomHint'
>) {
  store.errorMsg = ''
  store.errorLogs = []
  store.pluginConflictHint = ''
  store.inotifyLimitHint = ''
  store.patchLayerHint = ''
  store.heapOomHint = ''
}

function invalidateReadyQueries() {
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
}

/** 服务探测通过后的统一收尾；token 用于阻止旧启动流程覆盖新状态。 */
export async function commitReadiness(
  store: HarnessStore,
  token: number,
  probe?: ReadinessProbeResult,
): Promise<boolean> {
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
    store.serviceRunning = false
    throw startupError('process-boot', ownershipFailure, 'exited')
  }

  const readyInfo = await unwrapIpc(commands.getRuntimeInfo())
  if (!Object.is(token, runtime.bootToken))
    return false

  store.serviceUrl = readyInfo.service_url
  store.webviewSrc = generateTimestampedUrl(readyInfo.service_url)
  store.frontendBootHtml = probe?.bootOrigin === readyInfo.service_url ? probe.bootHtml ?? null : null
  resetPortConflictRestarts()
  store.serviceHealthy = true
  store.serviceRunning = true
  store.status = 'ready'
  clearBootDiagnostics(store)
  preinstall.error = ''
  // 服务（重）启动成功：清空插件异常修复态（若曾进入），并重置已「暂不处理」的插件
  recovery.reset()
  webviewReloadGate.reset()
  if (runtime.webviewRefreshTimer !== undefined) {
    clearTimeout(runtime.webviewRefreshTimer)
    runtime.webviewRefreshTimer = undefined
  }
  invalidateReadyQueries()
  return true
}
