import type { PluginsStore } from './store-types'
import type {
  BlockedRefusal,
  PluginGroup,
  PluginProcess,
  PluginProcessResult,
  PluginProcessType,
} from './types'
import type { ToastCloseReason } from '@/utils/toast'
import i18next from 'i18next'
import { toast } from '@/utils/toast'

const PROGRESS_ONE: Record<PluginProcessType, string> = {
  install: 'plugins.progress_install_one',
  upgrade: 'plugins.progress_upgrade_one',
  uninstall: 'plugins.progress_uninstall_one',
  disable: 'plugins.progress_disable_one',
  enable: 'plugins.progress_enable_one',
}

const PROGRESS_MANY: Record<PluginProcessType, string> = {
  install: 'plugins.progress_install_many',
  upgrade: 'plugins.progress_upgrade_many',
  uninstall: 'plugins.progress_uninstall_many',
  disable: 'plugins.progress_disable_many',
  enable: 'plugins.progress_enable_many',
}

const RESULT_SUCCESS: Record<PluginProcessType, string> = {
  install: 'plugins.result_install_success',
  upgrade: 'plugins.result_upgrade_success',
  uninstall: 'plugins.result_uninstall_success',
  disable: 'plugins.result_disable_success',
  enable: 'plugins.result_enable_success',
}

const RESULT_FAILED: Record<PluginProcessType, string> = {
  install: 'plugins.result_install_failed',
  upgrade: 'plugins.result_upgrade_failed',
  uninstall: 'plugins.result_uninstall_failed',
  disable: 'plugins.result_disable_failed',
  enable: 'plugins.result_enable_failed',
}

const BLOCK_TITLE: Record<BlockedRefusal['kind'], string> = {
  'incompatible': 'plugins.blocked_incompatible_title',
  'policy': 'plugins.blocked_policy_title',
  'update-hold': 'plugins.hold_title',
}

const BLOCK_DESC: Record<BlockedRefusal['kind'], string> = {
  'incompatible': 'plugins.blocked_incompatible_desc',
  'policy': 'plugins.blocked_policy_desc',
  'update-hold': 'plugins.hold_desc',
}

export const NOOP_MESSAGE: Record<PluginProcessType, string> = {
  install: 'plugins.already_absent',
  upgrade: 'plugins.no_change',
  uninstall: 'plugins.already_absent',
  disable: 'plugins.no_change',
  enable: 'plugins.no_change',
}

export const LOG_LIMIT = 200

