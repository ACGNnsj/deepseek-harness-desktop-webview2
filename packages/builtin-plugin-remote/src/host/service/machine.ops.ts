import type { MachineId, MachineProfile, RemoteInstallResult, RemoteLink, RemoteStreamHandle } from '../types/index'
import type { WorkspaceAllowlist } from '../utils/allowlist'
import type { BootstrapHooks } from './bootstrap.types'
import type { MachineState, ReconnectState } from './machine.types'
import { messageOf } from '../../shared/error'
import { REMOTE_ROOT } from '../config/constants'
import { hostConfig, machineProfiles, machineRuntimeDeps, machineStates } from '../config/runtime'
import { RemoteError } from '../types/index'
import { carryWorkspaceAllowlist } from '../utils/allowlist'
import { readListenerState } from '../utils/instance'
import { syncBundledPlugins } from '../utils/plugins-sync'
import { bootstrap } from './bootstrap'
import { assertRemoteDshVersion, checkMissingCommand, describeExecFailure, ensurePnpmCommand, firstLineOf, missingComponentsOf, planRemoteInstall, safeProfileName, skippedVerificationSummary } from './bootstrap.utils'
import { events } from './events'
import { gateway } from './gateway'
import { AttemptCancelled, cancelAttempt, ensureState, noteConnectFailure, openSessionOrFail, readRemoteWebToken, redacted, settlingEventSink, stopReconnect, terminalConnectFailure } from './machine.helpers'
import { copyCredentials, describeSshFailure, isGatewayPortExhausted, outboundEntryId, tunnelRefused } from './machine.profiles'

export interface MachineHostHooks {
  emit: (machineId: MachineId) => void
  localAllowlist: () => WorkspaceAllowlist
  connect: (machineId: MachineId) => Promise<RemoteLink>
}

