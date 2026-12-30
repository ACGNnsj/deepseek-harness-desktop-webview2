import type { MachineId, MachineProfile, MachineSaveRow, MachineSecretWrite, MachineView, RemoteInstallResult, RemoteLink, RemoteMachineStatus, RemoteProgress, RemoteSession, RemoteTestResult } from '../types/index'
import type { WorkspaceAllowlist } from '../utils/allowlist'
import type { MachineHostHooks } from './machine.ops'
import { defineService } from 'dsh-tauri'
import { homeDirPath, machineProfiles, machineRuntimeDeps, machineStates, machineTable, sshDirPath } from '../config/runtime'
import { RemoteError } from '../types/index'
import { loadSshConfigBlocks } from '../utils/ssh-config'
import { describeExecFailure, safeProfileName } from './bootstrap.utils'
import { events } from './events'
import { gateway } from './gateway'
import { ensureState, openTransportSession, profileView, redacted, refuseWhileReconnecting, stopReconnect, terminalConnectFailure } from './machine.helpers'
import { beginReconnect, giveUp, performConnect, performInstall, performRestart } from './machine.ops'
import { applyStartDefaults, buildProfile, describeSshFailure, discoveredProfiles, manualProfiles, requireCapabilities, requireProfile, transportCapabilities, unsupportedCapabilityMessage } from './machine.profiles'
import { state } from './state'

