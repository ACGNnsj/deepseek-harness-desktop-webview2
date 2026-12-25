import type { CleanupPreview, DependenciesRootProgress, HarnessCore } from '@/types'
import { ArrowRotateRight } from '@gravity-ui/icons'
import { Button, Description, ListBox, Select, Spinner, Switch } from '@heroui/react'
import { useOverlay } from '@overlastic/react'
import { useToggle, useWatch } from '@reause/core'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Modal } from '@/components/modal'
import { Panel } from '@/components/panel'
import { PathValue } from '@/components/path-value'
import { queryKeys } from '@/config/query-keys'
import { useInvalidateOnSettingUpdated } from '@/hooks/use-invalidate-on-setting-updated'
import { useTypedListen } from '@/hooks/use-listen'
import { loadRemoteMachines } from '@/hooks/use-remote'
import { commands, events, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { errorCode } from '@/store/modules/plugins/utils'
import { MIN_SUPPORTED_CORE_VERSION } from '@/utils/core-version'
import { formatBytes } from '@/utils/format-bytes'
import { silence } from '@/utils/silence'
import { toast } from '@/utils/toast'
import { CoreCleanupCard } from './components/core-cleanup-card'
import { CoreDownloadPanel } from './components/core-download-panel'
import { appendDepsLog, depsProgressPercentage, startCoreDownload } from './components/core-download-panel.logic'
import { CoreVersionList } from './components/core-version-list'
import { displayVersion, isUnavailableApp, isUnsupportedLocal } from './components/core-version-list.logic'
import { RemoteCoreList } from './components/remote-core'

const LOCAL_TARGET_ID = 'local'
const REMOTE_TARGET_PREFIX = 'remote:'

/** fire-and-forget 错误出口：避免浮动 promise，同时保留上下文日志 */
function reportError(context: string) {
  return (error: unknown) => {
    console.error(context, error)
  }
}

export function ConfigCore() {
  const openDialog = useOverlay(Modal)

  const { t } = useTranslation()

  // —— 核心列表数据层 ——
  // 写操作（切换/下载/卸载/更新）落盘后后端会触发 `setting-updated`，这里监听该事件
  // 一并失效重拉，保证「核心被外部 CLI 更新后重开面板即最新」。
  const queryClient = useQueryClient()
  const { data: coreList, isLoading, error: coreError, refetch } = useQuery({
    queryKey: queryKeys.cores,
    queryFn: () => commands.getCores(null),
  })
  const { data: coreAsar, isPending: asarLoading } = useQuery({
    queryKey: queryKeys.coreAsar,
    queryFn: () => commands.getCoreAsar(),
  })
  const { data: depsRoot } = useQuery({
    queryKey: queryKeys.dependenciesRoot,
    queryFn: () => unwrapIpc(commands.getDependenciesRootStatus()),
  })
  const {
    data: cleanupPreview,
    isFetching: cleanupPreviewFetching,
    error: cleanupPreviewError,
    refetch: refetchCleanupPreview,
  } = useQuery({
    queryKey: queryKeys.cleanupPreview,
    queryFn: () => unwrapIpc(commands.getCleanupPreview()),
    // 全盘体积统计很贵：缓存 5 分钟且不在窗口聚焦时重拉（执行清理后由 onCleanup 失效重拉）。
    staleTime: 5 * 60_000,
    refetchOnWindowFocus: false,
  })
  useInvalidateOnSettingUpdated(queryKeys.cores)
  useInvalidateOnSettingUpdated(queryKeys.coreAsar)
  useInvalidateOnSettingUpdated(queryKeys.dependenciesRoot)
  // 核心切换/格式切换会改变「哪些槽位算旧」，预览须跟随失效，避免确认框显示过期范围
  useInvalidateOnSettingUpdated(queryKeys.cleanupPreview)

  const [asarDraft, setAsarDraft] = useState<boolean | null>(null)
  const activeCoreAsar = asarDraft ?? coreAsar ?? true
  const formatDraftPending = activeCoreAsar !== (coreAsar ?? true)
  const formatSwitchToastRef = useRef<{ key: string, version: string } | null>(null)

  function invalidate() {
    queryClient.invalidateQueries({ queryKey: queryKeys.cores }).catch((error: unknown) => {
      console.error('[ConfigCore] failed to invalidate cores query:', error)
    })
    queryClient.invalidateQueries({ queryKey: queryKeys.cleanupPreview }).catch((error: unknown) => {
      console.error('[ConfigCore] failed to invalidate cleanup preview query:', error)
    })
  }

  const activate = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.setActiveCore(id)),
    onSuccess: invalidate,
  })
  const uninstall = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.removeCore(id)),
    onSuccess: invalidate,
  })
  const cleanup = useMutation({
    // 执行范围以确认时预览的数量为准；后端实时扫描数量不一致即拒绝执行（CLEANUP_SCOPE_CHANGED）。
    // 字节数只作展示/回执不做比对（guest 目录在面板关闭后仍会被 WebView2 写入）。
    mutationFn: (expected: CleanupPreview) => unwrapIpc(commands.executeCleanup(expected.oldSlotCount, expected.guestDirCount)),
    onSuccess: invalidate,
  })
  const updateLocal = useMutation({
    mutationFn: () => unwrapIpc(commands.updateLocalCore()),
    onSuccess: invalidate,
  })
  const setCoreAsar = useMutation({
    mutationFn: (payload: { enabled: boolean, tag?: string }) => unwrapIpc(commands.setCoreAsar(payload.enabled, payload.tag ?? null)),
    onSuccess: (_data, payload) => {
      queryClient.setQueryData(queryKeys.coreAsar, payload.enabled)
      setAsarDraft(null)
      invalidate()
    },
    onError: () => {
      setAsarDraft(null)
      // 失败时后端会回滚设置：重拉一次让开关回到真实值
      queryClient.invalidateQueries({ queryKey: queryKeys.coreAsar }).catch(reportError('[ConfigCore] invalidate coreAsar failed:'))
    },
  })

  const cores = coreList ?? []
  const loading = isLoading
  const error = coreError ? String(coreError) : ''
  /** 操作进行中标记（任一写操作 pending） */
  const busy = activate.isPending || uninstall.isPending || updateLocal.isPending || setCoreAsar.isPending || cleanup.isPending

  /** 行内操作进行中的核心 id（该行的下载/卸载按钮显示 Spinner 并禁用重复点击） */
  const [busyId, setBusyId] = useState<string | null>(null)
  const [refreshing, toggleRefreshing] = useToggle()
  const [advanced, toggleAdvanced] = useToggle()
  /** 依赖根迁移进度（事件推送；迁移结束由 onSuccess/onError 清空） */
  const [depsProgress, setDepsProgress] = useState<DependenciesRootProgress | null>(null)
  /** 面板一次只管理一个目标：本机，或某台远端机器 */
  const [targetId, setTargetId] = useState(LOCAL_TARGET_ID)
  const remoteMachinesQuery = useQuery({ queryKey: queryKeys.remoteMachines, queryFn: loadRemoteMachines })
  const remoteMachines = remoteMachinesQuery.data?.machines ?? []
  const selectedMachineId = targetId.startsWith(REMOTE_TARGET_PREFIX) ? targetId.slice(REMOTE_TARGET_PREFIX.length) : undefined
  const isLocalTarget = selectedMachineId === undefined
  const [depsLogs, setDepsLogs] = useState<string[]>([])

  useWatch([remoteMachines, targetId], () => {
    if (selectedMachineId !== undefined && !remoteMachines.some(machine => machine.id === selectedMachineId))
      setTargetId(LOCAL_TARGET_ID)
  })

  const localCore = cores.find(c => c.source === 'local')
  /** 随包内核随安装包分发、无法重下：这类构建不允许切换核心格式 */
  const bundledBuild = cores.some(core => core.bundled)
  const localCoreActive = cores.some(core => core.active && core.source === 'local')

  /** 依赖根：查询未落地时不渲染该行，避免闪一个空路径 */
  const depsRootPath = depsRoot?.root ?? ''
  const depsRootMovable = depsRoot?.movable ?? false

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
  useTypedListen(events.installProgress, (event) => {
    const active = formatSwitchToastRef.current
    if (!active)
      return
    const { percentage, detail } = event.payload
    toast.update(active.key, {
      title: t('core.asar_switching_toast', { version: active.version }),
      description: `${Math.round(percentage)}%${detail ? ` · ${detail}` : ''}`,
    })
  })

  /** 选新目录 → 确认 → 迁移；取消或选目录失败都不改任何东西 */
  async function onDepsRootChange() {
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
        description: (
          <p>
            {t('core.deps_root_confirm_desc', { source: depsRootPath, target: picked })}
          </p>
        ),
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

  /** 包裹行内操作：全局单例守卫 + 该行 busy 标记 */
  async function runBusy(id: string, action: () => Promise<unknown>) {
    if (busy)
      return
    setBusyId(id)
    try {
      await action()
    }
    finally {
      setBusyId(null)
    }
  }

  async function onActivate(core: HarnessCore) {
    if (core.active || busy || !core.present || isUnavailableApp(core))
      return
    if (isUnsupportedLocal(core)) {
      toast(t('core.local_unsupported_toast'), {
        variant: 'warning',
        description: t('core.local_unsupported_hint', { version: MIN_SUPPORTED_CORE_VERSION }),
        timeout: 10_000,
      })
      return
    }
    try {
      await openDialog({
        status: 'warning',
        title: t('core.switch_confirm_title'),
        description: (
          <p>
            {t('core.switch_confirm_desc', { version: displayVersion(core) })}
          </p>
        ),
      })
    }
    catch (e) {
      silence(e, 'core switch: dialog cancelled')
      return
    }
    try {
      // 激活后由 restart 完成时统一失效核心查询；这里不等待联网列表重拉，
      // 避免 setting 已切换但旧服务仍运行期间人为扩大竞态窗口。
      await runBusy(core.id, () => activate.mutateAsync(core.id))
      const key = toast(t('core.activate_toast', { version: displayVersion(core) }), {
        variant: 'accent',
        description: t('core.switch_restart_hint'),
        timeout: 10_000,
      })
      // 需求 5：切换核心后自动重启服务；等待重启完成后再收起提示 toast，
      // 避免切换请求返回后旧 webview 与新核心启动流程并发运行。
      try {
        await store.harness.restart()
        toast.close(key)
      }
      catch (e) {
        silence(e, 'core switch: restart failure already shown by app error state')
      }
    }
    catch (err) {
      console.error('[ConfigCore] switch failed:', err)
      toast(t('core.switch_failed'), {})
    }
  }

  function onDownload(core: HarnessCore) {
    if (busy)
      return
    startCoreDownload(core, coreAsar ?? true, reportError('[ConfigCore] core download failed:'))
  }

  /** 打开核心所在目录（文件夹图标） */
  async function openCoreDir(core: HarnessCore) {
    if (!core.dir || busy)
      return
    try {
      await unwrapIpc(commands.openDir(core.dir))
    }
    catch (err) {
      console.error('[ConfigCore] open dir failed:', err)
      toast(t('core.open_dir_failed'), {})
    }
  }

  async function onRemove(core: HarnessCore) {
    if (busy)
      return
    try {
      await openDialog({
        status: 'danger',
        title: t('core.remove_confirm_title'),
        description: (
          <p>
            {t('core.remove_confirm_desc', { version: displayVersion(core) })}
          </p>
        ),
        confirmText: t('core.uninstall'),
      })
    }
    catch (e) {
      silence(e, 'core switch: dialog cancelled')
      return
    }
    try {
      await runBusy(core.id, async () => {
        await uninstall.mutateAsync(core.id)
        await refetch()
      })
      toast(t('core.uninstalled_toast', { version: displayVersion(core) }), {})
    }
    catch (err) {
      console.error('[ConfigCore] remove failed:', err)
      toast(t('core.remove_failed'), {})
    }
  }

  function onSelectCore(core: HarnessCore) {
    const activate = formatDraftPending ? onFormatSwitch(core) : onActivate(core)
    activate.catch(reportError('[ConfigCore] activate failed:'))
  }

  async function onRefresh() {
    if (busy || refreshing)
      return
    toggleRefreshing(true)
    try {
      if (selectedMachineId === undefined) {
        await refetch()
      }
      else {
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: queryKeys.remoteCoreTarget(selectedMachineId) }),
          queryClient.invalidateQueries({ queryKey: queryKeys.remoteCoreProfiles(selectedMachineId) }),
          queryClient.invalidateQueries({ queryKey: queryKeys.remoteCoreVersions }),
        ])
      }
      toast(t('core.refreshed_toast'), {})
    }
    catch (err) {
      console.error('[ConfigCore] refresh failed:', err)
      toast(t('core.refresh_failed'), {})
    }
    finally {
      toggleRefreshing(false)
    }
  }

  /** ASAR 开关只进入格式草稿；实际下载与切换在用户选择版本并确认后开始。 */
  async function onCoreAsarChange(enabled: boolean) {
    if (busy)
      return
    if (!enabled) {
      try {
        await openDialog({
          status: 'warning',
          title: t('core.asar_confirm_title'),
          description: <p>{t('core.asar_confirm_desc')}</p>,
        })
      }
      catch (e) {
        silence(e, 'core asar: warning cancelled')
        return
      }
    }
    setAsarDraft(enabled === (coreAsar ?? true) ? null : enabled)
  }

  /** 用户选定版本后，才下载目标格式的核心、切换并重启服务。 */
  async function onFormatSwitch(core: HarnessCore) {
    if (busy || core.source !== 'app' || core.bundled || core.orphaned || isUnavailableApp(core))
      return
    const targetAsar = activeCoreAsar
    const version = displayVersion(core)
    try {
      await openDialog({
        status: 'warning',
        title: t('core.switch_confirm_title'),
        description: <p>{t('core.asar_switch_confirm_desc', { version })}</p>,
      })
    }
    catch (e) {
      silence(e, 'core switch: dialog cancelled')
      return
    }
    const progressKey = toast(t('core.asar_switching_toast', { version }), {
      variant: 'accent',
      timeout: 0,
    })
    formatSwitchToastRef.current = { key: progressKey, version }
    setBusyId(core.id)
    try {
      await setCoreAsar.mutateAsync({
        enabled: targetAsar,
        ...(core.tag ? { tag: core.tag } : {}),
      })
      formatSwitchToastRef.current = null
      toast.close(progressKey)
      const key = toast(t(targetAsar ? 'core.asar_enabled_toast' : 'core.asar_disabled_toast'), {
        variant: 'accent',
        description: t('core.switch_restart_hint'),
        timeout: 10_000,
      })
      try {
        await store.harness.restart()
        toast.close(key)
      }
      catch (e) {
        silence(e, 'core asar: restart failure already shown by app error state')
      }
    }
    catch (err) {
      formatSwitchToastRef.current = null
      toast.close(progressKey)
      console.error('[ConfigCore] switch core format failed:', err)
      toast(t('core.asar_switch_failed'), { variant: 'danger', description: String(err) })
    }
    finally {
      setBusyId(null)
    }
  }

  function showLocalUpdateWarning() {
    toast(t('core.update_local_requires_app'), {
      variant: 'warning',
      description: t('core.update_local_requires_app_hint'),
      timeout: 10_000,
    })
  }

  async function onUpdateLocal() {
    if (busy)
      return
    if (localCore?.active) {
      showLocalUpdateWarning()
      return
    }
    setBusyId('local')
    try {
      const version = await updateLocal.mutateAsync()
      await refetch()
      toast(t('core.updated_toast', { version: version || '—' }), {
        variant: 'success',
        description: t('core.updated_switch_back_hint'),
        timeout: 10_000,
      })
    }
    catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      const code = errorCode(err)
      if (code === 'CORE_LOCAL_UPDATE_REQUIRES_APP' || message.startsWith('CORE_LOCAL_UPDATE_REQUIRES_APP:')) {
        showLocalUpdateWarning()
        return
      }
      if (code === 'CORE_UPDATE_TARGET_OLDER' || message.startsWith('CORE_UPDATE_TARGET_OLDER:')) {
        toast(t('core.update_local_downgrade'), { variant: 'warning', timeout: 10_000 })
        return
      }
      console.error('[ConfigCore] update local core failed:', err)
      toast(t('core.update_failed'), {})
    }
    finally {
      setBusyId(null)
    }
  }

  return (
    <div className="space-y-3">
      <Panel.Header
        title={t('core.title')}
        description={isLocalTarget ? t('core.tooltip') : t('core.remote_tooltip')}
        testId="dsh-config-panel-title"
        action={(
          <div className="flex shrink-0 items-center gap-3">
            <If cond={isLocalTarget}>
              <Switch
                size="sm"
                isSelected={advanced}
                onChange={() => toggleAdvanced()}
                aria-label={t('core.advanced_options')}
              >
                <Switch.Content className="gap-2">
                  <Switch.Control>
                    <Switch.Thumb />
                  </Switch.Control>
                  <span className="text-xs font-medium text-muted">{t('core.advanced_options')}</span>
                </Switch.Content>
              </Switch>
            </If>
            <Select
              variant="secondary"
              className="w-44"
              selectedKey={targetId}
              onSelectionChange={key => setTargetId(String(key))}
              aria-label={t('core.scope')}
            >
              <Select.Trigger data-testid="dsh-config-core-target">
                <Select.Value />
                <Select.Indicator />
              </Select.Trigger>
              <Select.Popover>
                <ListBox>
                  <ListBox.Item id={LOCAL_TARGET_ID} textValue={t('core.local')}>
                    {t('core.local')}
                  </ListBox.Item>
                  {remoteMachines.map(machine => (
                    <ListBox.Item id={`${REMOTE_TARGET_PREFIX}${machine.id}`} key={machine.id} textValue={machine.name}>
                      {machine.name}
                    </ListBox.Item>
                  ))}
                </ListBox>
              </Select.Popover>
            </Select>
            <Button
              size="sm"
              variant="tertiary"
              isDisabled={busy || refreshing}
              aria-label={t('core.refresh')}
              onPress={onRefresh}
            >
              <If cond={refreshing} then={<Spinner size="sm" color="current" />} else={<ArrowRotateRight className="size-3.5" />} />
              {t('core.refresh')}
            </Button>
          </div>
        )}
      />
      <If cond={isLocalTarget}>
        <>
          {/* 加载 / 失败 / 列表 */}
          <Panel.Loadable loading={loading} loadingLabel={t('core.loading')} error={error}>
            <div className="flex flex-col gap-4">
              {/* 高级选项：核心引擎的发行格式。开关只进入格式草稿，选版本确认后才下载切换 */}
              <If cond={advanced}>
                <div className="flex flex-col gap-1 px-1">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-medium text-ink">{t('core.asar')}</span>
                    <Switch
                      size="sm"
                      isSelected={activeCoreAsar}
                      isDisabled={asarLoading || busy || bundledBuild || localCoreActive}
                      onChange={(enabled) => { onCoreAsarChange(enabled).catch(reportError('[ConfigCore] core asar change failed:')) }}
                      aria-label={t('core.asar')}
                    >
                      <Switch.Content>
                        <Switch.Control>
                          <Switch.Thumb />
                        </Switch.Control>
                      </Switch.Content>
                    </Switch>
                  </div>
                  <Description className="text-[10px] text-muted/70">{t('core.asar_hint')}</Description>
                  {/* 核心目录：与 ASAR 同一布局的一条设置，用分隔线断开 */}
                  <If cond={depsRoot !== undefined}>
                    <div className="mt-2 flex flex-col gap-1 border-t border-line/30 pt-2">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-xs font-medium text-ink">{t('core.deps_root')}</span>
                        <Button
                          size="sm"
                          variant="tertiary"
                          className="h-7 text-xs"
                          isDisabled={busy || migrateDepsRoot.isPending || !depsRootMovable}
                          aria-label={t('core.deps_root_change')}
                          onPress={onDepsRootChange}
                        >
                          <If cond={migrateDepsRoot.isPending} then={<Spinner size="sm" color="current" />} />
                          {t('core.deps_root_change')}
                        </Button>
                      </div>
                      <PathValue path={depsRootPath} size="sm" className="max-w-full text-muted/70" />
                      <If cond={!depsRootMovable}>
                        <Description className="text-[10px] text-muted/70">{t('core.deps_root_locked')}</Description>
                      </If>
                    </div>
                  </If>
                  <CoreDownloadPanel
                    progress={depsProgress}
                    percentage={depsProgressPercentage(depsProgress)}
                    logs={depsLogs}
                  />
                </div>
              </If>
              <CoreVersionList
                cores={cores}
                busy={busy}
                busyId={busyId}
                onSelectCore={onSelectCore}
                onDownload={onDownload}
                onOpenCoreDir={(core) => { void openCoreDir(core) }}
                onRemove={(core) => { void onRemove(core) }}
                onUpdateLocal={() => { void onUpdateLocal() }}
              />
            </div>
          </Panel.Loadable>
          <CoreCleanupCard
            t={t}
            preview={cleanupPreview}
            error={cleanupPreviewError}
            previewFetching={cleanupPreviewFetching}
            busy={busy}
            cleanupPending={cleanup.isPending}
            runDeps={{
              openDialog,
              refetchPreview: refetchCleanupPreview,
              execute: preview => cleanup.mutateAsync(preview),
              refetchCores: refetch,
              invalidatePreview: () => queryClient.invalidateQueries({ queryKey: queryKeys.cleanupPreview }),
              notify: toast,
            }}
          />
        </>
      </If>
      <If cond={selectedMachineId !== undefined}>
        <RemoteCoreList machineId={selectedMachineId!} />
      </If>
    </div>
  )
}