export async function performConnect(hooks: MachineHostHooks, machineId: MachineId, profile: MachineProfile, signal?: AbortSignal): Promise<RemoteLink> {
  const target = ensureState(machineId)
  const generation = target.generation
  let bootstrapSettled = false
  let portExhausted = false
  const append = settlingEventSink(machineId, () => {
    bootstrapSettled = true
  })
  const onEvent: NonNullable<BootstrapHooks['onEvent']> = (stage, line, options) => {
    if (generation === target.generation)
      append(stage, line, options)
  }
  const session = await openSessionOrFail(machineId, profile, signal)
  if (generation !== target.generation) {
    await session.close().catch(() => undefined)
    throw new RemoteError('machine-connect-failed', machineId, 'connection cancelled by disconnect')
  }
  target.session = session
  function assertActive(): void {
    if (generation !== target.generation)
      throw new AttemptCancelled()
  }
  try {
    await syncBundledPlugins(session, safeProfileName(profile.profileName), profile.remotePort, {
      tree: machineRuntimeDeps().bundledPluginsTree,
      onEvent,
    })
  }
  catch (error) {
    onEvent('install', `捆绑插件同步失败（降级原生 UI）: ${messageOf(error)}`)
  }
  try {
    assertActive()
    await session.exec(ensurePnpmCommand())
    onEvent('install', '远端 pnpm 垫片就绪（dsh plugin 依赖它）')
  }
  catch (error) {
    onEvent('install', `远端 pnpm 垫片写入失败: ${messageOf(error)}`)
  }
  try {
    assertActive()
    const added = await carryWorkspaceAllowlist(session, safeProfileName(profile.profileName), hooks.localAllowlist())
    if (added.length > 0)
      onEvent('install', `远端构建放行白名单已补齐 ${added.length} 项（git 插件 prepare 门禁）`)
  }
  catch (error) {
    onEvent('install', `构建放行白名单同步失败: ${messageOf(error)}`)
  }
  try {
    assertActive()
    await bootstrap.provision(
      session,
      profile,
      {
        assertActive,
        onProgress: (progress) => {
          if (generation === target.generation) {
            target.progress = progress
            hooks.emit(machineId)
          }
        },
        onEvent,
      },
    )
    assertActive()
    const tunnel = await session.stream(profile.remotePort, target.preferredTunnelPort)
    if (generation !== target.generation) {
      await tunnel.close().catch(() => undefined)
      throw new AttemptCancelled()
    }
    const entryId = outboundEntryId(machineId)
    let entryPort: number
    try {
      const entry = await gateway.start({
        id: entryId,
        kind: 'outbound',
        upstream: `http://127.0.0.1:${tunnel.localPort}`,
        port: target.preferredGatewayPort ?? 0,
        tokenProvider: async (authority) => {
          const token = await readRemoteWebToken(session, profile.remotePort)
          return token === undefined ? undefined : `http://${authority}/?token=${token}`
        },
      })
      if (generation !== target.generation) {
        await cancelAttempt(entryId, tunnel)
        throw new AttemptCancelled()
      }
      entryPort = entry.port
    }
    catch (error) {
      if (!(error instanceof AttemptCancelled)) {
        await tunnel.close().catch(() => undefined)
        portExhausted = isGatewayPortExhausted(error)
      }
      throw error
    }
    const unsubscribe = gateway.subscribe((event) => {
      if (event.id !== entryId || (event.kind !== 'stopped' && event.kind !== 'upstream' && event.kind !== 'cookie' && event.kind !== 'compression'))
        return
      if (machineStates.get(machineId)?.tunnel !== tunnel)
        return
      // 铸造 / 压缩失败只留可读事件：单条请求的降级不该改写 link 级状态
      if (event.kind === 'cookie' || event.kind === 'compression') {
        events.append(machineId, 'reconnect', redacted(machineId, `网关转发异常：${event.line}`))
        return
      }
      // 本回调与网关写回下游响应同处一条调用链：必须让当前响应先出网，否则拆除会截断响应体。
      const dead = event.kind === 'stopped'
      setImmediate(() => {
        void gatewayFailure(hooks, machineId, tunnel, event.line, dead)
      })
    })
    const link: RemoteLink = { machineId, tunnelBaseUrl: `http://127.0.0.1:${entryPort}` }
    const reconnected = target.reconnect !== undefined ? target.reconnect.reasons.length : undefined
    target.tunnel = tunnel
    target.gateway = { id: entryId, unsubscribe }
    target.link = link
    target.preferredTunnelPort = tunnel.localPort
    target.preferredGatewayPort = entryPort
    if (session.authMethod === undefined)
      delete target.authMethod
    else
      target.authMethod = session.authMethod
    delete target.progress
    stopReconnect(target)
    target.phase = 'connected'
    session.onClosed(() => {
      if (machineStates.get(machineId)?.session !== session)
        return
      detach(hooks, machineId, 'SSH connection closed')
    })
    hooks.emit(machineId)
    events.append(
      machineId,
      'auth',
      redacted(machineId, `connected to ${profile.host}${session.authMethod === undefined ? '' : ` (auth: ${session.authMethod})`}`),
      { terminal: 'success' },
    )
    if (reconnected !== undefined) {
      events.append(
        machineId,
        'reconnect',
        redacted(machineId, `reconnected to ${profile.host} after ${reconnected} failed attempt(s)`),
        { terminal: 'success' },
      )
    }
    return link
  }
  catch (error) {
    if (target.session === session) {
      delete target.session
      await session.close().catch(() => undefined)
    }
    if (generation !== target.generation || error instanceof AttemptCancelled)
      throw new RemoteError('machine-connect-failed', machineId, 'connection cancelled by disconnect')
    const message = redacted(machineId, messageOf(error))
    if (generation === target.generation && !bootstrapSettled)
      onEvent('failed', 'bootstrap 失败', { terminal: 'failed', reason: message })
    if (generation === target.generation) {
      delete target.progress
      noteConnectFailure(machineId, message)
      if (portExhausted)
        target.gatewayExhausted = true
      target.phase = 'disconnected'
      hooks.emit(machineId)
    }
    throw new RemoteError('machine-bootstrap-failed', machineId, message)
  }
}
async function gatewayFailure(hooks: MachineHostHooks, machineId: MachineId, tunnel: RemoteStreamHandle, line: string, dead: boolean): Promise<void> {
  const target = machineStates.get(machineId)
  if (target === undefined || target.tunnel !== tunnel)
    return
  if (!dead && !await tunnelRefused(tunnel.localPort)) {
    recordGatewayIncident(hooks, machineId, `网关转发失败：${line}`)
    return
  }
  detach(hooks, machineId, `网关入口异常退出：${line}`)
}

