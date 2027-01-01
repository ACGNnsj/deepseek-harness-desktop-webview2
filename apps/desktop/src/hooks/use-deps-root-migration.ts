import type { QueryClient } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import type { DependenciesRootProgress } from '@/types'
import { useMutation } from '@tanstack/react-query'
import { useState } from 'react'
import { queryKeys } from '@/config/query-keys'
import { useTypedListen } from '@/hooks/use-listen'
import { commands, events, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { appendDepsLog, depsProgressPercentage } from '@/ui/config/components/core-download-panel.logic'
import { formatBytes } from '@/utils/format-bytes'
import { silence } from '@/utils/silence'
import { toast } from '@/utils/toast'

interface DepsRootMigrationOptions {
  t: TFunction
  busy: boolean
  depsRootPath: string
  queryClient: QueryClient
  invalidate: () => void
  openDialog: (props: {
    status: 'warning'
    title: string
    description: string
    confirmText: string
  }) => Promise<unknown>
  reportError: (context: string) => (error: unknown) => void
}

/** 依赖根目录选择、空间预检、迁移执行与进度事件流。 */
export function useDepsRootMigration({
  t,
  busy,
  depsRootPath,
  queryClient,
  invalidate,
  openDialog,
  reportError,
}: DepsRootMigrationOptions) {
  /** 依赖根迁移进度（事件推送；迁移结束由 onSuccess/onError 清空） */
  const [depsProgress, setDepsProgress] = useState<DependenciesRootProgress | null>(null)
  const [depsLogs, setDepsLogs] = useState<string[]>([])

  const migrateDepsRoot = useMutation({
    mutationFn: async (path: string) => {
      // 阶段 A: 预检目标（体积 / 空间 / 合法性），不合格时不必搬
      const plan = await unwrapIpc(commands.previewDependenciesRootMigration(path))
      if (!plan.enoughSpace) {
        throw new Error(t('core.deps_root_no_space', {
          needed: formatBytes(plan.totalBytes),
          free: formatBytes(plan.targetFreeBytes),
        }))
      }
      // 阶段 B: 停服 + 复制校验 + 记录新根 + 旧根改名（后端命令内部完成）
      return unwrapIpc(commands.migrateDependenciesRoot(path))
    },
    onSuccess: () => {
      setDepsProgress(null)
      setDepsLogs([])
      queryClient.invalidateQueries({ queryKey: queryKeys.dependenciesRoot }).catch(reportError('[ConfigCore] invalidate dependencies root failed:'))
      invalidate()
      toast(t('core.deps_root_migrated_toast'), { variant: 'success' })
      store.harness.restart().catch(reportError('[ConfigCore] harness restart failed:'))
    },
    onError: (err) => {
      setDepsProgress(null)
      setDepsLogs([])
      console.error('[ConfigCore] migrate dependencies root failed:', err)
      toast(t('core.deps_root_migrate_failed'), { variant: 'danger', description: String(err) })
    },
  })

  useTypedListen(events.depsRootProgress, (event) => {
    const payload = event.payload as unknown as DependenciesRootProgress
    setDepsProgress(payload)
    setDepsLogs(prev => appendDepsLog(prev, payload, t))
  })

  /** 选新目录 → 确认 → 迁移；取消或选目录失败都不改任何东西 */
  async function changeDepsRoot() {
    if (busy || migrateDepsRoot.isPending)
      return
    let picked: string | null = null
    try {
      picked = await unwrapIpc(commands.pickDependenciesRoot())
    }
    catch (err) {
      console.error('[ConfigCore] pick dependencies root failed:', err)
      toast(t('core.deps_root_pick_failed'), { variant: 'danger', description: String(err) })
      return
    }
    if (picked === null)
      return
    try {
      await openDialog({
        status: 'warning',
        title: t('core.deps_root_confirm_title'),
        description: t('core.deps_root_confirm_desc', { source: depsRootPath, target: picked }),
        confirmText: t('core.deps_root_confirm'),
      })
    }
    catch (e) {
      silence(e, 'core deps root: dialog cancelled')
      return
    }
    setDepsProgress(null)
    setDepsLogs([])
    migrateDepsRoot.mutate(picked)
  }

  return {
    depsProgress,
    depsLogs,
    depsProgressPercentage: depsProgressPercentage(depsProgress),
    migrateDepsRootPending: migrateDepsRoot.isPending,
    changeDepsRoot,
  }
}