export const machine = defineService({
  enabled(): boolean {
    return machineTable.enabled
  },

  async setEnabled(enabled: boolean): Promise<void> {
    await state.setEnabled(enabled)
    if (!enabled)
      await machine.dispose()
  },

  async start(): Promise<void> {
    await state.load()
    await machine.syncProfiles()
  },

  async syncProfiles(): Promise<void> {
    const manual = applyStartDefaults(manualProfiles())
    const blocks = await loadSshConfigBlocks(sshDirPath(), homeDirPath())
    const merged = new Map<MachineId, MachineProfile>(manual)
    for (const [id, profile] of discoveredProfiles(blocks, manual))
      merged.set(id, profile)
    machine.refreshProfiles(merged)
  },

  refreshProfiles(next: ReadonlyMap<MachineId, MachineProfile>): void {
    machineProfiles.clear()
    for (const [id, profile] of next)
      machineProfiles.set(id, profile)
    for (const id of machineStates.keys()) {
      if (!machineProfiles.has(id)) {
        events.forget(id)
        void machine.disconnect(id)
      }
    }
  },

  profileViews(): MachineView[] {
    return [...manualProfiles().values()].map(profileView)
  },

  async discoveredViews(): Promise<MachineView[]> {
    const manual = manualProfiles()
    const blocks = await loadSshConfigBlocks(sshDirPath(), homeDirPath())
    return [...discoveredProfiles(blocks, manual).values()].map(profileView)
  },

  statuses(): RemoteMachineStatus[] {
    return [...machineProfiles.keys()].map(id => machine.status(id))
  },

  localAllowlist(): WorkspaceAllowlist {
    return machineRuntimeDeps().localAllowlist()
  },

  profileName(machineId: MachineId): string {
    return safeProfileName(machineProfiles.get(machineId)?.profileName)
  },

  profile(machineId: MachineId): MachineProfile {
    return requireProfile(machineId)
  },

  setProgress(machineId: MachineId, progress?: RemoteProgress): void {
    const target = ensureState(machineId)
    if (progress === undefined)
      delete target.progress
    else
      target.progress = progress
    emit(machineId)
  },

  status(machineId: MachineId): RemoteMachineStatus {
    const target = machineStates.get(machineId)
    const lastError = target?.lastError
    const progress = target?.progress
    const nextRetryAt = target?.reconnect?.nextRetryAt
    const authMethod = target?.authMethod
    return {
      machineId,
      state: target?.phase ?? 'disconnected',
      ...target?.link !== undefined ? { tunnelBaseUrl: target.link.tunnelBaseUrl } : {},
      ...lastError === undefined ? {} : { lastError },
      ...target?.dshMissing === true ? { dshMissing: true } : {},
      ...progress === undefined ? {} : { progress },
      ...nextRetryAt === undefined ? {} : { nextRetryAt },
      ...authMethod === undefined ? {} : { authMethod },
    }
  },

  link(machineId: MachineId): RemoteLink | undefined {
    return machineStates.get(machineId)?.link
  },

  async test(machineId: MachineId, signal?: AbortSignal): Promise<RemoteTestResult> {
    const profile = requireProfile(machineId)
    if (!transportCapabilities(profile).exec)
      return { ok: false, message: unsupportedCapabilityMessage(profile, 'exec') }
    const target = ensureState(machineId)
    const previousPhase = target.phase
    const trackPhase = previousPhase !== 'connecting' && previousPhase !== 'connected' && previousPhase !== 'reconnecting'
    if (trackPhase) {
      target.phase = 'testing'
      target.progress = { phase: 'handshake' }
      emit(machineId)
    }
    const restore = (): void => {
      if (!trackPhase)
        return
      const current = machineStates.get(machineId)
      if (current === target && current.phase === 'testing') {
        current.phase = previousPhase === 'testing' ? 'disconnected' : previousPhase
        delete current.progress
      }
      emit(machineId)
    }
    let session: RemoteSession
    try {
      session = await openTransportSession(profile, signal)
    }
    catch (error) {
      restore()
      return { ok: false, message: redacted(machineId, describeSshFailure(error)) }
    }
    try {
      const result = await session.exec('uname -srm')
      if (result.code !== 0)
        return { ok: false, message: describeExecFailure(result.code, result.stderr) }
      return { ok: true, banner: result.stdout.trim() }
    }
    catch (error) {
      return { ok: false, message: redacted(machineId, describeSshFailure(error)) }
    }
    finally {
      restore()
      await session.close()
    }
  },

  async connect(machineId: MachineId, signal?: AbortSignal): Promise<RemoteLink> {
    const profile = requireProfile(machineId)
    requireCapabilities(machineId, profile, ['exec', 'stream'])
    const target = ensureState(machineId)
    if (target.link !== undefined)
      return target.link
    refuseWhileReconnecting(machineId, target)
    if (target.connecting === undefined) {
      target.phase = 'connecting'
      delete target.lastError
      delete target.dshMissing
      delete target.gatewayExhausted
      target.progress = { phase: 'handshake' }
      emit(machineId)
      const generation = target.generation
      const attempt = performConnect(hostHooks(), machineId, profile, signal)
      target.connecting = attempt.finally(() => {
        if (generation === target.generation)
          delete target.connecting
      })
      void attempt.catch((error) => {
        const current = machineStates.get(machineId)
        if (current !== target || current.generation !== generation)
          return
        if (terminalConnectFailure(error, current)) {
          giveUp(hostHooks(), machineId, current)
          return
        }
        beginReconnect(hostHooks(), machineId)
      })
    }
    return target.connecting
  },

  async openSession(machineId: MachineId, signal?: AbortSignal): Promise<RemoteSession> {
    const profile = requireProfile(machineId)
    requireCapabilities(machineId, profile, ['exec'])
    refuseWhileReconnecting(machineId, ensureState(machineId))
    return await openTransportSession(profile, signal)
  },

  async disconnect(machineId: MachineId): Promise<void> {
    const target = machineStates.get(machineId)
    if (target === undefined)
      return
    target.generation += 1
    stopReconnect(target)
    delete target.connecting
    delete target.lastError
    delete target.dshMissing
    delete target.gatewayExhausted
    delete target.progress
    const entry = target.gateway
    const tunnel = target.tunnel
    const session = target.session
    delete target.gateway
    delete target.tunnel
    delete target.session
    delete target.link
    target.phase = 'disconnected'
    if (entry !== undefined) {
      entry.unsubscribe()
      await gateway.stop(entry.id).catch(() => undefined)
    }
    if (tunnel !== undefined)
      await tunnel.close().catch(() => undefined)
    if (session !== undefined)
      await session.close().catch(() => undefined)
    emit(machineId)
  },

  async dispose(): Promise<void> {
    await Promise.all([...machineStates.keys()].map(id => machine.disconnect(id)))
  },

  async install(machineId: MachineId, options: { force?: boolean, ackProfileMismatch?: boolean } = {}, signal?: AbortSignal): Promise<RemoteInstallResult> {
    const profile = requireProfile(machineId)
    requireCapabilities(machineId, profile, ['exec'])
    const target = ensureState(machineId)
    refuseWhileReconnecting(machineId, target)
    if (target.restarting !== undefined)
      throw new RemoteError('machine-install-failed', machineId, 'machine is restarting; wait for it to finish before installing')
    if (target.installing === undefined) {
      const attempt = (async () => {
        if (options.force === true && target.link !== undefined)
          await machine.disconnect(machineId)
        target.progress = { phase: 'installing' }
        emit(machineId)
        return performInstall(hostHooks(), machineId, profile, options, signal)
      })()
      target.installing = attempt.finally(() => {
        delete machineStates.get(machineId)?.installing
      })
    }
    return target.installing
  },

  async restart(machineId: MachineId): Promise<void> {
    const profile = requireProfile(machineId)
    requireCapabilities(machineId, profile, ['exec'])
    const target = ensureState(machineId)
    refuseWhileReconnecting(machineId, target)
    if (target.installing !== undefined)
      throw new RemoteError('machine-restart-failed', machineId, 'machine is installing; wait for it to finish before restarting the instance')
    if (target.restarting === undefined) {
      const attempt = performRestart(hostHooks(), machineId, profile)
      target.restarting = attempt.finally(() => {
        delete machineStates.get(machineId)?.restarting
      })
    }
    return target.restarting
  },

  async save(machineId: MachineId, row: MachineSaveRow, secrets?: MachineSecretWrite): Promise<void> {
    await state.save(buildProfile(machineId, row, secrets, machineTable.machines.get(machineId)))
    await machine.syncProfiles()
  },

  async remove(machineId: MachineId): Promise<void> {
    await state.remove(machineId)
    await machine.syncProfiles()
  },
})

// --- internal ---

function emit(machineId: MachineId): void {
  machineRuntimeDeps().emitStatus(machineId, machine.status(machineId))
}

function hostHooks(): MachineHostHooks {
  return {
    emit,
    localAllowlist: () => machine.localAllowlist(),
    connect: (machineId: MachineId) => machine.connect(machineId),
  }
}
