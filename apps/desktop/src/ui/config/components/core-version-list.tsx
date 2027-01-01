import type { HarnessCore } from '@/types'
import { ArrowRotateRight, ChevronRight, CircleArrowDown as DownloadIcon, FolderOpen } from '@gravity-ui/icons'
import { Button, Checkbox, Chip, Description, Label, Spinner } from '@heroui/react'
import { Fragment, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Empty } from '@/components/empty'
import { Item } from '@/components/item'
import { compareVersions } from '@/utils/core-version'
import { displayVersion, isUnavailableApp, isUnsupportedCore, isUnsupportedLocal } from './core-version-list.logic'

interface CoreVersionListProps {
  cores: HarnessCore[]
  busy: boolean
  busyId: string | null
  onSelectCore: (core: HarnessCore) => void
  onDownload: (core: HarnessCore) => void
  onOpenCoreDir: (core: HarnessCore) => void
  onRemove: (core: HarnessCore) => void
  onUpdateLocal: () => void
}

export function CoreVersionList({
  cores,
  busy,
  busyId,
  onSelectCore,
  onDownload,
  onOpenCoreDir,
  onRemove,
  onUpdateLocal,
}: CoreVersionListProps) {
  const { t } = useTranslation()
  /** 「不兼容版本」分组是否展开：默认折叠，旧版本不参与首选 */
  const [showIncompatible, setShowIncompatible] = useState(false)

  // 本地核心未检测到时不渲染 local 行（保留 local_missing_hint 提示）
  // 后端列表在部分缓存/旧版本返回路径中可能仍保持远程顺序，前端统一按版本从高到低排序。
  // 随包内核（离线包）固定置顶并标记「本地」，其后是本地核心与预打包核心。
  const rows = cores
    .filter(core => !(core.source === 'local' && !core.present && !core.error))
    .sort((a, b) => {
      if (a.bundled !== b.bundled)
        return a.bundled ? -1 : 1
      if (a.source !== b.source)
        return a.source === 'local' ? -1 : 1
      if (a.source === 'local')
        return 0
      // 后端可能从历史 package.json 得到带 src-/dsh-src- 前缀的版本，
      // 排序时使用 tag 作为兜底，避免当前激活版本被排到末尾。
      return -compareVersions(a.version || a.tag, b.version || b.tag)
    })
  const localCore = cores.find(c => c.source === 'local')
  const currentRows = rows.filter(core => !core.orphaned)
  const orphanRows = rows.filter(core => core.orphaned)
  const orderedRows = [...currentRows, ...orphanRows]
  const incompatibleRows = orderedRows.filter(core => isUnsupportedCore(core))
  const displayRows = [...orderedRows.filter(core => !isUnsupportedCore(core)), ...incompatibleRows]
  const displayGroups = displayRows.reduce<Array<{ key: string, rows: HarnessCore[] }>>((groups, core) => {
    const groupable = !core.bundled && !!core.version
    const existing = groupable
      ? groups.find(group =>
          group.rows.length === 1
          && group.rows[0].version === core.version
          && !group.rows[0].bundled
          && group.rows[0].source !== core.source)
      : undefined
    if (existing) {
      existing.rows.push(core)
    }
    else {
      groups.push({ key: `single:${core.id}`, rows: [core] })
    }
    return groups
  }, [])
  const incompatibleGroups = displayGroups.filter(group => isUnsupportedCore(group.rows[0]))
  /** 「已废弃」分组头锚点：取重排后的首个已废弃行，避免分组头落进折叠区里 */
  const firstOrphanGroup = displayGroups.find(group => group.rows.every(core => core.orphaned))

  // 本地核心是否有新版可更新：仅当存在更新的预打包发布时才显示「更新本地核心」。
  const localVersion = localCore?.version ?? ''
  const latestVersion = cores.find(c => c.source === 'app' && !c.bundled && !c.preview)?.version ?? ''
  const hasLocalUpdate = !!(localCore?.present && localVersion && latestVersion && compareVersions(localVersion, latestVersion) < 0)

  function renderCoreActions(core: HarnessCore, sourceLabel?: string) {
    const checkboxLabel = sourceLabel ? `${sourceLabel} ${core.version || core.id}` : (core.version || core.id)
    return (
      <>
        <If cond={core.present}>
          <Checkbox
            isSelected={core.active}
            isDisabled={busy || isUnavailableApp(core)}
            onChange={() => { onSelectCore(core) }}
            aria-label={checkboxLabel}
            className="shrink-0"
          >
            <Checkbox.Content>
              <Checkbox.Control>
                <Checkbox.Indicator />
              </Checkbox.Control>
            </Checkbox.Content>
          </Checkbox>
        </If>
        <If cond={!core.present && core.source === 'app'}>
          <Button
            size="sm"
            variant="tertiary"
            className="h-7 text-xs"
            isDisabled={busy}
            onClick={(event) => {
              event.stopPropagation()
              onDownload(core)
            }}
          >
            <DownloadIcon className="size-3.5" />
            {t('core.download')}
          </Button>
        </If>
        <If cond={core.present && !core.active && core.removable}>
          <Button
            size="sm"
            variant="tertiary"
            className="h-7 text-xs"
            isDisabled={busy}
            onClick={(event) => {
              event.stopPropagation()
              onRemove(core)
            }}
          >
            <If cond={busyId === core.id && busy} then={<Spinner size="sm" color="current" />} />
            {t('core.uninstall')}
          </Button>
        </If>
        <If cond={core.source === 'local' && core.present && hasLocalUpdate}>
          <Button
            size="sm"
            variant="tertiary"
            className="h-7 text-xs"
            isDisabled={busy}
            onClick={(event) => {
              event.stopPropagation()
              onUpdateLocal()
            }}
          >
            <If cond={busyId === core.id && busy} then={<Spinner size="sm" color="current" />} else={<ArrowRotateRight className="size-3.5" />} />
            {t('core.update_local')}
          </Button>
        </If>
      </>
    )
  }

  return (
    <div className="flex flex-col gap-4">
      <If cond={!localCore?.present && !localCore?.error}>
        <Empty size="sm">{t('core.local_missing_hint')}</Empty>
      </If>
      {displayGroups.map((group) => {
        const core = group.rows[0]
        const grouped = group.rows.length > 1
        const groupIncompatible = isUnsupportedCore(core)
        const groupOrphaned = group.rows.every(row => row.orphaned)
        return (
          <Fragment key={group.key}>
            <If cond={group === incompatibleGroups[0]}>
              <button
                type="button"
                className="flex items-center gap-1 px-1 pt-2 text-left text-xs font-medium text-muted"
                aria-expanded={showIncompatible}
                onClick={() => { setShowIncompatible(value => !value) }}
              >
                <ChevronRight className={showIncompatible ? 'size-3.5 rotate-90' : 'size-3.5'} />
                {t('core.incompatible_title', { count: incompatibleGroups.length })}
              </button>
            </If>
            <If cond={groupOrphaned && (group === firstOrphanGroup)}>
              <div className="px-1 pt-2 text-xs font-medium text-muted">
                {t('core.orphaned_title')}
              </div>
            </If>
            <If cond={!grouped}>
              <Item
                className={!showIncompatible && groupIncompatible ? 'hidden' : undefined}
                onClick={core.present && !core.active && !isUnavailableApp(core)
                  ? () => { onSelectCore(core) }
                  : undefined}
                footer={(
                  <If cond={!!core.error}>
                    <Description className="text-xs text-danger">
                      {core.source === 'local' ? t('core.local_unavailable_hint') : t(core.error === 'CORE_VERSION_LEGACY_DIRECTORY' || core.error?.startsWith('CORE_VERSION_LEGACY_DIRECTORY:') ? 'core.legacy_directory_hint' : 'core.unavailable_hint')}
                    </Description>
                  </If>
                )}
                left={(
                  <>
                    <Label className="min-w-0 truncate font-mono text-sm font-medium text-ink">
                      {core.source === 'local' && !core.present ? t('core.local_core') : displayVersion(core)}
                    </Label>
                    <If cond={core.source === 'local' || core.bundled}>
                      <Chip size="sm" variant="soft" color="accent" className="shrink-0 font-medium">
                        {t('core.local')}
                      </Chip>
                    </If>
                    <If cond={core.orphaned}>
                      <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
                        {t('core.orphaned')}
                      </Chip>
                    </If>
                    <If cond={core.preview}>
                      <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
                        {t('core.preview')}
                      </Chip>
                    </If>
                    <If cond={isUnsupportedLocal(core)}>
                      <Chip size="sm" variant="soft" color="danger" className="shrink-0 font-medium">
                        {t('core.local_unsupported')}
                      </Chip>
                    </If>
                    <If cond={core.present}>
                      <Button
                        size="sm"
                        variant="tertiary"
                        className="h-6 w-6 shrink-0 p-0"
                        isDisabled={busy}
                        aria-label={t('core.open_dir')}
                        onClick={(event) => {
                          event.stopPropagation()
                          onOpenCoreDir(core)
                        }}
                      >
                        <FolderOpen className="size-3.5" />
                      </Button>
                    </If>
                    <If cond={!core.present && core.source === 'app'}>
                      <Description className="min-w-0 text-xs text-muted">
                        {t('core.not_downloaded')}
                      </Description>
                    </If>
                  </>
                )}
                right={renderCoreActions(core)}
              />
            </If>
            <If cond={grouped}>
              <Item
                className={!showIncompatible && groupIncompatible ? 'hidden' : undefined}
                left={(
                  <>
                    <Label className="min-w-0 truncate font-mono text-sm font-medium text-ink">
                      {displayVersion(core)}
                    </Label>
                    <If cond={group.rows.some(row => row.orphaned)}>
                      <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
                        {t('core.orphaned')}
                      </Chip>
                    </If>
                    <If cond={group.rows.some(row => row.preview)}>
                      <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
                        {t('core.preview')}
                      </Chip>
                    </If>
                  </>
                )}
                footer={(
                  <div className="flex flex-col gap-1.5" data-testid="dsh-core-source-list">
                    {group.rows.map((row) => {
                      const label = row.source === 'local' ? t('core.local') : t('core.managed')
                      return (
                        <div key={row.id} className="flex items-center justify-between gap-2 rounded-md bg-panel/50 px-2 py-1.5" data-testid={`dsh-core-source-${row.source}`}>
                          <div className="flex min-w-0 items-center gap-1">
                            <Chip size="sm" variant="soft" color={row.source === 'local' ? 'accent' : 'default'} className="shrink-0 font-medium">
                              {label}
                            </Chip>
                            <If cond={isUnsupportedLocal(row)}>
                              <Chip size="sm" variant="soft" color="danger" className="shrink-0 font-medium">
                                {t('core.local_unsupported')}
                              </Chip>
                            </If>
                            <If cond={row.orphaned && !groupOrphaned}>
                              <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
                                {t('core.orphaned')}
                              </Chip>
                            </If>
                            <If cond={row.present}>
                              <Button
                                size="sm"
                                variant="tertiary"
                                className="h-6 w-6 shrink-0 p-0"
                                isDisabled={busy}
                                aria-label={`${t('core.open_dir')} ${label}`}
                                onClick={(event) => {
                                  event.stopPropagation()
                                  onOpenCoreDir(row)
                                }}
                              >
                                <FolderOpen className="size-3.5" />
                              </Button>
                            </If>
                            <If cond={!row.present && row.source === 'app'}>
                              <Description className="min-w-0 text-xs text-muted">
                                {t('core.not_downloaded')}
                              </Description>
                            </If>
                            <If cond={row.source === 'app' && !!row.error}>
                              <Description className="text-xs text-danger">
                                {t(row.error === 'CORE_VERSION_LEGACY_DIRECTORY' || row.error?.startsWith('CORE_VERSION_LEGACY_DIRECTORY:') ? 'core.legacy_directory_hint' : 'core.unavailable_hint')}
                              </Description>
                            </If>
                          </div>
                          <div className="flex shrink-0 items-center gap-1.5">
                            {renderCoreActions(row, label)}
                          </div>
                        </div>
                      )
                    })}
                  </div>
                )}
              />
            </If>
          </Fragment>
        )
      })}
    </div>
  )
}
