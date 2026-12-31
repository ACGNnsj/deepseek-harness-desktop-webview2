import type { MachineId, MachineProfile, MachineSaveRow, MachineSecretWrite, MachineView, RemoteInstallResult, RemoteLink, RemoteMachineStatus, RemoteProgress, RemoteSession, RemoteTestResult } from '../../types/index'
import type { WorkspaceAllowlist } from '../../utils/allowlist'
import type { MachineAdapters } from './state'
import { RemoteError } from '../../types/index'
import { describeExecFailure, safeProfileName } from '../bootstrap.probe'
import { applyStartDefaults, buildProfile, describeSshFailure, discoveredProfiles, profileView, unsupportedCapabilityMessage } from '../machine.profiles'
import { performConnect } from './connect'
import { performInstall } from './install'
import { beginReconnect, giveUp } from './reconnect'
import { performRestart } from './restart'
import { createMachineContext, stopReconnect, terminalConnectFailure } from './state'

export type { MachineAdapters } from './state'

export type RemoteMachine = ReturnType<typeof createMachine>

export function createMachine(adapters?: MachineAdapters) {
  const ctx = createMachineContext(adapters)
  const reconnectConnect = (id: MachineId, profile: MachineProfile): Promise<RemoteLink> => performConnect(ctx, id, profile)

  const self = {
    enabled(): boolean {
      return ctx.adapters.table().enabled
    },

    async setEnabled(enabled: boolean): Promise<void> {
      await ctx.adapters.stateStore.setEnabled(enabled)
      if (!enabled)
        await self.dispose()
    },

    async start(): Promise<void> {
      await ctx.adapters.stateStore.load()
      await self.syncProfiles()
    },

    async syncProfiles(): Promise<void> {
      const config = ctx.adapters.config()
      const manual = applyStartDefaults(new Map(ctx.adapters.table().machines), config.startCommand)
      const blocks = await ctx.adapters.sshConfigBlocks()
      const merged = new Map<MachineId, MachineProfile>(manual)
      const defaults = {
        ...config.remotePort === undefined ? {} : { remotePort: config.remotePort },
        ...config.startCommand === undefined ? {} : { startCommandTemplate: config.startCommand },
      }
      for (const [id, profile] of discoveredProfiles(blocks, manual, defaults))
        merged.set(id, profile)
      self.refreshProfiles(merged)
    },

    refreshProfiles(next: ReadonlyMap<MachineId, MachineProfile>): void {
      ctx.profiles.clear()
      for (const [id, profile] of next)
        ctx.profiles.set(id, profile)
      for (const id of ctx.states.keys()) {
        if (!ctx.profiles.has(id)) {
          ctx.adapters.events.forget(id)
          void self.disconnect(id)
        }
      }
    },

    profileViews(): MachineView[] {
      return [...ctx.adapters.table().machines.values()].map(profileView)
    },

    async discoveredViews(): Promise<MachineView[]> {
      const config = ctx.adapters.config()
      const manual = new Map(ctx.adapters.table().machines)
      const blocks = await ctx.adapters.sshConfigBlocks()
      const defaults = {
        ...config.remotePort === undefined ? {} : { remotePort: config.remotePort },
        ...config.startCommand === undefined ? {} : { startCommandTemplate: config.startCommand },
      }
      return [...discoveredProfiles(blocks, manual, defaults).values()].map(profileView)
    },

    statuses(): RemoteMachineStatus[] {
      return [...ctx.profiles.keys()].map(id => ctx.statusOf(id))
    },

    localAllowlist(): WorkspaceAllowlist {
      return ctx.adapters.runtimeDeps().localAllowlist()
    },

    profileName(machineId: MachineId): string {
      return safeProfileName(ctx.profiles.get(machineId)?.profileName)
    },

    profile(machineId: MachineId): MachineProfile {
      return ctx.requireProfile(machineId)
    },

    setProgress(machineId: MachineId, progress?: RemoteProgress): void {
      const target = ctx.ensureState(machineId)
      if (progress === undefined)
        delete target.progress
      else
        target.progress = progress
      ctx.emit(machineId)
    },

    status(machineId: MachineId): RemoteMachineStatus {
      return ctx.statusOf(machineId)
    },

    link(machineId: MachineId): RemoteLink | undefined {
      return ctx.states.get(machineId)?.link
    },

    async test(machineId: MachineId, signal?: AbortSignal): Promise<RemoteTestResult> {
      const profile = ctx.requireProfile(machineId)
      if (!ctx.transportCapabilities(profile).exec)
        return { ok: false, message: unsupportedCapabilityMessage(profile, 'exec') }
      const target = ctx.ensureState(machineId)
      const previousPhase = target.phase
      const trackPhase = previousPhase !== 'connecting' && previousPhase !== 'connected' && previousPhase !== 'reconnecting'
      if (trackPhase) {
        target.phase = 'testing'
        target.progress = { phase: 'handshake' }
        ctx.emit(machineId)
      }
      const restore = (): void => {
        if (!trackPhase)
          return
        const current = ctx.states.get(machineId)
        if (current === target && current.phase === 'testing') {
          current.phase = previousPhase === 'testing' ? 'disconnected' : previousPhase
          delete current.progress
        }
        ctx.emit(machineId)
      }
      let session: RemoteSession
      try {
        session = await ctx.openTransportSession(profile, signal)
      }
      catch (error) {
        restore()
        return { ok: false, message: ctx.redacted(machineId, describeSshFailure(error)) }
      }
      try {
        const result = await session.exec('uname -srm')
        if (result.code !== 0)
          return { ok: false, message: describeExecFailure(result.code, result.stderr) }
        return { ok: true, banner: result.stdout.trim() }
      }
      catch (error) {
        return { ok: false, message: ctx.redacted(machineId, describeSshFailure(error)) }
      }
      finally {
        restore()
        await session.close()
      }
    },

    async connect(machineId: MachineId, signal?: AbortSignal): Promise<RemoteLink> {
      const profile = ctx.requireProfile(machineId)
      ctx.requireCapabilities(machineId, profile, ['exec', 'stream'])
      const target = ctx.ensureState(machineId)
      if (target.link !== undefined)
        return target.link
      ctx.refuseWhileReconnecting(machineId, target)
      if (target.connecting === undefined) {
        target.phase = 'connecting'
        delete target.lastError
        delete target.dshMissing
        delete target.gatewayExhausted
        target.progress = { phase: 'handshake' }
        ctx.emit(machineId)
        const generation = target.generation
        const attempt = performConnect(ctx, machineId, profile, signal)
        target.connecting = attempt.finally(() => {
          if (generation === target.generation)
            delete target.connecting
        })
        void attempt.catch((error) => {
          const current = ctx.states.get(machineId)
          if (current !== target || current.generation !== generation)
            return
          if (terminalConnectFailure(error, current)) {
            giveUp(ctx, machineId, current)
            return
          }
          beginReconnect(ctx, machineId, reconnectConnect)
        })
      }
      return target.connecting
    },

    async openSession(machineId: MachineId, signal?: AbortSignal): Promise<RemoteSession> {
      const profile = ctx.requireProfile(machineId)
      ctx.requireCapabilities(machineId, profile, ['exec'])
      ctx.refuseWhileReconnecting(machineId, ctx.ensureState(machineId))
      return await ctx.openTransportSession(profile, signal)
    },

    async disconnect(machineId: MachineId): Promise<void> {
      const target = ctx.states.get(machineId)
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
        await ctx.adapters.gateway.stop(entry.id).catch(() => undefined)
      }
      if (tunnel !== undefined)
        await tunnel.close().catch(() => undefined)
      if (session !== undefined)
        await session.close().catch(() => undefined)
      ctx.emit(machineId)
    },

    async dispose(): Promise<void> {
      await Promise.all([...ctx.states.keys()].map(id => self.disconnect(id)))
      ctx.clear()
    },

    async install(machineId: MachineId, options: { force?: boolean, ackProfileMismatch?: boolean } = {}, signal?: AbortSignal): Promise<RemoteInstallResult> {
      const profile = ctx.requireProfile(machineId)
      ctx.requireCapabilities(machineId, profile, ['exec'])
      const target = ctx.ensureState(machineId)
      ctx.refuseWhileReconnecting(machineId, target)
      if (target.restarting !== undefined)
        throw new RemoteError('machine-install-failed', machineId, 'machine is restarting; wait for it to finish before installing')
      if (target.installing === undefined) {
        const attempt = (async () => {
          if (options.force === true && target.link !== undefined)
            await self.disconnect(machineId)
          target.progress = { phase: 'installing' }
          ctx.emit(machineId)
          return performInstall(ctx, machineId, profile, options, signal, id => self.connect(id))
        })()
        target.installing = attempt.finally(() => {
          delete ctx.states.get(machineId)?.installing
        })
      }
      return target.installing
    },

    async restart(machineId: MachineId): Promise<void> {
      const profile = ctx.requireProfile(machineId)
      ctx.requireCapabilities(machineId, profile, ['exec'])
      const target = ctx.ensureState(machineId)
      ctx.refuseWhileReconnecting(machineId, target)
      if (target.installing !== undefined)
        throw new RemoteError('machine-restart-failed', machineId, 'machine is installing; wait for it to finish before restarting the instance')
      if (target.restarting === undefined) {
        const attempt = performRestart(ctx, machineId, profile)
        target.restarting = attempt.finally(() => {
          delete ctx.states.get(machineId)?.restarting
        })
      }
      return target.restarting
    },

    async save(machineId: MachineId, row: MachineSaveRow, secrets?: MachineSecretWrite): Promise<void> {
      await ctx.adapters.stateStore.save(buildProfile(machineId, row, secrets, ctx.adapters.table().machines.get(machineId)))
      await self.syncProfiles()
    },

    async remove(machineId: MachineId): Promise<void> {
      await ctx.adapters.stateStore.remove(machineId)
      await self.syncProfiles()
    },
  }

  return self
}
