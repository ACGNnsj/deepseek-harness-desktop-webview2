import type { PluginsManagerEvent, PluginsManagerEventMap } from './events'
import type {
  Plugin,
  PluginProcess,
  PluginRef,
  PluginSearchResult,
  PluginsState,
} from './types'
import type { DshPlugin } from '@/types'
import { defineStore } from 'valtio-define'
import { commands, unwrapIpc } from '@/ipc'
import { onPluginsManagerEvent } from './events'
import { errorMessage, LOG_LIMIT, presenterActions } from './presenter'

import { queueActions } from './queue'
import { enrichInstalled, normalizeRefs } from './utils'

export const plugins = defineStore({
  state: (): PluginsState => ({
    groups: [],
    processes: [],
    logs: [],
    activeGroupId: null,
    cancelling: false,
    installedSource: [],
    installedLoaded: false,
    progressKey: null,
    progressDetail: '',
    queueResults: [],
  }),
  getters: {
    installed(): Plugin[] {
      return enrichInstalled(this.installedSource)
    },
    pendingApprovals(): PluginProcess[] {
      return this.processes.filter(process => process.status === 'unauthorized')
    },
  },
  actions: {
    pushLog(level: 'info' | 'error', message: string, groupId?: string, processId?: string): void {
      this.logs = [...this.logs, { at: Date.now(), level, message, groupId, processId }].slice(-LOG_LIMIT)
    },

    setInstalled(list: DshPlugin[]): void {
      this.installedSource = list
      this.installedLoaded = true
    },

    async refresh(): Promise<DshPlugin[]> {
      const list = await unwrapIpc(commands.refreshPluginUpdates())
      this.setInstalled(list)
      return list
    },

    on<K extends PluginsManagerEvent>(
      event: K,
      handler: (payload: PluginsManagerEventMap[K]) => void,
    ): () => void {
      return onPluginsManagerEvent(event, handler)
    },

    async search(refs: PluginRef | PluginRef[], options?: { dsh?: string }): Promise<PluginSearchResult[]> {
      const normalized = normalizeRefs(refs)
      const specs = normalized.map(item => item.spec)
      try {
        const inspected = await unwrapIpc(commands.inspectPluginSpecs(specs, options?.dsh ?? null))
        return inspected.map(item => ({
          spec: item.spec,
          name: item.name ?? undefined,
          version: item.version ?? undefined,
          compatible: item.compatible ?? null,
          runtimeVersion: item.runtimeVersion ?? undefined,
          requirements: (item.requirements ?? undefined) as Record<string, string> | undefined,
          problem: (item.problem ?? undefined) as PluginSearchResult['problem'],
        }))
      }
      catch (error) {
        this.pushLog('error', errorMessage(error))
        return specs.map(spec => ({ spec, compatible: null, problem: 'network' as const }))
      }
    },

    ...queueActions,
    ...presenterActions,
  },
})
