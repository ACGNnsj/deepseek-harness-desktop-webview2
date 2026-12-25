import type { Plugin, PluginSearchResult } from '@/store/modules/plugins'
import { ChevronRight, Rocket } from '@gravity-ui/icons'
import { Button, Description, Spinner, Switch, Tooltip } from '@heroui/react'
import { useOverlay } from '@overlastic/react'
import { useToggle } from '@reause/core'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Empty } from '@/components/empty'
import { Modal } from '@/components/modal'
import { Panel } from '@/components/panel'
import { queryKeys } from '@/config/query-keys'
import { useDshPluginsManager } from '@/hooks/use-plugins-manager'
import { commands, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { silence } from '@/utils/silence'
import { toast } from '@/utils/toast'
import { isQueuedAction, queuedType } from './components/plugin-approval-banner'
import { PluginInstallBar } from './components/plugin-install-bar'
import { splitRefs } from './components/plugin-install-bar.logic'
import { PluginListItem } from './components/plugin-list-item'
import { npmPackageUrl, validExternalUrl } from './components/plugin-list-item.logic'

/**
 * 「插件」面板：已安装插件的安装/升级/卸载/禁用/启用全部经 `useDshPluginsManager` 收口
 * （队列、授权、Toast、组结算重启由管理器统一负责），面板只保留确认对话框与行内 busy。
 *
 * 快照（创建/还原/删除）不在管理器范围内
 * 仍由面板直接调用宿主命令；这些操作同样会改写插件状态，因此成功后失效插件列表查询。
 */
export function ConfigPlugin() {
  const { t } = useTranslation()
  const queryClient = useQueryClient()
  const manager = useDshPluginsManager()

  const plugins = manager.installed
  const internalPlugins = plugins.filter(plugin => plugin.internal)
  const managedPlugins = plugins.filter(plugin => !plugin.internal)

  const [showInternal, toggleShowInternal] = useToggle()
  const [advanced, toggleAdvanced] = useToggle()
  /** 行内动作标记 `<id>:<action>`：按行独立，某行的动作不阻塞其他行继续入队 */
  const [busy, setBusy] = useState<string[]>([])
  /** 安装输入的原始文本：支持逗号/空白分隔的多个 spec */
  const [installRef, setInstallRef] = useState('')
  /** 目录选择器回填的整条 spec：与输入框内容逐字相等时才按单条处理（见 {@link splitRefs}） */
  const [pickedSpec, setPickedSpec] = useState<string | null>(null)
  const [installing, setInstalling] = useState(false)
  /** 兼容性预检结果：安装前先经 manager.search 展示解析到的版本与兼容性 */
  const [searchResults, setSearchResults] = useState<PluginSearchResult[] | null>(null)
  const [upgradingAll, toggleUpgradingAll] = useToggle()
  const upgradable = managedPlugins.filter(plugin => (plugin.updateAvailable || plugin.error != null) && !rowBusy(plugin.id))

  const openDialog = useOverlay(Modal)

  async function openPluginHome(plugin: Plugin) {
    const externalUrl = validExternalUrl(plugin.repoUrl) ?? npmPackageUrl(plugin.id)
    if (externalUrl) {
      try {
        await unwrapIpc(commands.openExternalUrl(externalUrl))
        return
      }
      catch (error) {
        console.warn('[ConfigPlugin] open external URL failed:', error)
      }
    }
    if (plugin.path) {
      try {
        await unwrapIpc(commands.openDir(plugin.path))
        return
      }
      catch (error) {
        console.warn('[ConfigPlugin] open plugin directory failed:', error)
      }
    }
    toast(t('messages.open_link_failed'), { variant: 'danger' })
  }

  const snapshot = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.snapshotPlugin(id)),
    onSuccess: (_data, id) => {
      const name = plugins.find(p => p.id === id)?.name ?? id
      void queryClient.invalidateQueries({ queryKey: queryKeys.plugins })
      toast(t('plugins.snapshot_toast', { name }), {})
    },
    onError: (err, id) => {
      const name = plugins.find(p => p.id === id)?.name ?? id
      console.error('[ConfigPlugin] snapshot failed:', err)
      toast(t('plugins.snapshot_failed', { name }), {})
    },
  })
  const restore = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.restorePlugin(id)),
    onSuccess: (_data, _id) => {
      void queryClient.invalidateQueries({ queryKey: queryKeys.plugins })
    },
    onError: (err, id) => {
      const name = plugins.find(p => p.id === id)?.name ?? id
      console.error('[ConfigPlugin] restore failed:', err)
      toast(t('plugins.restore_failed', { name }), {})
    },
  })
  const deleteSnapshot = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.deletePluginBackup(id)),
    onSuccess: (_data, id) => {
      const name = plugins.find(p => p.id === id)?.name ?? id
      void queryClient.invalidateQueries({ queryKey: queryKeys.plugins })
      toast(t('plugins.snapshot_deleted_toast', { name }), {})
    },
    onError: (err, id) => {
      const name = plugins.find(p => p.id === id)?.name ?? id
      console.error('[ConfigPlugin] delete snapshot failed:', err)
      toast(t('plugins.snapshot_delete_failed', { name }), {})
    },
  })

  /** 热重载状态只读展示：补丁层与被监听的源码目录都由后端按已挂载的本地插件算出来。 */
  const hmr = useQuery({
    queryKey: queryKeys.localPluginHmr,
    queryFn: () => unwrapIpc(commands.getLocalPluginHmr()),
  })
  const setHmr = useMutation({
    mutationFn: (nextEnabled: boolean) => unwrapIpc(commands.setLocalPluginHmr(nextEnabled)),
    onSuccess: (status) => {
      queryClient.setQueryData(queryKeys.localPluginHmr, status)
      const key = toast(t('plugins.hmr_restart_hint'), {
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
    },
    onError: (error: unknown) => {
      console.error('[ConfigPlugin] local plugin hot reload update failed:', error)
      toast(t('plugins.hmr_save_failed'), { variant: 'danger' })
    },
  })

  /**
   * 目录选择器只把选中的目录回填进安装框（`link:` spec），安装仍走与手打完全相同的链路：
   * 用户可以先核对路径再点安装，也能就地改掉。
   */
  async function onPickLocalDir() {
    if (installing)
      return
    setInstalling(true)
    try {
      const spec = await unwrapIpc(commands.pickLocalPluginDir())
      if (spec == null)
        return
      setInstallRef(spec)
      setPickedSpec(spec)
      setSearchResults(null)
    }
    catch (e) {
      console.error('[ConfigPlugin] pick local plugin dir failed:', e)
      toast(t('plugins.local_dir_failed'), { variant: 'danger' })
    }
    finally {
      setInstalling(false)
    }
  }

  /**
   * 管理器动作只等待组结算：授权等待期间的横幅与结果 Toast 都由管理器弹出，
   * 面板仅负责行内 busy 与「同一行不重复派发」。不同行的动作互不禁用，
   * 后续点击会作为新组进入管理器队列。
   *
   * 队列里已有该插件的同义动作时也算忙（升级 = 更新、卸载 = 移除）：Spinner 跟着队列走，
   * 不必等宿主返回；整行禁点由 [`rowBusy`](self) 负责。
   */
  function busyWith(id: string, action: string): boolean {
    if (busy.includes(`${id}:${action}`))
      return true
    return isQueuedAction(manager.processes, id, action)
  }

  /** 队列里已有该插件的进程时整行禁点：再点只会把它作为新组塞进同一个队列。 */
  function rowBusy(id: string): boolean {
    return queuedType(manager.processes, id) !== null || busy.some(item => item.startsWith(`${id}:`))
  }

  function markBusy(id: string, action: string): void {
    setBusy(current => [...current, `${id}:${action}`])
  }

  function clearBusy(id: string, action: string): void {
    setBusy(current => current.filter(item => item !== `${id}:${action}`))
  }

  async function runAction(id: string, action: 'update' | 'remove' | 'disable' | 'enable', run: () => Promise<unknown>) {
    if (rowBusy(id))
      return
    markBusy(id, action)
    try {
      await run()
    }
    catch (e) {
      silence(e, 'plugin action: error already reported by the manager')
    }
    finally {
      clearBusy(id, action)
    }
  }

  async function onUpgrade(id: string, latest: string | null) {
    // 面板此刻显示着目标版本，把它一起交给管理器：宿主据此核验「装的到底是不是这个版本」，
    // 并在来源被钉死时用显式安装兜底（见 `update_dsh_plugins`）。
    const ref = latest === null ? id : { spec: id, version: latest }
    await runAction(id, 'update', () => manager.upgrade(ref))
  }

  async function onUpgradeAll() {
    if (upgradingAll || upgradable.length === 0)
      return
    toggleUpgradingAll(true)
    const targets = upgradable
    for (const plugin of targets)
      markBusy(plugin.id, 'update')
    try {
      await manager.upgrade(targets.map(plugin => (
        plugin.latest === null ? plugin.id : { spec: plugin.id, version: plugin.latest }
      )))
    }
    catch (e) {
      silence(e, 'plugin upgrade all: error already reported by the manager')
    }
    finally {
      for (const plugin of targets)
        clearBusy(plugin.id, 'update')
      toggleUpgradingAll(false)
    }
  }

  async function onRemove(id: string, name: string) {
    if (rowBusy(id))
      return
    try {
      await openDialog({
        status: 'danger',
        title: t('plugins.remove_confirm_title'),
        description: (
          <p>
            {t('plugins.remove_confirm_desc', { name })}
          </p>
        ),
        confirmText: t('plugins.uninstall'),
      })
    }
    catch (e) {
      silence(e, 'plugin remove: dialog cancelled')
      return
    }
    await runAction(id, 'remove', () => manager.uninstall(id))
  }

  /**
   * 新增安装入口：`manager.search` 只把解析到的版本与兼容性标记显示出来（只读，不改 Profile），
   * 安装本身一律交给 `manager.install`；不兼容由宿主拒绝后在管理器里弹授权气泡，面板不提前拦。
   */
  async function onInstall() {
    const refs = splitRefs(installRef, pickedSpec)
    if (refs.length === 0 || installing)
      return
    setInstalling(true)
    try {
      const results = await manager.search(refs)
      setSearchResults(results)
      setInstallRef('')
      setPickedSpec(null)
      await manager.install(refs)
    }
    catch (e) {
      silence(e, 'plugin install: error already reported by the manager')
    }
    finally {
      setInstalling(false)
    }
  }

  async function onDisable(id: string) {
    if (rowBusy(id))
      return
    const plugin = plugins.find(p => p.id === id)
    if (plugin?.internal) {
      try {
        await openDialog({
          status: 'warning',
          title: t('plugins.disable_builtin_confirm_title'),
          description: <p>{t('plugins.disable_builtin_confirm_desc', { name: plugin.name })}</p>,
          confirmText: t('plugins.disable'),
        })
      }
      catch (e) {
        silence(e, 'plugin disable: dialog cancelled')
        return
      }
    }
    await runAction(id, 'disable', () => manager.disable(id))
  }

  async function onEnable(id: string) {
    if (rowBusy(id))
      return
    await runAction(id, 'enable', () => manager.enable(id))
  }

  async function onSnapshot(id: string, name: string, hasSnapshot: boolean) {
    if (rowBusy(id))
      return
    if (hasSnapshot) {
      try {
        await openDialog({
          status: 'warning',
          title: t('plugins.snapshot_overwrite_title'),
          description: (
            <p>
              {t('plugins.snapshot_overwrite_desc', { name })}
            </p>
          ),
          confirmText: t('plugins.snapshot_overwrite_confirm'),
        })
      }
      catch (e) {
        silence(e, 'plugin snapshot: dialog cancelled')
        return
      }
    }
    markBusy(id, 'snapshot')
    try {
      await snapshot.mutateAsync(id)
    }
    catch (e) {
      silence(e, 'plugin snapshot: error already shown by mutation onError')
    }
    finally {
      clearBusy(id, 'snapshot')
    }
  }

  async function onRestore(id: string, name: string) {
    if (rowBusy(id))
      return
    try {
      await openDialog({
        status: 'warning',
        title: t('plugins.restore_confirm_title'),
        description: (
          <p>
            {t('plugins.restore_confirm_desc', { name })}
          </p>
        ),
        confirmText: t('plugins.restore'),
      })
    }
    catch (e) {
      silence(e, 'plugin restore: dialog cancelled')
      return
    }
    markBusy(id, 'restore')
    try {
      await restore.mutateAsync(id)
      // 还原期间后端已停止服务：复用 ui/config/backup 的「重启服务」toast 交互
      const key = toast(t('plugins.restore_restart_hint', { name }), {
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
    catch (e) {
      silence(e, 'plugin restore: error already shown by mutation onError')
    }
    finally {
      clearBusy(id, 'restore')
    }
  }

  async function onDeleteSnapshot(id: string, name: string) {
    if (rowBusy(id))
      return
    try {
      await openDialog({
        status: 'danger',
        title: t('plugins.snapshot_delete_title'),
        description: (
          <p>
            {t('plugins.snapshot_delete_desc', { name })}
          </p>
        ),
        confirmText: t('plugins.snapshot_delete_confirm'),
      })
    }
    catch (e) {
      silence(e, 'plugin delete-snapshot: dialog cancelled')
      return
    }
    markBusy(id, 'delete-snapshot')
    try {
      await deleteSnapshot.mutateAsync(id)
    }
    catch (e) {
      silence(e, 'plugin delete-snapshot: error already shown by mutation onError')
    }
    finally {
      clearBusy(id, 'delete-snapshot')
    }
  }

  function renderPluginRow(plugin: Plugin) {
    return (
      <PluginListItem
        key={plugin.id}
        plugin={plugin}
        advanced={advanced}
        rowBusy={rowBusy}
        busyWith={busyWith}
        onOpenHome={p => void openPluginHome(p)}
        onUpgrade={(id, latest) => void onUpgrade(id, latest)}
        onEnable={id => void onEnable(id)}
        onDisable={id => void onDisable(id)}
        onSnapshot={(id, name, hasSnapshot) => void onSnapshot(id, name, hasSnapshot)}
        onRestore={(id, name) => void onRestore(id, name)}
        onDeleteSnapshot={(id, name) => void onDeleteSnapshot(id, name)}
        onRemove={(id, name) => void onRemove(id, name)}
      />
    )
  }

  return (
    <div>
      <Panel.Header
        className="pb-3"
        title={t('plugins.title')}
        testId="dsh-config-panel-title"
        action={(
          <div className="flex shrink-0 items-center gap-3">
            <Switch
              size="sm"
              isSelected={advanced}
              onChange={() => toggleAdvanced()}
              aria-label={t('plugins.advanced_options')}
            >
              <Switch.Content className="gap-2">
                <Switch.Control>
                  <Switch.Thumb />
                </Switch.Control>
                <span className="text-xs font-medium text-muted">{t('plugins.advanced_options')}</span>
              </Switch.Content>
            </Switch>
            <If cond={upgradable.length}>
              <Tooltip delay={0}>
                <Button
                  size="sm"
                  variant="tertiary"
                  onPress={() => void onUpgradeAll()}
                  isDisabled={upgradingAll}
                >

                  <If cond={upgradingAll} then={<Spinner size="sm" color="current" />} else={<Rocket className="size-3.5" />} />
                  {t('plugins.upgrade_all')}
                </Button>
                <Tooltip.Content>
                  <p>
                    <If
                      cond={upgradable.length > 0}
                      then={t('plugins.upgrade_all_hint', { count: upgradable.length })}
                      else={t('plugins.upgrade_all_empty')}
                    />
                  </p>
                </Tooltip.Content>
              </Tooltip>
            </If>
            <Tooltip delay={0}>
              <Button
                size="sm"
                variant="primary"
                onPress={store.preinstall.open}
                isDisabled={store.preinstall.installing}
              >
                {t('preinstall.open_preset')}
              </Button>
              <Tooltip.Content>
                <p>{t('preinstall.settings_hint')}</p>
              </Tooltip.Content>
            </Tooltip>

          </div>
        )}
        description={t('plugins.panel_tooltip')}
      />

      <Panel.Loadable loading={manager.loading} error={manager.error}>
        <div className="flex flex-col gap-4">
          <PluginInstallBar
            installRef={installRef}
            setInstallRef={setInstallRef}
            installing={installing}
            searchResults={searchResults}
            onInstall={() => void onInstall()}
            onPickLocalDir={() => void onPickLocalDir()}
          />

          <If cond={advanced}>
            <div className="flex flex-col gap-1 px-1">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs font-medium text-ink">{t('plugins.hmr')}</span>
                <Switch
                  size="sm"
                  isSelected={hmr.data?.enabled ?? false}
                  isDisabled={hmr.isFetching || setHmr.isPending}
                  onChange={enabled => setHmr.mutate(enabled)}
                  aria-label={t('plugins.hmr')}
                >
                  <Switch.Content>
                    <Switch.Control>
                      <Switch.Thumb />
                    </Switch.Control>
                  </Switch.Content>
                </Switch>
              </div>
              <Description className="text-[10px] text-muted/70">{t('plugins.hmr_hint')}</Description>
              <If cond={hmr.data != null && !hmr.data.watching}>
                <Description className="text-[10px] text-warning">{t('plugins.hmr_idle')}</Description>
              </If>
            </div>
          </If>

          <If cond={managedPlugins.length > 0} else={<Empty>{t('plugins.empty')}</Empty>}>
            {managedPlugins.map(plugin => renderPluginRow(plugin))}
          </If>
          <If cond={internalPlugins.length > 0}>
            {/* 「内置插件」分组头：默认折叠，点标题展开/收起。内置插件由启动自愈维护，
                与可升级/可卸载的插件并列只会让用户误当作普通插件 */}
            <button
              type="button"
              className="flex items-center gap-1 px-1 pt-2 text-left text-xs font-medium text-muted"
              aria-expanded={showInternal}
              onClick={() => toggleShowInternal()}
            >
              <ChevronRight className={showInternal ? 'size-3.5 rotate-90' : 'size-3.5'} />
              {t('plugins.builtin_title', { count: internalPlugins.length })}
            </button>
            <If cond={showInternal}>
              {internalPlugins.map(plugin => renderPluginRow(plugin))}
            </If>
          </If>
        </div>
      </Panel.Loadable>

    </div>
  )
}
