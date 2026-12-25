import type { TFunction } from 'i18next'
import type { ModalProps } from '@/components/modal'
import type { CleanupPreview, CleanupReport } from '@/types'
import type { toast } from '@/utils/toast'
import { Button, Description, Spinner } from '@heroui/react'
import { If } from 'react-if-lite'
import { formatBytes } from '@/utils/format-bytes'
import { silence } from '@/utils/silence'

export interface CleanupRunDeps {
  busy: boolean
  t: TFunction<'translation', undefined>
  openDialog: (props: ModalProps) => Promise<unknown>
  refetchPreview: () => Promise<{ data: CleanupPreview | undefined, error: unknown }>
  execute: (preview: CleanupPreview) => Promise<CleanupReport>
  refetchCores: () => Promise<unknown>
  invalidatePreview: () => Promise<unknown>
  notify: typeof toast
}

/** 一键清理执行流：强制刷新预览 → 确认 → 执行 → 回执（从组件抽出以控制复杂度）。 */
async function runCleanup(deps: CleanupRunDeps) {
  if (deps.busy)
    return
  // 确认前强制刷新一次预览：执行端按实时扫描删除，确认框范围必须以最新扫描为准；
  // 刷新失败就中止，不沿用缓存里可能已过期（切换过核心）的数字去执行。
  const refreshed = await deps.refetchPreview()
  const preview = refreshed.data
  if (preview === undefined) {
    console.error('[ConfigCore] cleanup preview failed:', refreshed.error)
    deps.notify(deps.t('core.cleanup_scan_failed'), {})
    return
  }
  if (preview.oldSlotCount === 0 && preview.guestDirCount === 0) {
    deps.notify(deps.t('core.cleanup_nothing'), {})
    return
  }
  try {
    await deps.openDialog({
      status: 'danger',
      title: deps.t('core.cleanup_confirm_title'),
      description: (
        <div className="space-y-2">
          <p>
            {deps.t('core.cleanup_confirm_desc', {
              slots: preview.oldSlotCount,
              slotBytes: formatBytes(preview.oldSlotBytes),
              guests: preview.guestDirCount,
              guestBytes: formatBytes(preview.guestBytes),
              totalBytes: formatBytes(preview.totalBytes),
            })}
          </p>
          <p>{deps.t('core.cleanup_confirm_warn')}</p>
        </div>
      ),
      confirmText: deps.t('core.cleanup_button'),
    })
  }
  catch (e) {
    silence(e, 'core cleanup: dialog cancelled')
    return
  }
  try {
    const report = await deps.execute(preview)
    await deps.refetchCores()
    const freed = formatBytes(report.freedSlotBytes + report.freedGuestBytes)
    const failed = report.failedSlots + report.failedGuestDirs
    if (failed > 0)
      deps.notify(deps.t('core.cleanup_partial_toast', { failed, bytes: freed }), { variant: 'warning', timeout: 10_000 })
    else
      deps.notify(deps.t('core.cleanup_done_toast', { bytes: freed }), {})
  }
  catch (err) {
    console.error('[ConfigCore] cleanup failed:', err)
    if (String(err).startsWith('CLEANUP_SCOPE_CHANGED:')) {
      await deps.invalidatePreview()
      deps.notify(deps.t('core.cleanup_scope_changed_toast'), { variant: 'warning', timeout: 10_000 })
    }
    else {
      deps.notify(deps.t('core.cleanup_failed'), {})
    }
  }
}

/** 清理区状态文案（从组件抽出以控制复杂度）。 */
function cleanupStatusText(t: TFunction<'translation', undefined>, preview: CleanupPreview | undefined, error: unknown): string {
  if (error != null)
    return t('core.cleanup_scan_failed')
  if (preview === undefined)
    return t('core.cleanup_scanning')
  if (preview.oldSlotCount === 0 && preview.guestDirCount === 0)
    return t('core.cleanup_nothing')
  return t('core.cleanup_reclaimable', {
    slots: preview.oldSlotCount,
    slotBytes: formatBytes(preview.oldSlotBytes),
    guests: preview.guestDirCount,
    guestBytes: formatBytes(preview.guestBytes),
    totalBytes: formatBytes(preview.totalBytes),
  })
}

interface CoreCleanupCardProps {
  t: TFunction<'translation', undefined>
  preview: CleanupPreview | undefined
  error: unknown
  previewFetching: boolean
  busy: boolean
  cleanupPending: boolean
  runDeps: Omit<CleanupRunDeps, 'busy' | 't'>
}

/** 一键清理：旧核心槽位与浏览器 guest 缓存，执行前先展示可回收量 */
export function CoreCleanupCard({ t, preview, error, previewFetching, busy, cleanupPending, runDeps }: CoreCleanupCardProps) {
  function onCleanup() {
    void runCleanup({
      ...runDeps,
      t,
      // 预览刷新中禁止重复进入：弹窗前的实时扫描可能耗时数秒，防连点弹多窗。
      busy: busy || previewFetching,
    }).catch((err: unknown) => {
      console.error('[ConfigCore] cleanup flow failed:', err)
    })
  }

  return (
    <div className="flex items-start justify-between gap-3 px-1">
      <div className="flex flex-col gap-1">
        <span className="text-xs font-medium text-ink">{t('core.cleanup_title')}</span>
        <Description className="text-[11px] text-muted/70">
          {cleanupStatusText(t, preview, error)}
        </Description>
      </div>
      <Button
        size="sm"
        variant="tertiary"
        className="h-7 shrink-0 text-xs"
        data-testid="dsh-config-core-cleanup"
        isDisabled={busy || previewFetching || (preview !== undefined && preview.oldSlotCount === 0 && preview.guestDirCount === 0)}
        onPress={onCleanup}
      >
        <If cond={cleanupPending} then={<Spinner size="sm" color="current" />} />
        {t('core.cleanup_button')}
      </Button>
    </div>
  )
}
