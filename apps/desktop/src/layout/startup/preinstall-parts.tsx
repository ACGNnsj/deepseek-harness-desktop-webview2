import type { PluginProcess } from '@/store/modules/plugins'
import type { PreinstallPlugin } from '@/store/modules/preinstall'
import { ArrowUpRightFromSquare, Copy, PlugConnection } from '@gravity-ui/icons'
import { Button, Card, Chip, Switch } from '@heroui/react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { Ellipsis } from '@/components/ellipsis'
import { Logs } from '@/components/logs'
import { writeClipboardText } from '@/utils/clipboard'
import { PLUGIN_ICONS } from './preinstall.icons'

/**
 * 初始勾选态 = 已安装 + 推荐/修复/默认勾选（进入页面时的完整勾选集合）。
 * 用于和用户最终选择做 diff，得出 toInstall / toUninstall。
 *
 * 策略由 isFirstTime 决定：
 * - 首次安装引导（isFirstTime=true）：已安装 + 推荐/修复/默认勾选均默认勾上，
 *   但显式声明 `defaultUnchecked` 的推荐项不预选（标着「推荐」仍交由用户决定）
 * - 手动打开（isFirstTime=false）：只有已安装的插件才默认勾上（已卸载的推荐项不勾）
 */
export function initialCheckedSet(plugins: readonly PreinstallPlugin[], isFirstTime: boolean): Set<string> {
  return new Set(plugins.filter((p) => {
    // 超出支持上限的插件不可选：既不预选，也不参与安装 diff
    if (p.unsupported)
      return false
    if (p.installed)
      return true
    // 非首次场景：不推荐未安装的插件，避免已卸载的推荐项仍默认勾着
    if (!isFirstTime)
      return false
    if (p.defaultUnchecked)
      return false
    return p.recommended || p.fix || p.defaultChecked
  }).map(p => p.id))
}

const TRANSFER_PLUGINS = new Set(['dsh-neartoken'])

function localizedDescription(description: PreinstallPlugin['description'], language: string): string {
  const chinese = language.toLowerCase().startsWith('zh')
  const preferred = (chinese ? description.cn : description.en)?.trim()
  if (preferred)
    return preferred
  return (chinese ? description.en : description.cn)?.trim() ?? ''
}

/** 插件卡片：图标 + 名称 + 状态 chip 在顶，描述居中，开关居底部右侧 */
export function PluginCard({ plugin, checked, toUninstall, disabled, onToggle, onOpenRepo }: {
  plugin: PreinstallPlugin
  checked: boolean
  /** 已安装但被取消勾选 → 待卸载（警告 chip） */
  toUninstall: boolean
  disabled: boolean
  onToggle: (id: string, checked: boolean) => void
  onOpenRepo: (id: string) => void
}) {
  const { t, i18n } = useTranslation()
  const PluginIcon = PLUGIN_ICONS[plugin.id] ?? PlugConnection
  const transfer = TRANSFER_PLUGINS.has(plugin.id)
  const description = localizedDescription(plugin.description, i18n.resolvedLanguage || i18n.language || '')

  return (
    <Card
      className={`h-[120px] gap-1 bg-panel2 p-3 text-ink shadow-none transition-colors ${plugin.unsupported ? 'opacity-60' : 'hover:border-line-strong'}`}
    >
      <div className="flex min-w-0 items-center gap-1.5">
        <PluginIcon className="size-3.5" />
        <span className="min-w-0 flex-1 truncate text-[13px] font-medium text-ink">
          {plugin.name}
        </span>
        <If cond={plugin.recommended && !plugin.installed && !toUninstall && !plugin.unsupported}>
          <If cond={transfer}>
            <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
              {t('preinstall.transfer')}
            </Chip>
          </If>
          <Chip size="sm" variant="soft" color="success" className="shrink-0 font-medium">
            {t('preinstall.recommend')}
          </Chip>
        </If>
        <If cond={plugin.fix && !plugin.installed && !toUninstall && !plugin.unsupported}>
          <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
            {t('preinstall.fix')}
          </Chip>
        </If>
        <If cond={plugin.unsupported}>
          <Chip size="sm" variant="soft" color="danger" className="shrink-0 font-medium">
            {t('preinstall.unsupported_core')}
          </Chip>
        </If>
        <If cond={plugin.installed && !toUninstall}>
          <Chip size="sm" variant="soft" color="default" className="shrink-0 font-medium">
            {t('preinstall.installed')}
          </Chip>
        </If>
        <If cond={toUninstall}>
          <Chip size="sm" variant="soft" color="warning" className="shrink-0 font-medium">
            {t('preinstall.to_uninstall')}
          </Chip>
        </If>
        <If cond={plugin.new}>
          <Chip size="sm" variant="soft" color="accent" className="shrink-0 font-medium">
            {t('preinstall.new')}
          </Chip>
        </If>
      </div>

      <If cond={description !== ''}>
        <Ellipsis lineClamp={2} className="text-[11px] leading-[17px] text-muted my-auto" tooltipClassName="bg-panel text-ink border border-line">
          {description}
        </Ellipsis>
      </If>

      <div className="flex items-center justify-between gap-2">
        <Button
          isIconOnly
          size="sm"
          variant="ghost"
          className="size-6 shrink-0 text-muted"
          aria-label={t('preinstall.open_repo', { name: plugin.name })}
          onPress={() => onOpenRepo(plugin.id)}
        >
          <ArrowUpRightFromSquare className="size-3" />
        </Button>
        <Switch
          size="sm"
          isSelected={checked}
          isDisabled={disabled || plugin.unsupported}
          onChange={isSelected => onToggle(plugin.id, isSelected)}
          aria-label={plugin.name}
        >
          <Switch.Content>
            <Switch.Control>
              <Switch.Thumb />
            </Switch.Control>
          </Switch.Content>
        </Switch>
      </div>
    </Card>
  )
}

/** 日志控制台：dsh plugin 进程输出，顶部带复制按钮，样式与安装/加载页日志面板一致 */
export function LogPanel({ logs }: { logs: readonly string[] }) {
  const { t } = useTranslation()
  const text = logs.join('\n')

  async function copyLogs() {
    try {
      // 成功/失败提示由 writeClipboardText 统一给出，这里只记录日志
      await writeClipboardText(text || '', t('messages.log_copied'))
    }
    catch (err) {
      console.error('[Harness] copy preinstall logs failed:', err)
    }
  }

  return (
    <Logs
      logs={logs}
      limit={100}
      bodyClassName="max-h-[240px]"
      header={(
        <Button
          size="sm"
          variant="ghost"
          isIconOnly
          className="size-6 shrink-0"
          aria-label={t('buttons.copy')}
          onPress={copyLogs}
        >
          <Copy className="size-3.5" />
        </Button>
      )}
    />
  )
}

/** 被拒进程展示的精确版本清单：授权按精确 `包名@版本` 生效，因此原样展示 */
export function refusedVersions(process: PluginProcess): string {
  return (process.refusal?.versions ?? []).map(item => `${item.name}@${item.version}`).join('、')
}

