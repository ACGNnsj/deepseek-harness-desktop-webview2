import type { UnlistenFn } from '@tauri-apps/api/event'
import type { ReadinessProbeResult, StartupPhase } from './readiness'
import type { HarnessProcessExitedPayload, InstallerState, PatchRepairAction, SetupStatus, SidebarBusyAction, StartupDiagnostics } from './types'

export interface HarnessState {
  status: SetupStatus
  installer: InstallerState
  errorMsg: string
  errorLogs: string[]
  pluginConflictHint: string
  inotifyLimitHint: string
  patchLayerHint: string
  heapOomHint: string
  startupDiagnostics: StartupDiagnostics | null
  startupRecoveryError: string
  launching: boolean
  serviceUrl: string
  webviewSrc: string
  frontendGeneration: number
  frontendBootHtml: string | null
  webviewLoaded: boolean
  webviewError: boolean
  webviewAliveKey: number | null
  webviewKey: number
  processGeneration: number
  restartPending: boolean
  serviceHealthy: boolean
  serviceRunning: boolean
  startupPhase: StartupPhase
  startupReason: string
  busyAction: SidebarBusyAction | null
}
export interface HarnessStore extends HarnessState {
  startupStatusKey: string
  showWebviewError: boolean
  webviewAlive: boolean
  webviewErrorHint: string
  restoreRestartOperation: () => Promise<boolean>
  completeRestartDocument: () => Promise<boolean>
  finishRestartOperation: (outcome: 'success' | 'error') => Promise<boolean>
  resetFrontendPreload: () => void
  startup: () => void
  initialize: () => Promise<void>
  listenProcessExit: () => Promise<void>
  listenPluginBootFailure: () => Promise<void>
  handleProcessExit: (payload: HarnessProcessExitedPayload) => Promise<void>
  listenInternalPhase: () => Promise<void>
  refreshWebview: () => void
  markWebviewLoaded: () => void
  markWebviewError: () => void
  markWebviewAlive: (generation: number) => void
  markWebviewLeaving: () => void
  markHostedReady: () => void
  markWebviewBootReady: () => void
  recoverWebviewBoot: () => Promise<void>
  handleWebviewBootFailure: (detail?: string) => Promise<void>
  handleHostedDocumentTimeout: () => Promise<void>
  listenInstallProgress: () => Promise<UnlistenFn>
  completeReadiness: (token: number, probe?: ReadinessProbeResult) => Promise<boolean>
  launchAndWait: (token?: number) => Promise<boolean | undefined>
  boot: () => Promise<void>
  prepareInstall: (title: string) => void
  failStartup: (err: unknown, token: number) => Promise<void>
  refreshStartupDiagnostics: () => Promise<void>
  recoverWithFallbackCore: () => Promise<void>
  fail: (message?: string, logs?: string[], pluginConflictHint?: string, inotifyLimitHint?: string, keepServiceRunning?: boolean, patchLayerHint?: string, heapOomHint?: string) => void
  switchProfile: (id: string) => Promise<void>
  restart: () => Promise<void>
  quarantineBrokenPatchLayers: () => Promise<void>
  stripUnresolvedPatchEntries: () => Promise<void>
  runPatchRepair: (action: PatchRepairAction, repair: () => Promise<void>) => Promise<void>
  shutdown: () => Promise<void>
  openBrowser: () => Promise<void>
  reloadWebview: () => void
}
