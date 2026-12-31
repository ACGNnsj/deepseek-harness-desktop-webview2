import type { Buffer } from 'node:buffer'
import type { Config } from '../../config/schema'
import type { MachineProfile, RemoteMachineStatus, RemoteSession, RemoteStreamHandle } from '../../types/index'
import type { SshHostBlock } from '../../utils/ssh-config'
import type { BootstrapHooks } from '../bootstrap.types'
import type { MachineDeps, MachineState } from '../machine.types'
import type { RemoteTransportCapabilities } from '../transport.types'
import { harnessHome, homeDirPath, hostConfig, machineRuntimeDeps, machineTable, sshDirPath } from '../../config/runtime'
import { MachineId, RemoteError } from '../../types/index'
import { carryWorkspaceAllowlist } from '../../utils/allowlist'
import { syncBundledPlugins } from '../../utils/plugins-sync'
import { loadSshConfigBlocks, resolveSshAuth } from '../../utils/ssh-config'
import { bootstrap } from '../bootstrap'
import { events } from '../events'
import { gateway } from '../gateway'
import { knownHosts } from '../known-hosts'
import { fingerprintHostKey } from '../known-hosts.utils'
import { assertCapabilities, describeSshFailure } from '../machine.profiles'
import { state } from '../state'
import { copyCredentials, readRemoteWebToken, tunnelRefused } from './probe'

export interface MachineAdapters {
  runtimeDeps?: () => MachineDeps
  config?: () => Config
  gateway?: Pick<typeof gateway, 'start' | 'stop' | 'subscribe'>
  events?: Pick<typeof events, 'append' | 'forget'>
  knownHosts?: Pick<typeof knownHosts, 'verify' | 'accept'>
  bootstrap?: Pick<typeof bootstrap, 'provision' | 'install' | 'restart'>
  stateStore?: Pick<typeof state, 'load' | 'save' | 'remove' | 'setEnabled'>
  table?: () => { enabled: boolean, machines: Map<MachineId, MachineProfile> }
  sshConfigBlocks?: () => Promise<SshHostBlock[]>
  resolveSshAuth?: (profile: MachineProfile) => Promise<MachineProfile>
  harnessHome?: () => string
  tunnelRefused?: (port: number) => Promise<boolean>
  copyCredentials?: (session: RemoteSession, harnessHomeDir: string) => Promise<boolean>
  readRemoteWebToken?: (session: RemoteSession, remotePort: number) => Promise<string | undefined>
  syncBundledPlugins?: typeof syncBundledPlugins
  carryWorkspaceAllowlist?: typeof carryWorkspaceAllowlist
  now?: () => number
}

export type ResolvedMachineAdapters = Required<MachineAdapters>

export interface MachineContext {
  readonly profiles: Map<MachineId, MachineProfile>
  readonly states: Map<MachineId, MachineState>
  readonly adapters: ResolvedMachineAdapters
  ensureState: (machineId: MachineId) => MachineState
  requireProfile: (machineId: MachineId) => MachineProfile
  transportCapabilities: (profile: MachineProfile) => RemoteTransportCapabilities
  requireCapabilities: (machineId: MachineId, profile: MachineProfile, required: readonly (keyof RemoteTransportCapabilities)[]) => void
  statusOf: (machineId: MachineId) => RemoteMachineStatus
  emit: (machineId: MachineId) => void
  redacted: (machineId: MachineId, text: string) => string
  openTransportSession: (profile: MachineProfile, signal?: AbortSignal) => Promise<RemoteSession>
  openSessionOrFail: (machineId: MachineId, profile: MachineProfile, signal?: AbortSignal, onFail?: () => void) => Promise<RemoteSession>
  noteConnectFailure: (machineId: MachineId, message: string) => void
  refuseWhileReconnecting: (machineId: MachineId, target: MachineState) => void
  settlingEventSink: (machineId: MachineId, onSettle: () => void) => NonNullable<BootstrapHooks['onEvent']>
  cancelAttempt: (entryId: string, tunnel: RemoteStreamHandle) => Promise<void>
  clear: () => void
}