/** 直连隧道口：只有本机回环上的 ECONNREFUSED 才等于「隧道口不再监听」；转发腿上的复位与超时都算隧道仍在。 */

function recordGatewayIncident(hooks: MachineHostHooks, machineId: MachineId, reason: string): void {
  const target = machineStates.get(machineId)
  if (target === undefined)
    return
  target.lastError = redacted(machineId, reason)
  events.append(machineId, 'reconnect', target.lastError)
  hooks.emit(machineId)
}
function detach(hooks: MachineHostHooks, machineId: MachineId, reason: string): void {
  const target = machineStates.get(machineId)
  if (target === undefined)
    return
  const entry = target.gateway
  const tunnel = target.tunnel
  const session = target.session
  delete target.gateway
  delete target.session
  delete target.tunnel
  delete target.link
  delete target.progress
  target.lastError = redacted(machineId, reason)
  if (entry !== undefined)
    entry.unsubscribe()
  const pending = Promise.all([
    entry === undefined ? undefined : gateway.stop(entry.id).catch(() => undefined),
    tunnel === undefined ? undefined : tunnel.close().catch(() => undefined),
    session === undefined ? undefined : session.close().catch(() => undefined),
  ]).then(() => undefined)
  beginReconnect(hooks, machineId, pending)
}

export function beginReconnect(hooks: MachineHostHooks, machineId: MachineId, pending?: Promise<void>): void {
  const target = ensureState(machineId)
  if (target.reconnect !== undefined) {
    if (pending !== undefined) {
      const previous = target.reconnect.pending
      target.reconnect.pending = previous === undefined ? pending : Promise.all([previous, pending]).then(() => undefined)
    }
    return
  }
  target.reconnect = {
    generation: target.generation,
    attempt: 0,
    reasons: [target.lastError ?? 'connection failed'],
    ...pending === undefined ? {} : { pending },
  }
  scheduleReconnect(hooks, machineId)
}

function scheduleReconnect(hooks: MachineHostHooks, machineId: MachineId): void {
  const target = machineStates.get(machineId)
  const rec = target?.reconnect
  if (target === undefined || rec === undefined)
    return
  const config = hostConfig()
  rec.attempt += 1
  if (rec.attempt > config.reconnectMaxAttempts) {
    giveUp(hooks, machineId, target)
    return
  }
  const delay = Math.min(config.reconnectInitialDelayMs * 2 ** (rec.attempt - 1), config.reconnectMaxDelayMs)
  rec.nextRetryAt = Date.now() + delay
  target.phase = 'reconnecting'
  delete target.progress
  hooks.emit(machineId)
  events.append(
    machineId,
    'reconnect',
    redacted(machineId, `retrying in ${Math.round(delay / 100) / 10} s (attempt ${rec.attempt} of ${config.reconnectMaxAttempts})`),
  )
  rec.timer = setTimeout(() => {
    void attemptReconnect(hooks, machineId, rec)
  }, delay)
  rec.timer.unref?.()
}

