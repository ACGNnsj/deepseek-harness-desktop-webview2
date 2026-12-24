import type { AppSettingUpdate, ZoomAction } from './types'
import { listen } from '@tauri-apps/api/event'
import { defineStore } from 'valtio-define'
import { commands, unwrapIpc } from '@/ipc'
import { APPEARANCE_DEFAULTS, normalizeAppearance } from '../../../../../../packages/builtin-plugin-tauri/src/shared/appearance'
import { ZOOM_FACTOR_STEP } from './constants'
import { normalizeZoomFactor } from './utils'

let refreshRevision = 0
let latestRefresh = Promise.resolve()
let zoomQueue = Promise.resolve()

export const setting = defineStore({
  state: () => ({
    proxy_url: '',
    appearance: normalizeAppearance(APPEARANCE_DEFAULTS),
    installed: false,
    port: 3080,
    harness_max_heap_mb: null as number | null,
    auto_start: true,
    auto_update: true,
    update_mirror: '',
    cli_link_enabled: true,
    zoom_factor: 1,
    close_action: 'tray',
    backup_retention_count: 10,
    backup_include_credentials: false,
    plugin_registry: null as string | null,
    core_npm_registry: null as string | null,
    core_asar: true as boolean,
    language: null as string | null,
    hydrated: false,
  }),
  actions: {
    async update(update: AppSettingUpdate): Promise<void> {
      const revision = ++refreshRevision
      const value = await unwrapIpc(commands.updateAppConfig({
        proxyUrl: update.proxyUrl ?? null,
        appearance: update.appearance ?? null,
        port: update.port ?? null,
        zoomFactor: update.zoomFactor ?? null,
        harnessMaxHeapMb: update.harnessMaxHeapMb ?? null,
        autoStart: update.autoStart ?? null,
        autoUpdate: update.autoUpdate ?? null,
        updateMirror: update.updateMirror ?? null,
        cliLinkEnabled: update.cliLinkEnabled ?? null,
        closeAction: update.closeAction ?? null,
        backupRetentionCount: update.backupRetentionCount ?? null,
        backupIncludeCredentials: update.backupIncludeCredentials ?? null,
        pluginRegistry: update.pluginRegistry ?? null,
        coreNpmRegistry: update.coreNpmRegistry ?? null,
      }))
      if (revision === refreshRevision) {
        setting.$patch({ ...(value as typeof setting.$state), hydrated: true })
      }
    },
    refresh(): Promise<void> {
      const revision = ++refreshRevision
      const task: { current?: Promise<void> } = {}
      task.current = unwrapIpc(commands.getAppConfig()).then(async (value) => {
        if (revision !== refreshRevision) {
          if (latestRefresh !== task.current)
            await latestRefresh.catch(() => {})
          return
        }
        setting.$patch({ ...(value as typeof setting.$state), hydrated: true })
      })
      latestRefresh = task.current
      return task.current
    },
    zoom(action: ZoomAction): Promise<void> {
      const pending = zoomQueue.then(async () => {
        const delta = action === 'increase' ? ZOOM_FACTOR_STEP : -ZOOM_FACTOR_STEP
        const zoomFactor = action === 'reset' ? 1 : normalizeZoomFactor(setting.zoom_factor + delta)
        await setting.update({ zoomFactor })
      })
      zoomQueue = pending.catch(() => {})
      return pending
    },
  },
})

const unlisten = listen('setting_updated', (event) => {
  const payload = event.payload as typeof setting.$state | undefined
  if (payload && typeof payload === 'object') {
    ++refreshRevision
    setting.$patch({ ...payload, hydrated: true })
  }
  else {
    setting.refresh().catch((error) => {
      console.error('[Setting] failed to refresh native settings:', error)
    })
  }
})

import.meta.hot?.dispose(() => {
  unlisten.then(stop => stop()).catch(() => {})
})

unlisten.catch(() => {})
