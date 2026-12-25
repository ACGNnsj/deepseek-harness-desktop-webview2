import type { PluginsManagerEvent, PluginsManagerEventMap } from './events'
import type { BlockedRefusal, Plugin, PluginGroup, PluginProcess, PluginProcessReason, PluginProcessResult, PluginProcessType, PluginRef, PluginSearchResult, PluginsManagerRuntime, PluginsState } from './types'
import type { DshPlugin } from '@/types'

export interface PluginsStore extends PluginsState {
  installed: Plugin[]
  pendingApprovals: PluginProcess[]
  pushLog: (level: 'info' | 'error', message: string, groupId?: string, processId?: string) => void
  setInstalled: (list: DshPlugin[]) => void
  refresh: () => Promise<DshPlugin[]>
  on: <K extends PluginsManagerEvent>(event: K, handler: (payload: PluginsManagerEventMap[K]) => void) => () => void
  enqueue: (type: PluginProcessType, refs: PluginRef | PluginRef[], options: PluginsManagerRuntime) => Promise<PluginProcessResult[]>
  drain: () => Promise<void>
  runGroup: (group: PluginGroup) => Promise<void>
  precheck: (process: PluginProcess) => PluginProcessReason | null
  submit: (group: PluginGroup, targets: PluginProcess[]) => Promise<PluginProcess[]>
  block: (group: PluginGroup, process: PluginProcess, refusal: BlockedRefusal, presenter: boolean) => void
  finish: (groupId: string, process: PluginProcess, result: PluginProcessResult) => void
  detach: (processId: string) => void
  settle: (group: PluginGroup) => void
  progressTargets: () => PluginProcess[]
  progressTitle: (processes: PluginProcess[]) => string
  syncProgress: () => void
  hideProgress: () => void
  setProgressDetail: (line: string) => void
  presentResults: (group: PluginGroup, results: PluginProcessResult[]) => void
  presentQueueResults: (results: PluginProcessResult[]) => void
  approve: (refs?: PluginRef | PluginRef[]) => Promise<PluginProcessResult[]>
  reject: (ref: PluginRef) => Promise<PluginProcessResult[]>
  cancel: () => Promise<void>
  search: (refs: PluginRef | PluginRef[], options?: { dsh?: string }) => Promise<PluginSearchResult[]>
  activeGroup: () => PluginGroup | undefined
  approvalTargets: (group: PluginGroup, refs?: PluginRef | PluginRef[]) => PluginProcess[]
}
