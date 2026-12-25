import type { PluginSearchResult } from '@/store/modules/plugins'
import { FolderOpen } from '@gravity-ui/icons'
import { Button, Chip, Input, Spinner, Tooltip } from '@heroui/react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { searchProblemKeys } from './plugin-install-bar.logic'

interface PluginInstallBarProps {
  installRef: string
  setInstallRef: (value: string) => void
  installing: boolean
  searchResults: PluginSearchResult[] | null
  onInstall: () => void
  onPickLocalDir: () => void
}

/** 安装入口：接受 npm spec（可逗号/空白分隔多个），搜索结果只作展示，安装统一入队 */
export function PluginInstallBar({
  installRef,
  setInstallRef,
  installing,
  searchResults,
  onInstall,
  onPickLocalDir,
}: PluginInstallBarProps) {
  const { t } = useTranslation()

  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <Input
          variant="secondary"
          className="h-8 flex-1 font-mono text-xs"
          placeholder={t('plugins.install_placeholder')}
          aria-label={t('plugins.install_placeholder')}
          value={installRef}
          onChange={(e) => { setInstallRef(e.target.value) }}
          onKeyDown={(e) => {
            if (e.key === 'Enter')
              onInstall()
          }}
        />
        <Button
          size="sm"
          variant="tertiary"
          className="h-8 shrink-0"
          isDisabled={installRef.trim() === ''}
          onPress={onInstall}
        >
          <span className="flex items-center gap-1">
            <If cond={installing} then={<Spinner size="sm" color="current" />} />
            {t('plugins.install')}
          </span>
        </Button>
        <Tooltip delay={0}>
          <Button
            isIconOnly
            size="sm"
            variant="tertiary"
            className="size-8 shrink-0"
            isDisabled={installing}
            aria-label={t('plugins.local_dir')}
            onPress={onPickLocalDir}
          >
            <FolderOpen />
          </Button>
          <Tooltip.Content className="max-w-[320px]">
            <p>{t('plugins.local_dir')}</p>
          </Tooltip.Content>
        </Tooltip>
      </div>
      <If cond={searchResults != null}>
        <div className="flex flex-col gap-1 px-1">
          {(searchResults ?? []).map((result) => {
            const requirementText = Object.entries(result.requirements ?? {})
              .map(([name, range]) => `${name} ${String(range)}`)
              .join(', ')
            return (
              <div key={result.spec} className="flex flex-col gap-0.5 text-[11px] text-muted">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 truncate font-mono">{result.spec}</span>
                  <If cond={result.version != null}>
                    <code className="shrink-0 rounded bg-default px-1.5 py-0.5 font-mono text-[10px]">
                      {result.version}
                    </code>
                  </If>
                  <If cond={result.compatible === false}>
                    <Chip size="sm" variant="soft" color="danger" className="shrink-0">
                      {t('plugins.search_incompatible_badge')}
                    </Chip>
                  </If>
                  <If cond={result.problem != null}>
                    <span className="shrink-0 text-danger">
                      {t(searchProblemKeys[result.problem ?? 'unknown'])}
                    </span>
                  </If>
                </div>
                <If cond={result.compatible === false && result.runtimeVersion != null}>
                  <span className="text-danger" data-testid="dsh-plugin-incompatible-detail">
                    <If cond={requirementText !== ''}>
                      {t('plugins.search_incompatible_detail', {
                        version: result.runtimeVersion,
                        requirements: requirementText,
                      })}
                    </If>
                    <If cond={requirementText === ''}>
                      {t('plugins.search_incompatible_runtime', {
                        version: result.runtimeVersion,
                      })}
                    </If>
                  </span>
                </If>
              </div>
            )
          })}
        </div>
      </If>
    </div>
  )
}
