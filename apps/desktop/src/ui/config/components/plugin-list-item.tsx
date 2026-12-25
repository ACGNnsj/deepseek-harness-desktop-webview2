import type { Plugin } from '@/store/modules/plugins'
import { CircleExclamation } from '@gravity-ui/icons'
import { Button, Chip, Spinner, Tooltip } from '@heroui/react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Ellipsis as TextEllipsis } from '@/components/ellipsis'
import { Item } from '@/components/item'
import { actionChip } from './plugin-list-item.logic'

interface PluginListItemProps {
  plugin: Plugin
  advanced: boolean
  rowBusy: (id: string) => boolean
  busyWith: (id: string, action: string) => boolean
  onOpenHome: (plugin: Plugin) => void
  onUpgrade: (id: string, latest: string | null) => void
  onEnable: (id: string) => void
  onDisable: (id: string) => void
  onSnapshot: (id: string, name: string, hasSnapshot: boolean) => void
  onRestore: (id: string, name: string) => void
  onDeleteSnapshot: (id: string, name: string) => void
  onRemove: (id: string, name: string) => void
}

/** 插件行：可管理插件列表与「内置插件」折叠分组共用同一行结构 */
export function PluginListItem({
  plugin,
  advanced,
  rowBusy,
  busyWith,
  onOpenHome,
  onUpgrade,
  onEnable,
  onDisable,
  onSnapshot,
  onRestore,
  onDeleteSnapshot,
  onRemove,
}: PluginListItemProps) {
  const { t } = useTranslation()

  return (
    <Item
      key={plugin.id}
      left={(
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-1">
            <If cond={plugin.error != null}>
              <Tooltip delay={0}>
                <Button
                  isIconOnly
                  size="sm"
                  variant="ghost"
                  className="size-6 shrink-0 text-danger"
                  aria-label={t('plugins.abnormal_tooltip')}
                >
                  <CircleExclamation />
                </Button>
                <Tooltip.Content className="max-w-[320px]">
                  <div className="space-y-1">
                    <p className="text-xs font-medium">
                      {t('plugins.abnormal_desc', { name: plugin.name })}
                    </p>
                    <p className="whitespace-pre-wrap break-all font-mono text-[11px] opacity-80">
                      {plugin.error?.message}
                    </p>
                  </div>
                </Tooltip.Content>
              </Tooltip>
            </If>
            <button
              type="button"
              data-testid={`plugin-title-${plugin.id}`}
              className="min-w-0 cursor-pointer truncate border-0 bg-transparent p-0 text-left text-sm font-medium leading-5 text-ink hover:underline"
              onClick={(event) => {
                event.stopPropagation()
                onOpenHome(plugin)
              }}
            >
              {plugin.name}
            </button>
            <If cond={plugin.version !== ''}>
              <code className="shrink-0 rounded bg-default px-1.5 py-0.5 font-mono text-[10px] leading-none text-muted">
                {plugin.version}
              </code>
            </If>
            <If cond={!plugin.internal && plugin.recommended}>
              <Chip size="sm" variant="soft" color="success" className="shrink-0 font-medium leading-none">
                {t('plugins.preset')}
              </Chip>
            </If>
            {/* 禁用态：patch 覆盖或 bundle 包被官方包级开关移出 bundles（issue #399） */}
            <If cond={plugin.disabled}>
              <Chip size="sm" variant="soft" color="default" className="leading-none">
                {t('plugins.disabled_badge')}
              </Chip>
            </If>
            <If cond={plugin.internal}>
              <code className="shrink-0 rounded bg-default px-1.5 py-0.5 font-mono text-[10px] leading-none text-muted">
                {t('plugins.builtin')}
              </code>
            </If>
          </div>
          <If cond={plugin.description !== ''}>
            <TextEllipsis lineClamp={2} className="text-xs text-muted">
              {plugin.description}
            </TextEllipsis>
          </If>
        </div>
      )}
      right={(
        <>
          {/* 升级入口仅在确有更新（updateAvailable）或插件异常（error，修复入口）时显示 */}
          <If cond={plugin.updateAvailable || plugin.error != null}>
            <Chip
              className={actionChip({ busy: rowBusy(plugin.id) })}
              variant="primary"
              color="accent"
              size="sm"
              onClick={() => { onUpgrade(plugin.id, plugin.latest) }}
            >
              <span className="flex items-center gap-1">
                <If cond={busyWith(plugin.id, 'update')} then={<Spinner size="sm" color="current" />} />
                {t('plugins.upgrade')}
                <If cond={plugin.latest != null && plugin.error == null}>
                  <span className="font-mono text-[10px] opacity-80 max-w-[80px] truncate">
                    {plugin.latest && plugin.latest.length >= 40 ? `${plugin.latest.slice(0, 8)}…` : plugin.latest}
                  </span>
                </If>
              </span>
            </Chip>
          </If>
          <If cond={plugin.disabled}>
            <Chip
              className={actionChip({ busy: rowBusy(plugin.id) })}
              variant="primary"
              color="accent"
              size="sm"
              onClick={() => { onEnable(plugin.id) }}
            >
              <span className="flex items-center gap-1">
                <If cond={busyWith(plugin.id, 'enable')} then={<Spinner size="sm" color="current" />} />
                {t('plugins.enable')}
              </span>
            </Chip>
          </If>
          <If cond={!plugin.disabled}>
            <Chip
              className={actionChip({ busy: rowBusy(plugin.id) })}
              size="sm"
              onClick={() => { onDisable(plugin.id) }}
            >
              <span className="flex items-center gap-1">
                <If cond={busyWith(plugin.id, 'disable')} then={<Spinner size="sm" color="current" />} />
                {t('plugins.disable')}
              </span>
            </Chip>
          </If>
          <If cond={!plugin.internal}>
            <If cond={advanced}>
              {/* 单插件快照：快照始终可用（已存在时覆盖确认）；还原/删除快照仅在
                  存在快照时显示。还原会停服务，还原后 toast 提示重启（issue #303） */}
              <Chip
                className={actionChip({ busy: rowBusy(plugin.id) })}
                variant="primary"
                color="accent"
                size="sm"
                onClick={() => { onSnapshot(plugin.id, plugin.name, plugin.hasSnapshot) }}
              >
                <span className="flex items-center gap-1">
                  <If cond={busyWith(plugin.id, 'snapshot')} then={<Spinner size="sm" color="current" />} />
                  {t('plugins.snapshot')}
                </span>
              </Chip>
              <If cond={plugin.hasSnapshot}>
                <Chip
                  className={actionChip({ busy: rowBusy(plugin.id) })}
                  variant="primary"
                  color="accent"
                  size="sm"
                  onClick={() => { onRestore(plugin.id, plugin.name) }}
                >
                  <span className="flex items-center gap-1">
                    <If cond={busyWith(plugin.id, 'restore')} then={<Spinner size="sm" color="current" />} />
                    {t('plugins.restore')}
                  </span>
                </Chip>
                <Chip
                  className={actionChip({ busy: rowBusy(plugin.id) })}
                  size="sm"
                  onClick={() => { onDeleteSnapshot(plugin.id, plugin.name) }}
                >
                  <span className="flex items-center gap-1">
                    <If cond={busyWith(plugin.id, 'delete-snapshot')} then={<Spinner size="sm" color="current" />} />
                    {t('plugins.delete_snapshot')}
                  </span>
                </Chip>
              </If>
            </If>
            <Chip
              className={actionChip({ busy: rowBusy(plugin.id) })}
              variant="primary"
              color="danger"
              size="sm"
              onClick={() => { onRemove(plugin.id, plugin.name) }}
            >
              <span className="flex items-center gap-1">
                <If cond={busyWith(plugin.id, 'remove')} then={<Spinner size="sm" color="current" />} />
                {t('plugins.uninstall')}
              </span>
            </Chip>
          </If>
        </>
      )}
    />
  )
}
