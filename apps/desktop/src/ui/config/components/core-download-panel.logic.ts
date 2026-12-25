import type { TFunction } from 'i18next'
import type { DependenciesRootProgress, HarnessCore } from '@/types'
import { store } from '@/store'
import { formatBytes } from '@/utils/format-bytes'
import { displayVersion } from './core-version-list.logic'

/** 迁移进度面板保留的日志行数 */
export const PROGRESS_LOG_LIMIT = 8

/** 把进度载荷翻成一行日志 */
export function describeDepsProgress(payload: DependenciesRootProgress, t: TFunction<'translation', undefined>): string {
  if (payload.phase === 'scan')
    return t('core.deps_root_phase_scan')
  if (payload.phase === 'copy')
    return t('core.deps_root_phase_copy', { files: payload.copiedFiles, total: payload.totalFiles, bytes: formatBytes(payload.copiedBytes) })
  if (payload.phase === 'verify')
    return t('core.deps_root_phase_verify')
  if (payload.phase === 'finalize')
    return t('core.deps_root_phase_finalize')
  return t('core.deps_root_phase_done')
}

export function appendDepsLog(prev: string[], payload: DependenciesRootProgress, t: TFunction<'translation', undefined>): string[] {
  return [...prev, describeDepsProgress(payload, t)].slice(-PROGRESS_LOG_LIMIT)
}

export function depsProgressPercentage(progress: DependenciesRootProgress | null): number | undefined {
  return progress !== null && progress.totalBytes > 0
    ? (progress.copiedBytes / progress.totalBytes) * 100
    : undefined
}

/** 下载入口：核心列表与进度日志分离，触发后由 store 接管下载/安装流程 */
export function startCoreDownload(core: HarnessCore, coreAsar: boolean, onError: (error: unknown) => void): void {
  store.coreDownload.start(core.tag, displayVersion(core), coreAsar).catch(onError)
}
