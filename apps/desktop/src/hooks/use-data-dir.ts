import type { DataDirProgress, MigrationBackup, MigrationPlan } from '@/types'
import { useOverlay } from '@overlastic/react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Modal } from '@/components/modal'
import { queryKeys } from '@/config/query-keys'
import { useInvalidateOnSettingUpdated } from '@/hooks/use-invalidate-on-setting-updated'
import { useTypedListen } from '@/hooks/use-listen'
import { commands, events, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { formatBytes } from '@/utils/format-bytes'
import { silence } from '@/utils/silence'
import { toast } from '@/utils/toast'

/**
 * 目录名白名单：与 Rust 侧 join_leaf 的校验逐字对应。
 * 拒绝分隔符与绝对路径，否则用户填一个 \\?\D:\x 就能把数据目录建到没选过的地方。
 */
const LEAF_PATTERN = /^[\w .-]+$/

/** 进度面板保留的日志行数（Panel.Progress 只展示最后 5 行）。 */
const LOG_LIMIT = 8

/** 占用列表默认展示的条目上限 */
const ENTRY_PREVIEW_LIMIT = 6

/**
 * 预检结果的占位值：planKey 为空串，因此永远不满足「与当前输入一致」，
 * 这样预检卡片可以用 <If cond={planReady}> 渲染，不必在 JSX 里写三元或做非空断言。
 */
const EMPTY_PLAN: MigrationPlan = {
  source: '',
  target: '',
  totalFiles: 0,
  totalBytes: 0,
  links: 0,
  targetFreeBytes: 0,
  enoughSpace: false,
  parentExists: false,
  remembered: false,
}

/** 取路径最后一段（跨盘符时 \\ 与 / 都算分隔符）。 */
function basenameOf(path: string): string {
  const parts = path.split(/[\\/]/).filter(part => part !== '')
  return parts.length === 0 ? '' : parts[parts.length - 1]
}

/**
 * 数据目录页的查询、表单、进度事件与写操作。
 *
 * 数据目录的唯一真相是**用户级 DSH_HOME 环境变量**：这里既不改 app 配置、
 * 也不做联接/软链，只做「复制到新位置 → 校验 → 旧目录改名保底 → 改写变量」，
 * 因此面板只负责收集目标与展示预检，真正的搬家在 Rust 侧阻塞线程里跑。
 */
export function useDataDir() {
  const { t } = useTranslation()
  const queryClient = useQueryClient()
  const openDialog = useOverlay(Modal)

  const statusQuery = useQuery({
    queryKey: queryKeys.dataDir,
    queryFn: () => unwrapIpc(commands.getDataDirStatus()),
  })
  const entriesQuery = useQuery({
    queryKey: queryKeys.dataDirEntries,
    queryFn: () => unwrapIpc(commands.listDataDirEntries()),
  })
  useInvalidateOnSettingUpdated(queryKeys.dataDir)
  useInvalidateOnSettingUpdated(queryKeys.dataDirEntries)

  const [parent, setParent] = useState('')
  const [leaf, setLeaf] = useState('')
  const [plan, setPlan] = useState<MigrationPlan>(EMPTY_PLAN)
  const [planKey, setPlanKey] = useState('')
  const [progress, setProgress] = useState<DataDirProgress | null>(null)
  const [logs, setLogs] = useState<string[]>([])
  const [showAllEntries, setShowAllEntries] = useState(false)

  const status = statusQuery.data ?? null
  const entries = entriesQuery.data ?? []
  const backups = status === null ? [] : status.backups
  const entriesError = entriesQuery.error ? String(entriesQuery.error) : ''
  const sortedEntries = [...entries].sort((a, b) => b.bytes - a.bytes)
  const visibleEntries = showAllEntries ? sortedEntries : sortedEntries.slice(0, ENTRY_PREVIEW_LIMIT)
  const hasMoreEntries = sortedEntries.length > ENTRY_PREVIEW_LIMIT

  // 目录名留空时沿用当前目录的最后一段，用户改一次即可；不需要 effect 回填。
  const suggestedLeaf = status === null ? '' : basenameOf(status.dataDir)
  const effectiveLeaf = leaf === '' ? suggestedLeaf : leaf
  const leafHint = LEAF_PATTERN.test(effectiveLeaf.trim()) ? '' : t('data_dir.leaf_invalid')
  const targetKey = `${parent}::${effectiveLeaf}`
  const planReady = planKey !== '' && planKey === targetKey

  /** 把进度载荷翻成一行日志（回滚不发 copy/verify，只有 scan/finalize/done）。 */
  function describeProgress(payload: DataDirProgress): string {
    if (payload.phase === 'scan')
      return t('data_dir.phase_scan')
    if (payload.phase === 'copy')
      return t('data_dir.phase_copy', { files: payload.copiedFiles, total: payload.totalFiles, bytes: formatBytes(payload.copiedBytes) })
    if (payload.phase === 'verify')
      return t('data_dir.phase_verify')
    if (payload.phase === 'finalize')
      return t('data_dir.phase_finalize')
    return t('data_dir.phase_done')
  }

  useTypedListen(events.dataDirProgress, (event) => {
    const payload = event.payload as unknown as DataDirProgress
    setProgress(payload)
    setLogs(prev => [...prev, describeProgress(payload)].slice(-LOG_LIMIT))
  })

  function invalidate() {
    void queryClient.invalidateQueries({ queryKey: queryKeys.dataDir })
    void queryClient.invalidateQueries({ queryKey: queryKeys.dataDirEntries })
    // 运行信息里也带 data_dir，迁移后要一起刷新
    void queryClient.invalidateQueries({ queryKey: queryKeys.info })
  }

  const preview = useMutation({
    mutationFn: (vars: { parent: string, leaf: string }) => unwrapIpc(commands.previewDataDirMigration(vars.parent, vars.leaf)),
    onSuccess: (value, vars) => {
      setPlan(value)
      setPlanKey(`${vars.parent}::${vars.leaf}`)
    },
  })

  const migrate = useMutation({
    mutationFn: (vars: { parent: string, leaf: string }) => unwrapIpc(commands.migrateDataDir(vars.parent, vars.leaf)),
    onSuccess: invalidate,
  })

  const rollback = useMutation({
    mutationFn: (backup: string) => unwrapIpc(commands.rollbackDataDir(backup)),
    onSuccess: invalidate,
  })

  const busy = preview.isPending || migrate.isPending || rollback.isPending
  const progressPercentage = progress !== null && progress.totalBytes > 0
    ? (progress.copiedBytes / progress.totalBytes) * 100
    : undefined

  async function handleReveal(path: string) {
    try {
      await unwrapIpc(commands.revealInFolder(path))
    }
    catch (err) {
      toast(String(err), { variant: 'danger' })
    }
  }

  async function handlePick() {
    try {
      const picked = await unwrapIpc(commands.pickDataDir())
      if (picked != null) {
        setParent(picked)
        setPlanKey('')
      }
    }
    catch (err) {
      toast(`${t('data_dir.pick_failed')}: ${String(err)}`, { variant: 'danger' })
    }
  }

  async function handlePreview() {
    try {
      await preview.mutateAsync({ parent, leaf: effectiveLeaf })
    }
    catch (err) {
      toast(`${t('data_dir.preview_failed')}: ${String(err)}`, { variant: 'danger' })
    }
  }

  async function handleMigrate() {
    try {
      await openDialog({
        status: 'danger',
        title: t('data_dir.migrate_confirm_title'),
        description: t('data_dir.migrate_confirm_desc', { source: plan.source, target: plan.target }),
      })
    }
    catch (e) {
      silence(e, 'data-dir: migrate cancelled')
      return
    }
    setProgress(null)
    setLogs([])
    try {
      // 后端命令自己会取迁移锁并停掉 Harness，前端不再重复 shutdown
      const outcome = await migrate.mutateAsync({ parent, leaf: effectiveLeaf })
      setPlanKey('')
      unwrapIpc(commands.launchHarness()).catch((e) => {
        console.warn('[ConfigDataDir] launch_harness failed:', e)
      })
      const key = toast(t('data_dir.migrate_done_toast', { target: outcome.target, movedTo: outcome.movedTo }), {
        variant: 'accent',
        timeout: 10_000,
        actionProps: {
          children: t('app.restart'),
          onPress: () => {
            store.harness.restart()
            toast.close(key)
          },
        },
      })
    }
    catch (err) {
      console.error('[ConfigDataDir] migrate failed:', err)
      toast(`${t('data_dir.migrate_failed')}: ${String(err)}`, { variant: 'danger' })
    }
  }

  async function handleRollback(backup: MigrationBackup) {
    try {
      await openDialog({
        status: 'danger',
        title: t('data_dir.rollback_confirm_title'),
        description: t('data_dir.rollback_confirm_desc', { backup: backup.path, current: status === null ? '' : status.dataDir }),
      })
    }
    catch (e) {
      silence(e, 'data-dir: rollback cancelled')
      return
    }
    setProgress(null)
    setLogs([])
    try {
      const outcome = await rollback.mutateAsync(backup.path)
      unwrapIpc(commands.launchHarness()).catch((e) => {
        console.warn('[ConfigDataDir] launch_harness failed:', e)
      })
      const done = outcome.movedTo === ''
        ? t('data_dir.rollback_done_clean', { target: outcome.target })
        : t('data_dir.rollback_done_toast', { target: outcome.target, movedTo: outcome.movedTo })
      const key = toast(done, {
        variant: 'accent',
        timeout: 10_000,
        actionProps: {
          children: t('app.restart'),
          onPress: () => {
            store.harness.restart()
            toast.close(key)
          },
        },
      })
    }
    catch (err) {
      console.error('[ConfigDataDir] rollback failed:', err)
      toast(`${t('data_dir.rollback_failed')}: ${String(err)}`, { variant: 'danger' })
    }
  }

  return {
    status,
    entriesLoading: entriesQuery.isLoading,
    entriesError,
    backups,
    sortedEntries,
    visibleEntries,
    hasMoreEntries,
    showAllEntries,
    toggleShowAllEntries: () => {
      setShowAllEntries(prev => !prev)
    },
    parent,
    leaf: effectiveLeaf,
    setLeaf: (value: string) => {
      setLeaf(value)
      setPlanKey('')
    },
    leafHint,
    plan,
    planReady,
    progress,
    progressPercentage,
    logs,
    busy,
    previewPending: preview.isPending,
    migratePending: migrate.isPending,
    rollbackPending: rollback.isPending,
    handleReveal: (path: string) => { void handleReveal(path) },
    handlePick: () => { void handlePick() },
    handlePreview: () => { void handlePreview() },
    handleMigrate: () => { void handleMigrate() },
    handleRollback: (backup: MigrationBackup) => { void handleRollback(backup) },
  }
}

export type DataDirConfig = ReturnType<typeof useDataDir>
