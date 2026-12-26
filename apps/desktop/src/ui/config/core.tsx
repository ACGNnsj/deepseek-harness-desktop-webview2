import { ArrowRotateRight } from '@gravity-ui/icons'
import { Button, Description, ListBox, Select, Spinner, Switch } from '@heroui/react'
import { useToggle, useWatch } from '@reause/core'
import { useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Panel } from '@/components/panel'
import { PathValue } from '@/components/path-value'
import { queryKeys } from '@/config/query-keys'
import { useCoreConfig } from '@/hooks/use-core-config'
import { loadRemoteMachines } from '@/hooks/use-remote'
import { CoreCleanupCard } from './components/core-cleanup-card'
import { CoreDownloadPanel } from './components/core-download-panel'
import { CoreVersionList } from './components/core-version-list'
import { RemoteCoreList } from './components/remote-core'

const LOCAL_TARGET_ID = 'local'
const REMOTE_TARGET_PREFIX = 'remote:'

export function ConfigCore() {
  const { t } = useTranslation()
  const {
    cores,
    loading,
    error,
    busy,
    busyId,
    refreshing,
    activeCoreAsar,
    asarLoading,
    bundledBuild,
    localCoreActive,
    depsRoot,
    depsRootPath,
    depsRootMovable,
    depsProgress,
    depsLogs,
    depsProgressPercentage,
    migrateDepsRootPending,
    onDepsRootChange,
    onSelectCore,
    onDownload,
    onOpenCoreDir,
    onRemove,
    onUpdateLocal,
    onRefresh,
    onCoreAsarChange,
    cleanupPreview,
    cleanupPreviewError,
    cleanupPreviewFetching,
    cleanupPending,
    cleanupDeps,
  } = useCoreConfig()

  const [advanced, toggleAdvanced] = useToggle()
  /** 面板一次只管理一个目标：本机，或某台远端机器 */
  const [targetId, setTargetId] = useState(LOCAL_TARGET_ID)
  const remoteMachinesQuery = useQuery({ queryKey: queryKeys.remoteMachines, queryFn: loadRemoteMachines })
  const remoteMachines = remoteMachinesQuery.data?.machines ?? []
  const selectedMachineId = targetId.startsWith(REMOTE_TARGET_PREFIX) ? targetId.slice(REMOTE_TARGET_PREFIX.length) : undefined
  const isLocalTarget = selectedMachineId === undefined

  useWatch([remoteMachines, targetId], () => {
    if (selectedMachineId !== undefined && !remoteMachines.some(machine => machine.id === selectedMachineId))
      setTargetId(LOCAL_TARGET_ID)
  })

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
              onPress={() => onRefresh(selectedMachineId)}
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
                      onChange={onCoreAsarChange}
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
                          isDisabled={busy || migrateDepsRootPending || !depsRootMovable}
                          aria-label={t('core.deps_root_change')}
                          onPress={onDepsRootChange}
                        >
                          <If cond={migrateDepsRootPending} then={<Spinner size="sm" color="current" />} />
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
                    percentage={depsProgressPercentage}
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
                onOpenCoreDir={onOpenCoreDir}
                onRemove={onRemove}
                onUpdateLocal={onUpdateLocal}
              />
            </div>
          </Panel.Loadable>
          <CoreCleanupCard
            t={t}
            preview={cleanupPreview}
            error={cleanupPreviewError}
            previewFetching={cleanupPreviewFetching}
            busy={busy}
            cleanupPending={cleanupPending}
            runDeps={cleanupDeps}
          />
        </>
      </If>
      <If cond={selectedMachineId !== undefined}>
        <RemoteCoreList machineId={selectedMachineId!} />
      </If>
    </div>
  )
}