async function attemptReconnect(hooks: MachineHostHooks, machineId: MachineId, expected: ReconnectState): Promise<void> {
  const target = machineStates.get(machineId)
  const rec = target?.reconnect
  if (target === undefined || rec !== expected || rec.generation !== target.generation)
    return
  const profile = machineProfiles.get(machineId)
  if (profile === undefined)
    return
  const pending = rec.pending
  delete rec.pending
  if (pending !== undefined)
    await pending
  const current = machineStates.get(machineId)
  const active = current?.reconnect
  if (current === undefined || active !== rec || rec.generation !== current.generation)
    return
  delete rec.nextRetryAt
  current.progress = { phase: 'handshake' }
  hooks.emit(machineId)
  try {
    await performConnect(hooks, machineId, profile)
  }
  catch (error) {
    if (error instanceof AttemptCancelled)
      return
    const after = machineStates.get(machineId)
    const loop = after?.reconnect
    if (after === undefined || loop !== rec || rec.generation !== after.generation)
      return
    loop.reasons.push(after.lastError ?? describeSshFailure(error))
    if (terminalConnectFailure(error, after)) {
      giveUp(hooks, machineId, after)
      return
    }
    scheduleReconnect(hooks, machineId)
  }
}

export function giveUp(hooks: MachineHostHooks, machineId: MachineId, target: MachineState): void {
  const rec = target.reconnect
  stopReconnect(target)
  delete target.progress
  target.phase = 'given-up'
  const last = rec?.reasons[rec.reasons.length - 1] ?? target.lastError ?? 'connection failed'
  target.lastError = rec === undefined
    ? redacted(machineId, last)
    : redacted(machineId, `connect failed after ${rec.reasons.length} tries: ${last}`)
  hooks.emit(machineId)
  events.append(machineId, 'reconnect', target.lastError, { terminal: 'failed', reason: target.lastError })
}
export async function performRestart(hooks: MachineHostHooks, machineId: MachineId, profile: MachineProfile): Promise<void> {
  const target = ensureState(machineId)
  const generation = target.generation
  const session = await openSessionOrFail(machineId, profile)
  try {
    target.progress = { phase: 'starting' }
    hooks.emit(machineId)
    await bootstrap.restart(session, profile, {
      onEvent: (stage, line, options) => {
        if (generation === target.generation)
          events.append(machineId, stage, line, options)
      },
      onProgress: (progress) => {
        if (generation !== target.generation)
          return
        target.progress = progress
        hooks.emit(machineId)
      },
    })
  }
  catch (error) {
    if (error instanceof RemoteError)
      throw error
    throw new RemoteError('machine-restart-failed', machineId, redacted(machineId, messageOf(error)))
  }
  finally {
    if (generation === target.generation) {
      delete target.progress
      hooks.emit(machineId)
    }
    await session.close().catch(() => undefined)
  }
}

