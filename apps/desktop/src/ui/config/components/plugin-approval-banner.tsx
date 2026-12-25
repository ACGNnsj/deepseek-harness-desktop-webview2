import type { PluginProcess } from '@/store/modules/plugins'

/** 队列里的进程类型 → 面板行内动作名（队列叫 upgrade/uninstall，按钮叫 update/remove） */
export const QUEUED_ACTIONS: Record<PluginProcess['type'], string> = {
  install: 'install',
  upgrade: 'update',
  uninstall: 'remove',
  disable: 'disable',
  enable: 'enable',
}

/**
 * 待审批/排队操作的状态映射。授权气泡与批准/拒绝/取消按钮由管理器统一呈现
 * （`store/modules/plugins/queue.ts` 与 `layout/startup/preinstall.tsx`），
 * 面板侧只通过队列进程判定行内 busy 与禁点。
 */

/** 该插件在管理器队列里的进程类型（不在队列里为 null）。 */
export function queuedType(processes: PluginProcess[], id: string): PluginProcess['type'] | null {
  return processes.find(process => process.name === id)?.type ?? null
}

/** 队列里已有该插件的同义动作时也算忙（升级 = 更新、卸载 = 移除）。 */
export function isQueuedAction(processes: PluginProcess[], id: string, action: string): boolean {
  const queued = queuedType(processes, id)
  if (queued === null)
    return false
  return Object.entries(QUEUED_ACTIONS).some(([type, alias]) => type === queued && alias === action)
}