export class AttemptCancelled extends Error {}

export function terminalConnectFailure(error: unknown, target: MachineState): boolean {
  if (target.dshMissing === true || target.gatewayExhausted === true)
    return true
  return error instanceof RemoteError && (error.code === 'machine-dsh-missing'
    || /^(?:REMOTE_DSH_(?:UPGRADE_FAILED|VERSION_UNSUPPORTED|VERSION_UNVERIFIABLE|PACKAGE_INVALID|PACKAGE_UNREADABLE)|REMOTE_INSTANCE_PROFILE_MISMATCH|REMOTE_PLATFORM_UNSUPPORTED):/u.test(error.message))
}

export function stopReconnect(target: MachineState): void {
  if (target.reconnect?.timer !== undefined)
    clearTimeout(target.reconnect.timer)
  delete target.reconnect
}

export function createMachineContext(input?: MachineAdapters): MachineContext {
  const profiles = new Map<MachineId, MachineProfile>()
  const states = new Map<MachineId, MachineState>()
  const adapters: ResolvedMachineAdapters = {
    runtimeDeps: input?.runtimeDeps ?? machineRuntimeDeps,
    config: input?.config ?? hostConfig,
    gateway: input?.gateway ?? gateway,
    events: input?.events ?? events,
    knownHosts: input?.knownHosts ?? knownHosts,
    bootstrap: input?.bootstrap ?? bootstrap,
    stateStore: input?.stateStore ?? state,
    table: input?.table ?? (() => machineTable),
    sshConfigBlocks: input?.sshConfigBlocks ?? (() => loadSshConfigBlocks(sshDirPath(), homeDirPath())),
    resolveSshAuth: input?.resolveSshAuth ?? (profile => resolveSshAuth(profile, sshDirPath(), homeDirPath())),
    harnessHome: input?.harnessHome ?? harnessHome,
    tunnelRefused: input?.tunnelRefused ?? tunnelRefused,
    copyCredentials: input?.copyCredentials ?? copyCredentials,
    readRemoteWebToken: input?.readRemoteWebToken ?? readRemoteWebToken,
    syncBundledPlugins: input?.syncBundledPlugins ?? syncBundledPlugins,
    carryWorkspaceAllowlist: input?.carryWorkspaceAllowlist ?? carryWorkspaceAllowlist,
    now: input?.now ?? (() => Date.now()),
  }

  function ensureState(machineId: MachineId): MachineState {
    let target = states.get(machineId)
    if (target === undefined) {
      target = { generation: 0, phase: 'disconnected' }
      states.set(machineId, target)
    }
    return target
  }

  function requireProfile(machineId: MachineId): MachineProfile {
    const profile = profiles.get(machineId)
    if (profile === undefined)
      throw new RemoteError('machine-not-found', machineId, `no SSH machine profile "${machineId}"`)
    return profile
  }

  function transportCapabilities(profile: MachineProfile): RemoteTransportCapabilities {
    return adapters.runtimeDeps().transport.resolve(profile).capabilities
  }

  function requireCapabilities(
    machineId: MachineId,
    profile: MachineProfile,
    required: readonly (keyof RemoteTransportCapabilities)[],
  ): void {
    assertCapabilities(machineId, profile, transportCapabilities(profile), required)
  }

  function statusOf(machineId: MachineId): RemoteMachineStatus {
    const target = states.get(machineId)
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
  }

  function emit(machineId: MachineId): void {
    adapters.runtimeDeps().emitStatus(machineId, statusOf(machineId))
  }

  function redacted(machineId: MachineId, text: string): string {
    const profile = profiles.get(machineId)
    let out = text
    for (const secret of [profile?.password, profile?.passphrase]) {
      if (secret !== undefined && secret !== '')
        out = out.replaceAll(secret, '***')
    }
    return out
  }

  async function checkHostKey(machineId: MachineId, hostKey: Buffer): Promise<boolean> {
    const fingerprint = fingerprintHostKey(hostKey)
    const verdict = await adapters.knownHosts.verify(machineId, fingerprint)
    if (verdict === 'accepted')
      return true
    if (verdict === 'unknown') {
      await adapters.knownHosts.accept(machineId, fingerprint)
      adapters.events.append(machineId, 'auth', `首次连接已记录远端 SSH 主机指纹（TOFU）：${fingerprint}`)
      return true
    }
    adapters.events.append(machineId, 'auth', `远端 SSH 主机指纹不匹配，已拒绝连接：${fingerprint}`)
    return false
  }

  async function openTransportSession(profile: MachineProfile, signal?: AbortSignal): Promise<RemoteSession> {
    const deps = adapters.runtimeDeps()
    const config = adapters.config()
    return await deps.transport.resolve(profile).connect(
      profile,
      (label, key) => checkHostKey(MachineId(label), key),
      {
        readyTimeoutMs: config.connectTimeoutMs,
        resolveProfile: candidate => adapters.resolveSshAuth(candidate),
        keepaliveIntervalMs: config.keepaliveIntervalMs,
        keepaliveCountMax: config.keepaliveCountMax,
      },
      signal,
    )
  }

  function noteConnectFailure(machineId: MachineId, message: string): void {
    const target = states.get(machineId)
    if (target === undefined)
      return
    const redactedMessage = redacted(machineId, message)
    target.lastError = redactedMessage
    if (message.includes('REMOTE_NOT_INSTALLED'))
      target.dshMissing = true
    adapters.events.append(machineId, 'auth', redactedMessage)
  }

  async function openSessionOrFail(
    machineId: MachineId,
    profile: MachineProfile,
    signal?: AbortSignal,
    onFail?: () => void,
  ): Promise<RemoteSession> {
    const target = ensureState(machineId)
    const generation = target.generation
    try {
      return await openTransportSession(profile, signal)
    }
    catch (error) {
      const message = redacted(machineId, describeSshFailure(error))
      if (generation === target.generation) {
        delete target.progress
        noteConnectFailure(machineId, message)
        onFail?.()
      }
      throw new RemoteError('machine-connect-failed', machineId, message)
    }
  }

  function refuseWhileReconnecting(machineId: MachineId, target: MachineState): void {
    const rec = target.reconnect
    if (rec === undefined)
      return
    throw new RemoteError(
      'machine-reconnecting',
      machineId,
      `machine is reconnecting (attempt ${rec.attempt} of ${adapters.config().reconnectMaxAttempts}); `
      + 'wait for the automatic retry or disconnect first',
    )
  }

  function settlingEventSink(machineId: MachineId, onSettle: () => void): NonNullable<BootstrapHooks['onEvent']> {
    return (stage, line, options) => {
      if (options?.terminal !== undefined)
        onSettle()
      adapters.events.append(machineId, stage, line, options)
    }
  }

  async function cancelAttempt(entryId: string, tunnel: RemoteStreamHandle): Promise<void> {
    await Promise.all([
      adapters.gateway.stop(entryId).catch(() => undefined),
      tunnel.close().catch(() => undefined),
    ])
  }

  function clear(): void {
    for (const target of states.values()) {
      target.generation += 1
      stopReconnect(target)
    }
    profiles.clear()
    states.clear()
  }

  return {
    profiles,
    states,
    adapters,
    ensureState,
    requireProfile,
    transportCapabilities,
    requireCapabilities,
    statusOf,
    emit,
    redacted,
    openTransportSession,
    openSessionOrFail,
    noteConnectFailure,
    refuseWhileReconnecting,
    settlingEventSink,
    cancelAttempt,
    clear,
  }
}
