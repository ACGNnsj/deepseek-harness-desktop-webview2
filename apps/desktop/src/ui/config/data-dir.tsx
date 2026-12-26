import { Folder } from '@gravity-ui/icons'
import { Alert, Button, Description, Input, Spinner } from '@heroui/react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Panel } from '@/components/panel'
import { PathValue } from '@/components/path-value'
import { useDataDir } from '@/hooks/use-data-dir'
import { formatBytes } from '@/utils/format-bytes'

/**
 * 数据目录面板（issue #871）。
 *
 * 数据目录的唯一真相是**用户级 DSH_HOME 环境变量**：这里既不改 app 配置、
 * 也不做联接/软链，只做「复制到新位置 → 校验 → 旧目录改名保底 → 改写变量」，
 * 因此面板只负责收集目标与展示预检，真正的搬家在 Rust 侧阻塞线程里跑。
 */
export function ConfigDataDir() {
  const { t } = useTranslation()
  const {
    status,
    entriesLoading,
    entriesError,
    backups,
    sortedEntries,
    visibleEntries,
    hasMoreEntries,
    showAllEntries,
    toggleShowAllEntries,
    parent,
    leaf,
    setLeaf,
    leafHint,
    plan,
    planReady,
    progress,
    progressPercentage,
    logs,
    busy,
    previewPending,
    migratePending,
    rollbackPending,
    handleReveal,
    handlePick,
    handlePreview,
    handleMigrate,
    handleRollback,
  } = useDataDir()

  return (
    <div className="space-y-3">
      <Panel.Header
        title={t('config.dataDir')}
        description={t('data_dir.description')}
        testId="dsh-config-panel-title"
        action={(
          <Button size="sm" variant="primary" className="h-8" onPress={() => handleReveal(status?.dataDir ?? '')}>
            <Folder className="size-3.5" />
            <span>{t('data_dir.reveal')}</span>
          </Button>
        )}
      />

      <div>
        <If cond={status !== null}>
          <div className="divide-y divide-line/50 px-1">
            <div className="flex items-center justify-between gap-4 py-3">
              <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.current')}</span>
              <PathValue path={status?.dataDir ?? ''} className="min-w-0 truncate text-right font-mono text-xs leading-4 text-muted" />
            </div>
            <div className="flex items-center justify-between gap-4 py-3">
              <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.default_dir')}</span>
              <PathValue path={status?.defaultDir ?? ''} className="min-w-0 truncate text-right font-mono text-xs leading-4 text-muted" />
            </div>
            <div className="flex items-center justify-between gap-4 py-3">
              <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.env_override')}</span>
              <If cond={(status?.envOverride ?? '') === ''} else={<PathValue path={status?.envOverride ?? ''} className="min-w-0 truncate text-right font-mono text-xs leading-4 text-muted" />}>
                <span className="min-w-0 truncate text-right text-xs leading-4 text-muted">{t('data_dir.env_unset')}</span>
              </If>
            </div>
          </div>
        </If>

        <If cond={status !== null && !status.supported}>
          <div className="mt-3 px-1">
            <Alert status="warning" className="gap-2">
              <Alert.Indicator />
              <Alert.Content>
                <Alert.Description data-testid="dsh-data-dir-unsupported">
                  <If cond={status?.debugBuild === true} else={t('data_dir.unsupported')}>
                    {t('data_dir.debug_hint')}
                  </If>
                </Alert.Description>
              </Alert.Content>
            </Alert>
          </div>
        </If>

        <If cond={status?.supported === true}>
          <div className="divide-y divide-line/50 border-t border-line/60 px-1">
            <div className="flex flex-col gap-0.5 py-3">
              <span className="text-[13px] font-medium leading-5 text-ink">{t('data_dir.migrate_title')}</span>
              <Description className="text-xs leading-4 text-muted">{t('data_dir.migrate_desc')}</Description>
            </div>
            <div className="flex items-center justify-between gap-4 py-3">
              <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.parent_label')}</span>
              <div className="flex min-w-0 flex-1 items-center justify-end gap-1.5">
                <If cond={parent === ''} else={<PathValue path={parent} className="min-w-0 truncate text-right font-mono text-xs leading-4 text-muted" />}>
                  <span className="min-w-0 truncate text-right text-xs leading-4 text-muted">{t('data_dir.parent_unset')}</span>
                </If>
                <Button size="sm" variant="tertiary" className="h-8 shrink-0" isDisabled={busy} onPress={handlePick}>
                  <span>{t('data_dir.pick')}</span>
                </Button>
              </div>
            </div>
            <div className="py-3">
              <div className="flex items-center justify-between gap-4">
                <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.leaf_label')}</span>
                <Input
                  variant="secondary"
                  className="h-8 w-[220px]"
                  placeholder={t('data_dir.leaf_placeholder')}
                  value={leaf}
                  onChange={e => setLeaf(e.target.value)}
                  aria-label={t('data_dir.leaf_label')}
                />
              </div>
              <If cond={leafHint !== ''}>
                <Description className="mt-1 text-right text-xs leading-4 text-danger">{leafHint}</Description>
              </If>
            </div>
            <div className="flex items-center justify-end gap-2 py-3">
              <Button
                size="sm"
                variant="tertiary"
                className="h-8"
                isDisabled={busy || parent === '' || leafHint !== ''}
                onPress={handlePreview}
              >
                <If cond={previewPending}>
                  <Spinner size="sm" color="current" />
                </If>
                <span>{t('data_dir.preview')}</span>
              </Button>
              <Button
                size="sm"
                variant="primary"
                className="h-8"
                isDisabled={busy || !planReady || !plan.enoughSpace}
                onPress={handleMigrate}
              >
                <If cond={migratePending}>
                  <Spinner size="sm" color="current" />
                </If>
                <span>{t('data_dir.migrate_action')}</span>
              </Button>
            </div>
            <If cond={planReady}>
              <div className="divide-y divide-line/50">
                <div className="flex items-center justify-between gap-4 py-3">
                  <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.plan_source')}</span>
                  <PathValue path={plan.source} className="min-w-0 truncate text-right font-mono text-xs leading-4 text-muted" />
                </div>
                <div className="flex items-center justify-between gap-4 py-3">
                  <span className="shrink-0 text-[13px] font-medium leading-5 text-ink">{t('data_dir.plan_target')}</span>
                  <PathValue path={plan.target} className="min-w-0 truncate text-right font-mono text-xs leading-4 text-muted" />
                </div>
                <div className="grid grid-cols-2 gap-x-6 gap-y-1.5 py-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs leading-4 text-muted">{t('data_dir.plan_size')}</span>
                    <span className="font-mono text-xs leading-4 tabular-nums text-ink">{formatBytes(plan.totalBytes)}</span>
                  </div>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs leading-4 text-muted">{t('data_dir.plan_files')}</span>
                    <span className="font-mono text-xs leading-4 tabular-nums text-ink">{plan.totalFiles}</span>
                  </div>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs leading-4 text-muted">{t('data_dir.plan_free')}</span>
                    <span className="font-mono text-xs leading-4 tabular-nums text-ink">{formatBytes(plan.targetFreeBytes)}</span>
                  </div>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs leading-4 text-muted">{t('data_dir.plan_links')}</span>
                    <span className="font-mono text-xs leading-4 tabular-nums text-ink">{plan.links}</span>
                  </div>
                </div>
                <If cond={plan.remembered}>
                  <Description className="py-3 text-xs leading-4 text-muted">{t('data_dir.plan_remembered')}</Description>
                </If>
                <If cond={!plan.parentExists}>
                  <Description className="py-3 text-xs leading-4 text-muted">{t('data_dir.plan_parent_missing')}</Description>
                </If>
                <If cond={!plan.enoughSpace}>
                  <Description className="py-3 text-xs leading-4 text-danger">{t('data_dir.plan_no_space')}</Description>
                </If>
              </div>
            </If>
          </div>
        </If>
      </div>

      <If cond={progress !== null}>
        <div className="px-1">
          <Panel.Progress percentage={progressPercentage} logs={logs} />
        </div>
      </If>

      <div className={status?.supported === true ? 'border-t border-line/60' : undefined}>
        <div className="flex flex-col gap-0.5 px-1 py-3">
          <span className="text-[13px] font-medium leading-5 text-ink">{t('data_dir.usage_title')}</span>
          <Description className="text-xs leading-4 text-muted">{t('data_dir.usage_desc')}</Description>
        </div>
        <Panel.Loadable loading={entriesLoading} loadingLabel={t('data_dir.usage_loading')} error={entriesError}>
          <If
            cond={sortedEntries.length === 0}
            else={(
              <div className="divide-y divide-line/50 border-t border-line/50 px-1">
                {visibleEntries.map(entry => (
                  <div key={entry.path} className="flex items-center justify-between gap-4 py-3">
                    <span className="min-w-0 truncate font-mono text-xs leading-4 text-muted">{entry.name}</span>
                    <Description className="shrink-0 font-mono text-xs leading-4 text-muted">
                      {formatBytes(entry.bytes)}
                      {' · '}
                      {t('data_dir.entry_files', { count: entry.files })}
                    </Description>
                  </div>
                ))}
                <If cond={hasMoreEntries}>
                  <div className="flex items-center justify-end py-3">
                    <Button
                      size="sm"
                      variant="tertiary"
                      className="h-7"
                      onPress={toggleShowAllEntries}
                    >
                      <span>
                        {showAllEntries ? t('data_dir.show_less') : t('data_dir.show_all', { count: sortedEntries.length })}
                      </span>
                    </Button>
                  </div>
                </If>
              </div>
            )}
          >
            <div className="flex flex-col gap-0.5 border-t border-line/50 px-1 py-3">
              <span className="text-[13px] font-medium leading-5 text-ink">{t('data_dir.entries_empty')}</span>
              <Description className="text-xs leading-4 text-muted">{t('data_dir.entries_empty_desc')}</Description>
            </div>
          </If>
        </Panel.Loadable>
      </div>

      <If cond={status?.rollbackAvailable === true}>
        <div className="border-t border-line/60">
          <div className="flex flex-col gap-0.5 px-1 py-3">
            <span className="text-[13px] font-medium leading-5 text-ink">{t('data_dir.rollback_title')}</span>
            <Description className="text-xs leading-4 text-muted">{t('data_dir.rollback_desc')}</Description>
          </div>
          <div className="divide-y divide-line/50 border-t border-line/50 px-1">
            {backups.map(backup => (
              <div key={backup.path} className="flex items-center justify-between gap-4 py-3">
                <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="min-w-0 truncate font-mono text-xs leading-4 text-ink">{backup.stamp}</span>
                    <Description className="shrink-0 font-mono text-xs leading-4 text-muted">
                      {t('data_dir.backup_sessions', { count: backup.sessions })}
                    </Description>
                  </div>
                  <PathValue path={backup.path} className="min-w-0 truncate font-mono text-xs leading-4 text-muted" />
                  <If cond={backup.sessions === 0}>
                    <Description className="text-xs leading-4 text-danger">{t('data_dir.backup_no_sessions')}</Description>
                  </If>
                </div>
                <Button
                  size="sm"
                  variant="tertiary"
                  className="h-8 shrink-0"
                  isDisabled={busy}
                  onPress={() => handleRollback(backup)}
                >
                  <If cond={rollbackPending}>
                    <Spinner size="sm" color="current" />
                  </If>
                  <span>{t('data_dir.rollback_action')}</span>
                </Button>
              </div>
            ))}
          </div>
        </div>
      </If>

    </div>
  )
}
