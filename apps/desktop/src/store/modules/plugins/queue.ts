import type { PluginsStore } from './store-types'
import type {
  PluginGroup,
  PluginProcess,
  PluginProcessReason,
  PluginProcessResult,
  PluginProcessType,
  PluginRef,
  PluginsManagerRuntime,
} from './types'
import i18next from 'i18next'
import { commands, unwrapIpc } from '@/ipc'
import { toast } from '@/utils/toast'
import { triggerPluginsManagerEvent } from './events'

import { errorMessage, nextGroupId, NOOP_MESSAGE } from './presenter'

import { errorCode, normalizeRef, normalizeRefs, parseBlockedRefusal, parseUpdateFailures, refusalNames } from './utils'

const MAX_ATTEMPTS = 8

export const queueActions = {
  enqueue(
    type: PluginProcessType,
    refs: PluginRef | PluginRef[],
    options: PluginsManagerRuntime,
  ): Promise<PluginProcessResult[]> {
    const normalized = normalizeRefs(refs)
    const groupId = nextGroupId(type)
    const created: PluginProcess[] = normalized.map((ref, index) => ({
      id: `${groupId}#${index}`,
      groupId,
      type,
      status: 'pending',
      spec: ref.spec,
      name: ref.name,
      ...(ref.version === undefined ? {} : { version: ref.version }),
    }))
    let resolveDone: (results: PluginProcessResult[]) => void = () => {}
    const done = new Promise<PluginProcessResult[]>((resolve) => {
      resolveDone = resolve
    })
    const group: PluginGroup = {
      id: groupId,
      type,
      status: 'pending',
      processIds: created.map(process => process.id),
      attempt: 0,
      pending: created.map(process => process.id),
      results: [],
      done,
      resolveDone,
      options,
    }
    this.processes = [...this.processes, ...created]
    this.groups = [...this.groups, group]
    this.pushLog('info', i18next.t('plugins.log_enqueued', { count: created.length }), groupId)
    this.syncProgress()
    void this.drain()
    return done
  },

  async drain(): Promise<void> {
    if (this.activeGroupId !== null)
      return
    const group = this.groups.find(item => item.status === 'pending')
    if (!group)
      return
    this.activeGroupId = group.id
    group.status = 'active'
    try {
      await this.runGroup(group)
    }
    finally {
      this.activeGroupId = null
      void this.drain()
    }
  },

  async runGroup(group: PluginGroup): Promise<void> {
    this.syncProgress()
    while (group.pending.length > 0) {
      const targets = group.pending
        .map(id => this.processes.find(process => process.id === id))
        .filter((process): process is PluginProcess => process !== undefined && process.status === 'pending')
      if (this.cancelling)
        break
      if (targets.length === 0) {
        this.hideProgress()
        await new Promise<void>((resolve) => {
          group.resume = resolve
        })
        group.resume = undefined
        this.syncProgress()
        continue
      }
      if (group.attempt >= MAX_ATTEMPTS) {
        targets.forEach((process) => {
          this.finish(group.id, process, {
            process,
            ok: false,
            error: i18next.t('plugins.retry_exhausted'),
            reason: 'retry-exhausted',
          })
        })
        break
      }
      const runnable: PluginProcess[] = []
      targets.forEach((process) => {
        const reason = this.precheck(process)
        if (reason === null) {
          runnable.push(process)
          return
        }
        this.finish(group.id, process, {
          process,
          ok: false,
          error: i18next.t(reason === 'not-installed' ? 'plugins.not_installed' : NOOP_MESSAGE[process.type], {
            name: process.name,
          }),
          reason,
        })
      })
      if (runnable.length === 0)
        continue
      runnable.forEach((process) => {
        process.status = 'running'
      })
      const blocked = await this.submit(group, runnable)
      if (blocked.length > 0) {
        this.hideProgress()
        await new Promise<void>((resolve) => {
          group.resume = resolve
        })
        group.resume = undefined
        this.syncProgress()
        continue
      }
      runnable.forEach(process => this.detach(process.id))
    }
    this.settle(group)
  },

  precheck(process: PluginProcess): PluginProcessReason | null {
    // 升级永不预跳过：面板既然画出了升级入口，就说明它有版本或异常信息要处理，而本地快照
    // （`installedSource`）可能刚被安装/刷新改过。按快照判「没有更新」会把用户的点击悄悄丢掉——
    // 用户点过的插件必须交给宿主，宿主按面板给的目标版本显式安装，装不上就报真实错误
    // （见 `update_dsh_plugins` → `install_targets`）。
    if (process.type === 'install' || process.type === 'upgrade' || !this.installedLoaded)
      return null
    const installed = this.installedSource.find(item => item.id === process.name || item.name === process.name)
    if (!installed)
      return process.type === 'uninstall' ? 'already-absent' : 'not-installed'
    if (process.type === 'disable' && installed.disabled)
      return 'already-absent'
    if (process.type === 'enable' && !installed.disabled)
      return 'already-absent'
    return null
  },

  async submit(group: PluginGroup, targets: PluginProcess[]): Promise<PluginProcess[]> {
    group.attempt += 1
    if (group.type === 'disable' || group.type === 'enable') {
      const runSingle = group.type === 'disable' ? commands.disableDshPlugin : commands.enableDshPlugin
      const settled = await Promise.allSettled(
        targets.map(process => unwrapIpc(runSingle(process.name))),
      )
      const blocked: PluginProcess[] = []
      settled.forEach((outcome, index) => {
        const process = targets.at(index)
        if (!process || !group.pending.includes(process.id))
          return
        if (outcome.status === 'fulfilled') {
          this.finish(group.id, process, { process, ok: true })
          return
        }
        const message = errorMessage(outcome.reason)
        const refusal = parseBlockedRefusal(outcome.reason)
        if (refusal !== null && refusalNames(refusal).size > 0) {
          this.block(group, process, refusal, group.options.toast)
          blocked.push(process)
          return
        }
        this.finish(group.id, process, { process, ok: false, error: message, code: errorCode(outcome.reason) })
      })
      return blocked
    }
    try {
      // 升级的载荷项是 `id@版本`（面板显示着目标版本，带上它核验与显式安装兜底才有据
      // 可依，见 `update_dsh_plugins`）；宿主的参数名仍叫 `ids`。
      await unwrapIpc(
        group.type === 'install'
          ? commands.installPluginSpecs(targets.map(process => process.spec))
          : group.type === 'upgrade'
            ? commands.updateDshPlugins(targets.map(process => process.spec))
            : commands.removeDshPlugins(targets.map(process => process.name)),
      )
      targets.forEach(process => this.finish(group.id, process, { process, ok: true }))
      return []
    }
    catch (error) {
      // 宿主调用返回时这一组可能已经被 cancel() 结算（取消不等在途调用结束）：此时
      // group.pending 已空。若照旧按拒绝归结，就会给已经按「已取消」结算的进程重新挂上授权
      // 等待，而 cancel 早已返回、再没人唤醒 resume，整条队列连同后续组会永久卡死。finish 用
      // 同一判据做幂等，这里也让归因只看仍留在组里的进程。
      const message = errorMessage(error)
      const refusal = parseBlockedRefusal(error)
      // 升级的结算里，宿主把「哪个目标真的没装上、原因是什么」逐条带出来（见
      // `PLUGIN_UPDATE_FAILED`）。没有这份逐项证据时只能按整组错误归结，于是一批里已经被
      // 宿主核验装上的目标也会跟着报失败，汇总里连重启入口都不出现（见 #914）。
      const failures = new Map(parseUpdateFailures(error).map(entry => [entry.name, entry.message]))
      const settleFailure = (process: PluginProcess): boolean => {
        const detail = failures.get(process.name)
        if (detail === undefined)
          return false
        this.finish(group.id, process, { process, ok: false, error: detail, code: errorCode(detail) })
        return true
      }
      // 升级：宿主对整批逐项核验过指纹，只有被点名的才没生效。
      // - 没被点名的说明确实装上了，报成功即可，重提一次反而会把它们重新判成「没有变化」；
      // - 还能授权（新版本只是太新，写进档案豁免清单就能过闸）→ 进授权流程，常驻提示带按钮；
      // - 点名的版本已经授权过（写在豁免清单里）却还是没有变化：这是**失败**，不是
      //   「可跳过」。用户点升级就是要装上那个版本，静默跳过会让他以为已经更新（见
      //   `plugins.hold_pinned_desc` 的原因说明）；
      // - 载荷连目标版本都没有（探测缓存没命中、面板当时也没有版本可带）时无从安装：这同样是
      //   失败，只是原因不同（没有可安装的目标版本）。任何「什么都没发生」的路径都必须留下
      //   一条可见的结果，否则汇总里会出现用户看不见的空桶（「1 个成功」而其它插件下落不明）。
      if (refusal?.kind === 'update-hold') {
        const names = refusalNames(refusal)
        const known = new Set(refusal.versions.map(item => item.name))
        const blocked: PluginProcess[] = []
        targets.forEach((process) => {
          if (!group.pending.includes(process.id))
            return
          if (names.size > 0 && !names.has(process.name)) {
            if (settleFailure(process))
              return
            this.finish(group.id, process, { process, ok: true })
            return
          }
          if (names.size > 0 && refusal.retryableNames.includes(process.name)) {
            this.block(group, process, refusal, group.options.toast)
            blocked.push(process)
            return
          }
          this.finish(group.id, process, {
            process,
            ok: false,
            error: i18next.t(
              known.has(process.name) ? 'plugins.hold_pinned_desc' : 'plugins.hold_no_target',
            ),
          })
        })
        return blocked
      }
      if (refusal !== null && refusalNames(refusal).size > 0) {
        const names = refusalNames(refusal)
        const blocked: PluginProcess[] = []
        targets.forEach((process) => {
          if (!group.pending.includes(process.id))
            return
          if (names.has(process.name)) {
            this.block(group, process, refusal, group.options.toast)
            blocked.push(process)
            return
          }
          if (settleFailure(process))
            return
          process.status = 'pending'
        })
        // 只有当被点名的包确实在本次提交里时才进入授权等待。refusal 常点名传递依赖
        // 等外部包，此时 blocked 为空；若照样返回，runGroup 会因无人调用 resume 永久挂起。
        if (blocked.length > 0)
          return blocked
      }
      // 有逐项证据时按目标归因：点名的报它自己的错，没点名的就是宿主已核验装上的目标，
      // 报成功——它们让「1 个成功 · 1 个失败」的汇总和重启入口都留下来。
      if (failures.size > 0) {
        targets.forEach((process) => {
          if (!group.pending.includes(process.id))
            return
          if (settleFailure(process))
            return
          this.finish(group.id, process, { process, ok: true })
        })
        return []
      }
      targets.forEach(process =>
        this.finish(group.id, process, {
          process,
          ok: false,
          error: message,
          code: errorCode(error),
        }),
      )
      return []
    }
  },

  detach(processId: string): void {
    this.processes = this.processes.filter(process => process.id !== processId)
  },

  settle(group: PluginGroup): void {
    const results = group.results
    const failed = results.filter(result => !result.ok)
    group.status = 'settled'
    this.groups = this.groups.filter(item => item.id !== group.id)
    group.processIds.forEach(id => this.detach(id))
    this.syncProgress()
    group.resolveDone(results)
    triggerPluginsManagerEvent('completed', results)
    if (failed.length > 0)
      triggerPluginsManagerEvent('error', failed)
    this.presentResults(group, results)
    if (this.groups.length === 0)
      triggerPluginsManagerEvent('allcompleted', results)
  },

  /** 全队列共享的加载气泡：标题按待处理进程总数聚合，因此后入队的组会立刻改变计数 */
  async approve(refs?: PluginRef | PluginRef[]): Promise<PluginProcessResult[]> {
    const group = this.activeGroup()
    if (!group)
      return []
    const targets = this.approvalTargets(group, refs)
    if (targets.length === 0)
      return group.done
    for (const process of targets) {
      const refusal = process.refusal
      if (!refusal)
        continue
      try {
        await unwrapIpc(refusal.kind === 'incompatible'
          ? commands.allowPluginVersions(refusal.versions)
          : commands.allowPluginPolicyVersions(refusal.versions, null))
      }
      catch (error) {
        const message = errorMessage(error)
        this.pushLog('error', message, group.id, process.id)
        if (group.options.toast) {
          toast(i18next.t('plugins.authorize_failed'), {})
        }
        continue
      }
      if (process.approvalKey !== undefined) {
        toast.close(process.approvalKey)
        process.approvalKey = undefined
      }
      process.refusal = undefined
      process.status = 'pending'
      triggerPluginsManagerEvent('approve', process)
    }
    group.resume?.()
    return group.done
  },

  async reject(ref: PluginRef): Promise<PluginProcessResult[]> {
    const normalized = normalizeRef(ref)
    const group = this.activeGroup()
    if (!group)
      return []
    const process = this.approvalTargets(group, normalized.spec).find(
      item => item.name === normalized.name || item.spec === normalized.spec,
    )
    if (!process)
      return group.done
    if (process.approvalKey !== undefined) {
      toast.close(process.approvalKey)
      process.approvalKey = undefined
    }
    this.finish(group.id, process, {
      process,
      ok: false,
      error: i18next.t('plugins.rejected'),
      reason: 'rejected',
    })
    group.resume?.()
    return group.done
  },

  async cancel(): Promise<void> {
    const group = this.activeGroup()
    if (!group || this.cancelling)
      return
    this.cancelling = true
    try {
      await commands.cancelPluginProcesses()
    }
    catch (error) {
      this.pushLog('error', errorMessage(error), group.id)
    }
    const remaining = group.pending
      .map(id => this.processes.find(process => process.id === id))
      .filter((process): process is PluginProcess => process !== undefined)
    remaining.forEach((process) => {
      if (process.approvalKey !== undefined) {
        toast.close(process.approvalKey)
        process.approvalKey = undefined
      }
      this.finish(group.id, process, {
        process,
        ok: false,
        error: i18next.t('plugins.cancelled'),
        reason: 'cancelled',
      })
    })
    this.cancelling = false
    group.resume?.()
  },

  activeGroup(): PluginGroup | undefined {
    return this.groups.find(item => item.id === this.activeGroupId)
  },

  approvalTargets(group: PluginGroup, refs?: PluginRef | PluginRef[]): PluginProcess[] {
    const unauthorized = group.pending
      .map(id => this.processes.find(process => process.id === id))
      .filter((process): process is PluginProcess => process !== undefined && process.status === 'unauthorized')
    if (refs === undefined)
      return unauthorized
    const normalized = normalizeRefs(refs)
    const names = new Set(normalized.map(item => item.name))
    return unauthorized.filter(process => names.has(process.name))
  },
} satisfies ThisType<PluginsStore>