export function nextGroupId(type: PluginProcessType): string {
  return `${type}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export function errorCode(message: string): string | undefined {
  return /^([A-Z][A-Z0-9_]+):/.exec(message)?.[1]
}

export const presenterActions = {
  block(group: PluginGroup, process: PluginProcess, refusal: BlockedRefusal, presenter: boolean): void {
    process.status = 'unauthorized'
    process.refusal = refusal
    this.pushLog('error', i18next.t('plugins.not_authorized', { name: process.name }), group.id, process.id)
    if (!presenter)
      return
    const versions = refusal.versions.map(item => `${item.name}@${item.version}`).join('、')
    process.approvalKey = toast(i18next.t(BLOCK_TITLE[refusal.kind], { name: process.name }), {
      variant: refusal.kind === 'incompatible' ? 'danger' : 'warning',
      timeout: 0,
      // 授权气泡必须一直可点：被新气泡挤掉后没人能再授权它，队列会永远停在等待授权上
      sticky: true,
      description: i18next.t(BLOCK_DESC[refusal.kind], { blocked: versions }),
      actionProps: {
        children: i18next.t('buttons.authorize'),
        onPress: () => {
          void this.approve(process.spec)
        },
      },
      onClose: (reason: ToastCloseReason) => {
        if (reason !== 'dismissed')
          return
        void this.reject(process.spec)
      },
    })
  },

  finish(groupId: string, process: PluginProcess, result: PluginProcessResult): void {
    const group = this.groups.find(item => item.id === groupId)
    // 幂等：cancel 会先给仍在运行的进程结算 'cancelled'，被中断的宿主调用随后 reject
    // 回来时不能再次记账，否则结果、提示与事件都会重复。
    if (group === undefined || !group.pending.includes(process.id)) {
      this.detach(process.id)
      return
    }
    group.pending = group.pending.filter(id => id !== process.id)
    group.results = [...group.results, result]
    if (!result.ok) {
      this.pushLog('error', result.error ?? i18next.t('plugins.action_failed'), groupId, process.id)
    }
    this.detach(process.id)
  },

  progressTargets(): PluginProcess[] {
    return this.processes.filter(process => process.status !== 'unauthorized')
  },

  progressTitle(processes: PluginProcess[]): string {
    const first = processes[0]
    if (processes.length >= 2) {
      const types = new Set(processes.map(process => process.type))
      return types.size === 1
        ? i18next.t(PROGRESS_MANY[first.type], { count: processes.length })
        : i18next.t('plugins.progress_many', { count: processes.length })
    }
    return i18next.t(PROGRESS_ONE[first.type], { name: first.name })
  },

  syncProgress(): void {
    const processes = this.progressTargets()
    // 提示权只由入队时的 toast 选项决定：面板关闭（presenter 卸载）不该让仍在跑的队列
    // 失去进度气泡与授权入口。
    const wanted = processes.length > 0
      && this.groups.some(group => group.options.toast)
    if (!wanted) {
      this.hideProgress()
      return
    }
    const title = this.progressTitle(processes)
    const description = this.progressDetail === '' ? undefined : this.progressDetail
    // 结果 Toast 会把共享气泡挤出可见限额（见 MAX_VISIBLE_TOASTS）：被淘汰的 key 其
    // update 静默失效，若继续沿用，后续组就完全没有进度提示，故按「已死」重建。
    const current = this.progressKey
    if (current === null || !toast.isActive(current))
      this.progressKey = toast(title, { timeout: 0, isLoading: true, description })
    else
      toast.update(current, { title, isLoading: true, description })
    const key = this.progressKey
    processes.forEach((process) => {
      process.progressKey = key ?? undefined
    })
  },

  hideProgress(): void {
    if (this.progressKey !== null) {
      toast.close(this.progressKey)
      this.progressKey = null
    }
    this.progressDetail = ''
    this.processes.forEach((process) => {
      process.progressKey = undefined
    })
  },

  /** 安装日志的末行即加载气泡的副标题（HeroUI 默认气泡的 description 直接读条目 content） */
  setProgressDetail(line: string): void {
    const current = this.progressKey
    if (current === null || !toast.isActive(current))
      return
    this.progressDetail = line
    toast.update(current, { description: line })
  },

  /**
   * 结果提示：整条队列（一次入队的多个组）跑完才汇报一次。
   *
   * 每个组各自弹结果会互相盖住——用户只看到最后一条，前面失败的原因全被顶掉。因此把结果
   * 攒到队列排空再统一汇报（见 [`presentQueueResults`](self)）。
   */
  presentResults(group: PluginGroup, results: PluginProcessResult[]): void {
    if (!group.options.toast)
      return
    this.queueResults.push(...results)
    if (this.groups.length > 0)
      return
    const pending = this.queueResults
    this.queueResults = []
    this.presentQueueResults(pending)
  },

  presentQueueResults(results: PluginProcessResult[]): void {
    if (results.length === 0)
      return
    const succeeded = results.filter(result => result.ok).length
    // 汇总不允许有看不见的桶：升级点名的目标版本没装上必定带 `error`，会落进 `failed`；
    // 只有卸载/禁用本来无事可做（already-absent）才算「无需变更」。用户自己取消或拒绝授权
    // 的项（cancelled / rejected）既不算成功也不算失败，也不再追着提示（见 m07292/m07436）。
    const noop = results.filter(result => result.reason === 'already-absent').length
    const failed = results.filter(
      result => !result.ok
        && result.reason !== 'already-absent'
        && result.reason !== 'cancelled'
        && result.reason !== 'rejected',
    ).length
    if (results.length === 1) {
      const [result] = results
      // 用户自己的选择（取消 / 拒绝授权）不再补一条错误提示追问他；其余结果无论成败都要
      // 说出来（失败带 `description: result.error`），否则用户会以为操作没发生。
      if (result.reason === 'cancelled' || result.reason === 'rejected')
        return
      const title = i18next.t(
        result.ok ? RESULT_SUCCESS[result.process.type] : RESULT_FAILED[result.process.type],
        { name: result.process.name },
      )
      toast(
        title,
        result.ok ? { variant: 'default' } : { variant: 'danger', description: result.error },
      )
      return
    }
    const parts = [
      succeeded > 0 ? i18next.t('plugins.queue_summary_success', { count: succeeded }) : '',
      failed > 0 ? i18next.t('plugins.queue_summary_failed', { count: failed }) : '',
      noop > 0 ? i18next.t('plugins.queue_summary_skipped', { count: noop }) : '',
    ].filter(part => part !== '')
    // 每一项都是用户自己的选择时没有任何收支可报，别弹一条空汇总气泡追问他。
    if (parts.length === 0)
      return
    toast(i18next.t('plugins.queue_summary'), {
      description: parts.join(' · '),
      variant: failed > 0 ? 'danger' : 'default',
    })
  },

} satisfies ThisType<PluginsStore>
