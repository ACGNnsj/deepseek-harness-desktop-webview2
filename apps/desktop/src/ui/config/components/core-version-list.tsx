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
    .filter(core => !(core.source === 'local' && !core.present))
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
  /** 「已废弃」分组头锚点：取重排后的首个已废弃行，避免分组头落进折叠区里 */
  const firstOrphanRow = displayRows.find(core => core.orphaned)

  // 本地核心是否有新版可更新：仅当存在更新的预打包发布时才显示「更新本地核心」。
  // 版本行按 releases 最新在前，取第一个**非预览版** app 版本作为"当前最新可用
  // 版本"（预览版不参与更新判定；本地版本已是最新时不再展示更新入口，避免
  // "已最新仍提示更新"）。
  const localVersion = localCore?.version ?? ''
  // 随包内核永远是最新候选的首行，但它是安装包自带的那份，不代表远程已有更新。
  const latestVersion = cores.find(c => c.source === 'app' && !c.bundled && !c.preview)?.version ?? ''
  const hasLocalUpdate = !!(localCore?.present && localVersion && latestVersion && compareVersions(localVersion, latestVersion) < 0)

  return (
    <div className="flex flex-col gap-4">
      {/* 本地核心提示：未检测到时说明如何安装。放在列表首位，先解释「为什么没有本地行」 */}
      <If cond={!localCore?.present}>
        <Empty size="sm">{t('core.local_missing_hint')}</Empty>
      </If>
      {displayRows.map(core => (
        <Fragment key={core.id}>
          {/* 「不兼容版本」分组头：默认折叠，点标题展开/收起 */}
          <If cond={core === incompatibleRows[0]}>
            <button
              type="button"
              className="flex items-center gap-1 px-1 pt-2 text-left text-xs font-medium text-muted"
              aria-expanded={showIncompatible}
              onClick={() => { setShowIncompatible(value => !value) }}
            >
              <ChevronRight className={showIncompatible ? 'size-3.5 rotate-90' : 'size-3.5'} />
              {t('core.incompatible_title', { count: incompatibleRows.length })}
            </button>
          </If>
          <If cond={core.orphaned && (core === firstOrphanRow)}>
            <div className="px-1 pt-2 text-xs font-medium text-muted">
              {t('core.orphaned_title')}
            </div>
          </If>
          <Item
            className={!showIncompatible && isUnsupportedCore(core) ? 'hidden' : undefined}
            onClick={core.present && !core.active && !isUnavailableApp(core)
              ? () => { onSelectCore(core) }
              : undefined}
            footer={(
              <If cond={core.source === 'app' && !!core.error}>
                <Description className="text-xs text-danger">
                  {t(core.error === 'CORE_VERSION_LEGACY_DIRECTORY' || core.error?.startsWith('CORE_VERSION_LEGACY_DIRECTORY:') ? 'core.legacy_directory_hint' : 'core.unavailable_hint')}
                </Description>
              </If>
            )}
            left={(
              <>
                <Label className="min-w-0 truncate font-mono text-sm font-medium text-ink">
                  {displayVersion(core)}
                </Label>
                {/* 随包内核（离线包）与用户 CLI 安装的本地核心都标记「本地」 */}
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
                {/* 预览版标记：Pre-release label 或 tag 命名判定的预览版，可下载安装但不参与更新提示 */}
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
                {/* 已下载：Chip 右侧的文件夹图标，点击打开所在目录 */}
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
                <If cond={!core.present}>
                  <Description className="min-w-0 text-xs text-muted">
                    {t('core.not_downloaded')}
                  </Description>
                </If>
              </>
            )}
            right={(
              <>
                {/* 已下载：切换（选中当前使用版本） */}
                <If cond={core.present}>
                  <Checkbox
                    isSelected={core.active}
                    isDisabled={busy || isUnavailableApp(core)}
                    onChange={() => { onSelectCore(core) }}
                    aria-label={core.version || core.id}
                    className="shrink-0"
                  >
                    <Checkbox.Content>
                      <Checkbox.Control>
                        <Checkbox.Indicator />
                      </Checkbox.Control>
                    </Checkbox.Content>
                  </Checkbox>
                </If>
                {/* 未下载（app 版本）：下载入口（进度与日志在右下角浮窗展示） */}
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
                {/* 已下载且非激活（app 版本）：卸载入口。随包内核随应用分发，就地安装的副本没有槽位目录，都不可卸载 */}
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
                {/* 本地核心：已是最新时不显示；有新版时提供更新入口（与预打包行同栏，统一布局） */}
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
            )}
          />
        </Fragment>
      ))}
    </div>
  )
}
