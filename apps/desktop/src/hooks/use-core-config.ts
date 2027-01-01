import type { CleanupPreview, HarnessCore } from '@/types'
import { useOverlay } from '@overlastic/react'
import { useToggle } from '@reause/core'
import { useMutation } from '@tanstack/react-query'
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Modal } from '@/components/modal'
import { queryKeys } from '@/config/query-keys'
import { useCoreQueries } from '@/hooks/use-core-queries'
import { useDepsRootMigration } from '@/hooks/use-deps-root-migration'
import { useTypedListen } from '@/hooks/use-listen'
import { commands, events, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { errorCode } from '@/store/modules/plugins/utils'
import { startCoreDownload } from '@/ui/config/components/core-download-panel.logic'
import { displayVersion, isUnavailableApp, isUnsupportedLocal } from '@/ui/config/components/core-version-list.logic'
import { MIN_SUPPORTED_CORE_SERIES, MIN_SUPPORTED_CORE_VERSION } from '@/utils/core-version'
import { silence } from '@/utils/silence'
import { toast } from '@/utils/toast'

/** fire-and-forget 错误出口：避免浮动 promise，同时保留上下文日志 */
function reportError(context: string) {
  return (error: unknown) => {
    console.error(context, error)
  }
}

/**
 * 核心配置页的查询、写操作、进度事件与重入守卫。
 *
 * 核心列表写操作落盘后后端会触发 `setting-updated`，统一失效重拉，
 * 保证「核心被外部 CLI 更新后重开面板即最新」。
 */
export function useCoreConfig() {
  const { t } = useTranslation()
  const openDialog = useOverlay(Modal)

  const {
    queryClient,
    cores,
    coreAsar,
    asarLoading,
    loading,
    error,
    refetch,
    localCore,
    bundledBuild,
    localCoreActive,
    depsRoot,
    depsRootPath,
    depsRootMovable,
    cleanupPreview,
    cleanupPreviewFetching,
    cleanupPreviewError,
    refetchCleanupPreview,
    invalidate,
  } = useCoreQueries()

  const [asarDraft, setAsarDraft] = useState<boolean | null>(null)
  const activeCoreAsar = asarDraft ?? coreAsar ?? true
  const formatDraftPending = activeCoreAsar !== (coreAsar ?? true)
  const formatSwitchToastRef = useRef<{ key: string, version: string } | null>(null)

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

  /** 操作进行中标记（任一写操作 pending） */
  const busy = activate.isPending || uninstall.isPending || updateLocal.isPending || setCoreAsar.isPending || cleanup.isPending

  /** 行内操作进行中的核心 id（该行的下载/卸载按钮显示 Spinner 并禁用重复点击） */
  const [busyId, setBusyId] = useState<string | null>(null)
  const [refreshing, toggleRefreshing] = useToggle()

  const {
    depsProgress,
    depsLogs,
    depsProgressPercentage,
    migrateDepsRootPending,
    changeDepsRoot,
  } = useDepsRootMigration({
    t,
    busy,
    depsRootPath,
    queryClient,
    invalidate,
    openDialog,
    reportError,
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

  function showLocalUnsupportedWarning() {
    toast(t('core.local_unsupported_toast'), {
      variant: 'warning',
      description: t('core.local_unsupported_hint', { series: MIN_SUPPORTED_CORE_SERIES, version: MIN_SUPPORTED_CORE_VERSION }),
      timeout: 10_000,
    })
  }

  function showLocalUnavailableWarning() {
    toast(t('core.local_unavailable_toast'), {
      variant: 'warning',
      description: t('core.local_unavailable_hint'),
      timeout: 10_000,
    })
  }

  function handleSwitchError(err: unknown) {
    const message = err instanceof Error ? err.message : String(err)
    const code = errorCode(err)
    if (code === 'CORE_LOCAL_UNSUPPORTED' || message.includes('CORE_LOCAL_UNSUPPORTED')) {
      showLocalUnsupportedWarning()
      return
    }
    if (code === 'CORE_LOCAL_NOT_FOUND' || message.includes('CORE_LOCAL_NOT_FOUND')) {
      showLocalUnavailableWarning()
      return
    }
    console.error('[ConfigCore] switch failed:', err)
    toast(t('core.switch_failed'), {})
  }

  async function activateCore(core: HarnessCore) {
    if (core.active || busy || !core.present || isUnavailableApp(core))
      return
    if (core.source === 'local' && core.error) {
      showLocalUnavailableWarning()
      return
    }
    if (isUnsupportedLocal(core)) {
      showLocalUnsupportedWarning()
      return
    }
    try {
      await openDialog({
        status: 'warning',
        title: t('core.switch_confirm_title'),
        description: core.source === 'local'
          ? `${t('core.switch_confirm_desc', { version: displayVersion(core) })}\n${t('core.switch_local_confirm_hint')}`
          : t('core.switch_confirm_desc', { version: displayVersion(core) }),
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
      handleSwitchError(err)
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

  async function removeCore(core: HarnessCore) {
    if (busy)
      return
    try {
      await openDialog({
        status: 'danger',
        title: t('core.remove_confirm_title'),
        description: t('core.remove_confirm_desc', { version: displayVersion(core) }),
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
    void (formatDraftPending ? switchFormat(core) : activateCore(core))
      .catch(reportError('[ConfigCore] activate failed:'))
  }

  async function refresh(selectedMachineId?: string) {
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
          description: t('core.asar_confirm_desc'),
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
  async function switchFormat(core: HarnessCore) {
    if (busy || core.source !== 'app' || core.bundled || core.orphaned || isUnavailableApp(core))
      return
    const targetAsar = activeCoreAsar
    const version = displayVersion(core)
    try {
      await openDialog({
        status: 'warning',
        title: t('core.switch_confirm_title'),
        description: t('core.asar_switch_confirm_desc', { version }),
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

  async function updateLocalCore() {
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

  return {
    t,
    cores,
    loading,
    error,
    busy,
    busyId,
    refreshing,
    activeCoreAsar,
    asarLoading,
    formatDraftPending,
    bundledBuild,
    localCoreActive,
    depsRoot,
    depsRootPath,
    depsRootMovable,
    depsProgress,
    depsLogs,
    depsProgressPercentage,
    migrateDepsRootPending,
    onDepsRootChange: () => { void changeDepsRoot().catch(reportError('[ConfigCore] deps root change failed:')) },
    onSelectCore,
    onDownload,
    onOpenCoreDir: (core: HarnessCore) => { void openCoreDir(core) },
    onRemove: (core: HarnessCore) => { void removeCore(core) },
    onUpdateLocal: () => { void updateLocalCore() },
    onRefresh: (selectedMachineId?: string) => { void refresh(selectedMachineId) },
    onCoreAsarChange: (enabled: boolean) => { void onCoreAsarChange(enabled).catch(reportError('[ConfigCore] core asar change failed:')) },
    cleanupPreview,
    cleanupPreviewError,
    cleanupPreviewFetching,
    cleanupPending: cleanup.isPending,
    cleanupDeps: {
      busy,
      t,
      openDialog,
      refetchPreview: refetchCleanupPreview,
      execute: (preview: CleanupPreview) => cleanup.mutateAsync(preview),
      refetchCores: refetch,
      invalidatePreview: () => queryClient.invalidateQueries({ queryKey: queryKeys.cleanupPreview }),
      notify: toast,
    },
  }
}

export type CoreConfig = ReturnType<typeof useCoreConfig>