export async function performInstall(hooks: MachineHostHooks, machineId: MachineId, profile: MachineProfile, options: { force?: boolean, ackProfileMismatch?: boolean }, signal?: AbortSignal): Promise<RemoteInstallResult> {
  const force = options.force === true
  const config = hostConfig()
  const target = ensureState(machineId)
  const generation = target.generation
  let settled = false
  const onEvent = settlingEventSink(machineId, () => {
    settled = true
  })
  const session = await openSessionOrFail(machineId, profile, signal, () => beginReconnect(hooks, machineId))
  try {
    onEvent('probe', '探测远端平台 (uname -srm)')
    const uname = await session.exec('uname -srm')
    if (uname.code !== 0)
      throw new Error(`cannot probe remote platform: ${describeExecFailure(uname.code, uname.stderr)}`)
    const plan = await planRemoteInstall(uname.stdout, config)
    onEvent('probe', `远端平台 ${plan.os}/${plan.arch}，安装源 ${plan.repo}${plan.dsh.kind === 'pkg-zip' ? ` tag ${plan.dsh.tag}` : ` npm ${plan.dsh.version}`}`)
    for (const note of plan.notes)
      onEvent('probe', note)
    if (!force)
      await assertRemoteDshVersion(session, true)
    const profileName = safeProfileName(profile.profileName)
    if (force) {
      const state = await readListenerState(session, profile.remotePort, profileName)
      if (state.verdict === 'mismatch' && options.ackProfileMismatch !== true) {
        throw new Error(`REMOTE_PROFILE_MISMATCH_CONFIRM_REQUIRED: 端口 ${profile.remotePort} 上跑的是远端档案「${state.actual}」，本机这条远端机器配的是「${profileName}」。强制重装会中断该实例，确认后重试。`)
      }
      if (state.verdict === 'mismatch')
        onEvent('probe', `已确认：端口 ${profile.remotePort} 上的实例用的是档案「${state.actual}」，与配置的「${profileName}」不符，继续强制重装`)
    }
    const missing = missingComponentsOf((await session.exec(checkMissingCommand())).stdout)
    const skips: string[] = []
    if (missing.length > 0 || force) {
      onEvent('probe', missing.length > 0 ? `缺失组件: ${missing.join(', ')}` : '重新安装: 按请求强制重装远端三件套')
      skips.push(...await bootstrap.install(session, plan, {
        onEvent,
        onProgress: (progress) => {
          if (generation !== target.generation)
            return
          target.progress = progress
          hooks.emit(machineId)
        },
      }, { force, profileName, remotePort: profile.remotePort }))
      if (generation !== target.generation)
        throw new AttemptCancelled()
    }
    else {
      onEvent('probe', '三件套已就绪，跳过安装')
    }
    const dshExpr = `"$HOME/${REMOTE_ROOT}/dependencies/dsh/${plan.dshEntry}"`
    const entryCheck = await session.exec(`test -f ${dshExpr} && printf '%s\\n' ${dshExpr}`)
    const dshPath = firstLineOf(entryCheck.stdout)
    if (entryCheck.code !== 0 || dshPath === '') {
      throw new RemoteError(
        'machine-dsh-missing',
        machineId,
        `dsh install finished on "${profile.host}" but the entry ${dshExpr} is not present`,
      )
    }
    const dshVersion = await assertRemoteDshVersion(session)
    let credentialsCopied = false
    let credentialsError: string | undefined
    try {
      credentialsCopied = await copyCredentials(session)
    }
    catch (error) {
      credentialsError = error instanceof Error ? error.message : String(error)
    }
    const dshRef = plan.dsh.kind === 'pkg-zip' ? plan.dsh.tag : `npm:${plan.dsh.version}`
    onEvent('install', `dsh 安装成功 (${dshVersion})${skippedVerificationSummary(plan.notes, skips)}`, { terminal: 'success' })
    await session.close().catch(() => undefined)
    if (generation === target.generation) {
      delete target.progress
      delete target.dshMissing
      delete target.lastError
      target.phase = 'disconnected'
      hooks.emit(machineId)
      void hooks.connect(machineId).catch(() => undefined)
    }
    return {
      installed: missing,
      dshRef,
      dshVersion,
      dshPath,
      credentialsCopied,
      ...credentialsError === undefined ? {} : { credentialsError },
    }
  }
  catch (error) {
    await session.close().catch(() => undefined)
    if (error instanceof AttemptCancelled)
      throw new RemoteError('machine-install-failed', machineId, 'install cancelled by disconnect')
    const message = redacted(machineId, messageOf(error))
    if (generation === target.generation && !settled)
      onEvent('failed', 'install 失败', { terminal: 'failed', reason: message })
    if (generation === target.generation) {
      delete target.progress
      target.lastError = message
      target.phase = 'disconnected'
      hooks.emit(machineId)
    }
    if (error instanceof RemoteError)
      throw error
    throw new RemoteError('machine-install-failed', machineId, message)
  }
}
