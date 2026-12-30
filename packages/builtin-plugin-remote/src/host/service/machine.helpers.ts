import type { Buffer } from 'node:buffer'
import type { MachineProfile, MachineView, RemoteSession, RemoteStreamHandle } from '../types/index'
import type { BootstrapHooks } from './bootstrap.types'
import type { MachineState } from './machine.types'
import { hostConfig, machineProfiles, machineRuntimeDeps, machineStates } from '../config/runtime'
import { MachineId, RemoteError } from '../types/index'
import { remoteWebTokenCommand } from './bootstrap.utils'
import { events } from './events'
import { gateway } from './gateway'
import { knownHosts } from './known-hosts'
import { fingerprintHostKey } from './known-hosts.utils'
import { describeSshFailure } from './machine.profiles'

export function ensureState(machineId: MachineId): MachineState {
  let target = machineStates.get(machineId)
  if (target === undefined) {
    target = { generation: 0, phase: 'disconnected' }
    machineStates.set(machineId, target)
  }
  return target
}

export async function openTransportSession(profile: MachineProfile, signal?: AbortSignal): Promise<RemoteSession> {
  const deps = machineRuntimeDeps()
  const config = hostConfig()
  return await deps.transport.resolve(profile).connect(
    profile,
    (label, key) => checkHostKey(MachineId(label), key),
    {
      readyTimeoutMs: config.connectTimeoutMs,
      resolveProfile: profile => resolveSshAuth(profile, sshDirPath(), homeDirPath()),
      keepaliveIntervalMs: config.keepaliveIntervalMs,
      keepaliveCountMax: config.keepaliveCountMax,
    },
    signal,
  )
}

export async function readRemoteWebToken(session: RemoteSession, remotePort: number): Promise<string | undefined> {
  try {
    const result = await session.exec(remoteWebTokenCommand(remotePort))
    const token = result.stdout.trim()
    return token === '' ? undefined : token
  }
  catch {
    return undefined
  }
}

async function checkHostKey(machineId: MachineId, hostKey: Buffer): Promise<boolean> {
  const fingerprint = fingerprintHostKey(hostKey)
  const verdict = await knownHosts.verify(machineId, fingerprint)
  if (verdict === 'accepted')
    return true
  if (verdict === 'unknown') {
    await knownHosts.accept(machineId, fingerprint)
    events.append(machineId, 'auth', `首次连接已记录远端 SSH 主机指纹（TOFU）：${fingerprint}`)
    return true
  }
  events.append(machineId, 'auth', `远端 SSH 主机指纹不匹配，已拒绝连接：${fingerprint}`)
  return false
}

export class AttemptCancelled extends Error {}
export async function cancelAttempt(entryId: string, tunnel: RemoteStreamHandle): Promise<void> {
  await Promise.all([
    gateway.stop(entryId).catch(() => undefined),
    tunnel.close().catch(() => undefined),
  ])
}

 * 网关的 `upstream` 是**逐请求**错误通道（超时 504 / 不可达 502），不是链路级死亡通知；只有入口自身停止
 * （`dead`）或回环隧道口不再接受连接才说明链路丢了。探测把这两种情况分开，否则一条慢请求的 504 就会
 * 换掉整条 SSH 会话与 iframe，远端实例重启窗口内的 502 也会被误判成入口死亡。
export function terminalConnectFailure(error: unknown, target: MachineState): boolean {
  if (target.dshMissing === true || target.gatewayExhausted === true)
    return true
  return error instanceof RemoteError && (error.code === 'machine-dsh-missing'
    || /^(?:REMOTE_DSH_(?:UPGRADE_FAILED|VERSION_UNSUPPORTED|VERSION_UNVERIFIABLE|PACKAGE_INVALID|PACKAGE_UNREADABLE)|REMOTE_INSTANCE_PROFILE_MISMATCH|REMOTE_PLATFORM_UNSUPPORTED):/u.test(error.message))
}

export function noteConnectFailure(machineId: MachineId, message: string): void {
  const target = machineStates.get(machineId)
  if (target === undefined)
    return
  const redactedMessage = redacted(machineId, message)
  target.lastError = redactedMessage
  if (message.includes('REMOTE_NOT_INSTALLED'))
    target.dshMissing = true
  events.append(machineId, 'auth', redactedMessage)
}
export function stopReconnect(target: MachineState): void {
  if (target.reconnect?.timer !== undefined)
    clearTimeout(target.reconnect.timer)
  delete target.reconnect
}

export function refuseWhileReconnecting(machineId: MachineId, target: MachineState): void {
  const rec = target.reconnect
  if (rec === undefined)
    return
  throw new RemoteError(
    'machine-reconnecting',
    machineId,
    `machine is reconnecting (attempt ${rec.attempt} of ${hostConfig().reconnectMaxAttempts}); `
    + 'wait for the automatic retry or disconnect first',
  )
}

export function redacted(machineId: MachineId, text: string): string {
  const profile = machineProfiles.get(machineId)
  let out = text
  for (const secret of [profile?.password, profile?.passphrase]) {
    if (secret !== undefined && secret !== '')
      out = out.replaceAll(secret, '***')
  }
  return out
}
export function profileView(profile: MachineProfile): MachineView {
  return {
    id: profile.id,
    name: profile.name,
    host: profile.host,
    port: profile.port,
    user: profile.user,
    hasPassword: profile.password !== undefined,
    hasPassphrase: profile.passphrase !== undefined,
    remotePort: profile.remotePort,
    ...profile.profileName === undefined ? {} : { profileName: profile.profileName },
    ...profile.startCommand === undefined ? {} : { startCommand: profile.startCommand },
    ...profile.color === undefined ? {} : { color: profile.color },
    ...profile.tintBorder === true ? { tintBorder: true } : {},
  }
}

export async function openSessionOrFail(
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

export function settlingEventSink(machineId: MachineId, onSettle: () => void): NonNullable<BootstrapHooks['onEvent']> {
  return (stage, line, options) => {
    if (options?.terminal !== undefined)
      onSettle()
    events.append(machineId, stage, line, options)
  }
}
