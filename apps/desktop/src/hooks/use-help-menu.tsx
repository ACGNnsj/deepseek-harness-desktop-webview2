import type { TFunction } from 'i18next'
import { useOverlay } from '@overlastic/react'
import { useQueryClient } from '@tanstack/react-query'
import { getIdentifier } from '@tauri-apps/api/app'
import { queryKeys } from '@/config/query-keys'
import { DISTRO_MANAGED_QUERY } from '@/hooks/use-distro-managed'
import { commands, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { errorCode } from '@/store/modules/plugins/utils'
import { DesktopAboutDialog } from '@/ui/dialog/about'
import { LazyTaskManagerDialog } from '@/ui/dialog/lazy'
import { writeClipboardText } from '@/utils/clipboard'
import { toast } from '@/utils/toast'

/** 帮助菜单里的外部链接。 */
export const HELP_LINKS = new Map([
  ['documentation', 'https://dshtauri.mintlify.site'],
  ['desktop-feedback', 'https://github.com/dsh-tauri/deepseek-harness-desktop/issues'],
  ['harness-feedback', 'https://trtgsjkv6r.feishu.cn/share/base/form/shrcnlCoGElW7MQznGy9r3YYXcg?hide_uid=1&hide_device_info=1&hide_harness_version=1'],
] as const)

export type HelpLinkKey = 'documentation' | 'desktop-feedback' | 'harness-feedback'

export type HelpAction = 'toggle-devtools' | 'task-manager' | 'keyboard-shortcuts' | 'copy-run-logs' | 'check-update' | 'about' | HelpLinkKey

export interface HelpMenuActions {
  openUpdateDialog: () => void
}

/** 帮助菜单的动作实现：外部链接、诊断与更新检查。 */
export function useHelpActions(t: TFunction, actions: HelpMenuActions) {
  const queryClient = useQueryClient()
  const openTaskManager = useOverlay(LazyTaskManagerDialog)
  const openAboutDialog = useOverlay(DesktopAboutDialog)

  async function openHelpLink(key: HelpLinkKey) {
    try {
      await unwrapIpc(commands.openExternalUrl(HELP_LINKS.get(key) ?? ''))
    }
    catch (error) {
      console.error(`[Navbar] failed to open ${key}:`, error)
      toast(t('messages.open_link_failed'), {
        variant: 'danger',
        description: <span className="break-all">{HELP_LINKS.get(key)}</span>,
        timeout: 10_000,
        actionProps: {
          children: t('buttons.copy_link'),
          onPress: () => {
            void writeClipboardText(HELP_LINKS.get(key) ?? '', t('messages.copy_success'))
              .catch(copyError => console.error('[Navbar] failed to copy help link:', copyError))
          },
        },
      })
    }
  }

  async function copyRunLogs() {
    try {
      const logs = await unwrapIpc(commands.readRunLogs())
      await writeClipboardText(logs, t('messages.logs_copied'))
    }
    catch (err) {
      console.error('[Navbar] failed to copy run logs:', err)
    }
  }

  async function checkUpdate() {
    try {
      const identifier = await queryClient.ensureQueryData({
        queryKey: queryKeys.appIdentifier,
        queryFn: getIdentifier,
        staleTime: Infinity,
      })
      if (identifier === 'dsh-tauri-nightly') {
        await unwrapIpc(commands.openExternalUrl('https://github.com/dsh-tauri/deepseek-harness-desktop/releases/tag/nightly'))
        return
      }
      if (await queryClient.ensureQueryData(DISTRO_MANAGED_QUERY)) {
        toast(t('update.distro_managed'), {})
        return
      }
      const info = await store.desktopUpdater.check()
      if (info)
        actions.openUpdateDialog()
      else
        toast(t('update.up_to_date'), {})
    }
    catch (err) {
      // 媒介不支持就地替换是确定结论，不能报成「检查失败，请检查网络」（issue #1410）
      if (errorCode(err) === 'UPDATE_MEDIA_UNSUPPORTED' || String(err).includes('UPDATE_MEDIA_UNSUPPORTED')) {
        toast(t('update.media_unsupported'), { variant: 'danger' })
        return
      }
      console.warn('[Navbar] check update failed:', err)
      toast(t('update.check_failed'), { variant: 'danger' })
    }
  }

  async function toggleDevtools() {
    try {
      await commands.toggleDevtools()
    }
    catch (error) {
      console.error('[Navbar] failed to toggle devtools:', error)
    }
  }

  function run(key: HelpAction, onOpenShortcuts?: () => void) {
    if (key === 'toggle-devtools')
      void toggleDevtools()
    else if (key === 'task-manager')
      void openTaskManager().catch(() => {})
    else if (key === 'check-update')
      void checkUpdate()
    else if (key === 'about')
      void openAboutDialog().catch(() => {})
    else if (key === 'copy-run-logs')
      void copyRunLogs()
    else if (key === 'keyboard-shortcuts')
      onOpenShortcuts?.()
    else
      void openHelpLink(key)
  }

  return { run }
}
