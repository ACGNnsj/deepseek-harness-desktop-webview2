import type { MachineId, MachineProfile, RemoteLink, RemoteSession, RemoteStreamHandle } from '../../types/index'
import type { BootstrapHooks } from '../bootstrap.types'
import type { MachineState } from '../machine.types'
import type { MachineContext } from './state'
import { messageOf } from '../../../shared/error'
import { RemoteError } from '../../types/index'
import { ensurePnpmCommand, safeProfileName } from '../bootstrap.probe'
import { isGatewayPortExhausted, outboundEntryId } from '../machine.profiles'
import { detach } from './reconnect'
import { AttemptCancelled, stopReconnect } from './state'

export async function performConnect(
  ctx: MachineContext,
  machineId: MachineId,
  profile: MachineProfile,
  signal?: AbortSignal,
): Promise<RemoteLink> {
  const target = ctx.ensureState(machineId)
  const generation = target.generation
  let bootstrapSettled = false
  let portExhausted = false
  const append = ctx.settlingEventSink(machineId, () => {
    bootstrapSettled = true
  })
  const onEvent: NonNullable<BootstrapHooks['onEvent']> = (stage, line, options) => {
    if (generation === target.generation)
      append(stage, line, options)
  }
  const session = await ctx.openSessionOrFail(machineId, profile, signal)
  if (generation !== target.generation) {
    await session.close().catch(() => undefined)
    throw new RemoteError('machine-connect-failed', machineId, 'connection cancelled by disconnect')
  }
  target.session = session
  const assertActive = (): void => {
    if (generation !== target.generation)
      throw new AttemptCancelled()
  }

  await prepareRemoteSession(ctx, session, profile, assertActive, onEvent)

  try {
    assertActive()
    await ctx.adapters.bootstrap.provision(session, profile, {
      assertActive,
      onProgress: (progress) => {
        if (generation === target.generation) {
          target.progress = progress
          ctx.emit(machineId)
        }
      },
      onEvent,
    })
    assertActive()
    const { tunnel, entryId, entryPort } = await openOutboundTunnel(ctx, machineId, target, generation, session, profile, () => {
      portExhausted = true
    })
    return finalizeConnected(ctx, machineId, target, session, profile, tunnel, entryId, entryPort)
  }
  catch (error) {
    return await handleConnectError(ctx, machineId, target, generation, session, error, bootstrapSettled, portExhausted, onEvent)
  }
}

async function prepareRemoteSession(
  ctx: MachineContext,
  session: RemoteSession,
  profile: MachineProfile,
  assertActive: () => void,
  onEvent: NonNullable<BootstrapHooks['onEvent']>,
): Promise<void> {
  const profileName = safeProfileName(profile.profileName)
  try {
    await ctx.adapters.syncBundledPlugins(session, profileName, profile.remotePort, {
      tree: ctx.adapters.runtimeDeps().bundledPluginsTree,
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
    const added = await ctx.adapters.carryWorkspaceAllowlist(session, profileName, ctx.adapters.runtimeDeps().localAllowlist())
    if (added.length > 0)
      onEvent('install', `远端构建放行白名单已补齐 ${added.length} 项（git 插件 prepare 门禁）`)
  }
  catch (error) {
    onEvent('install', `构建放行白名单同步失败: ${messageOf(error)}`)
  }
}

async function openOutboundTunnel(
  ctx: MachineContext,
  machineId: MachineId,
  target: MachineState,
  generation: number,
  session: RemoteSession,
  profile: MachineProfile,
  onPortExhausted: () => void,
): Promise<{ tunnel: RemoteStreamHandle, entryId: string, entryPort: number }> {
  const tunnel = await session.stream(profile.remotePort, target.preferredTunnelPort)
  if (generation !== target.generation) {
    await tunnel.close().catch(() => undefined)
    throw new AttemptCancelled()
  }
  const entryId = outboundEntryId(machineId)
  try {
    const entry = await ctx.adapters.gateway.start({
      id: entryId,
      kind: 'outbound',
      upstream: `http://127.0.0.1:${tunnel.localPort}`,
      port: target.preferredGatewayPort ?? 0,
      tokenProvider: async (authority) => {
        const token = await ctx.adapters.readRemoteWebToken(session, profile.remotePort)
        return token === undefined ? undefined : `http://${authority}/?token=${token}`
      },
    })
    if (generation !== target.generation) {
      await ctx.cancelAttempt(entryId, tunnel)
      throw new AttemptCancelled()
    }
    return { tunnel, entryId, entryPort: entry.port }
  }
  catch (error) {
    if (!(error instanceof AttemptCancelled)) {
      await tunnel.close().catch(() => undefined)
      if (isGatewayPortExhausted(error))
        onPortExhausted()
    }
    throw error
  }
}

function finalizeConnected(
  ctx: MachineContext,
  machineId: MachineId,
  target: MachineState,
  session: RemoteSession,
  profile: MachineProfile,
  tunnel: RemoteStreamHandle,
  entryId: string,
  entryPort: number,
): RemoteLink {
  const attemptReconnectConnect = (id: MachineId, p: MachineProfile): Promise<RemoteLink> => performConnect(ctx, id, p)
  const unsubscribe = ctx.adapters.gateway.subscribe((event) => {
    if (event.id !== entryId || (event.kind !== 'stopped' && event.kind !== 'upstream' && event.kind !== 'cookie' && event.kind !== 'compression'))
      return
    if (ctx.states.get(machineId)?.tunnel !== tunnel)
      return
    // 铸造 / 压缩失败只留可读事件：单条请求的降级不该改写 link 级状态
    if (event.kind === 'cookie' || event.kind === 'compression') {
      ctx.adapters.events.append(machineId, 'reconnect', ctx.redacted(machineId, `网关转发异常：${event.line}`))
      return
    }
    // 本回调与网关写回下游响应同处一条调用链：必须让当前响应先出网，否则拆除会截断响应体。
    const dead = event.kind === 'stopped'
    setImmediate(() => {
      void gatewayFailure(ctx, machineId, tunnel, event.line, dead, attemptReconnectConnect)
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
    if (ctx.states.get(machineId)?.session !== session)
      return
    detach(ctx, machineId, 'SSH connection closed', attemptReconnectConnect)
  })
  ctx.emit(machineId)
  ctx.adapters.events.append(
    machineId,
    'auth',
    ctx.redacted(machineId, `connected to ${profile.host}${session.authMethod === undefined ? '' : ` (auth: ${session.authMethod})`}`),
    { terminal: 'success' },
  )
  if (reconnected !== undefined) {
    ctx.adapters.events.append(
      machineId,
      'reconnect',
      ctx.redacted(machineId, `reconnected to ${profile.host} after ${reconnected} failed attempt(s)`),
      { terminal: 'success' },
    )
  }
  return link
}

async function handleConnectError(
  ctx: MachineContext,
  machineId: MachineId,
  target: MachineState,
  generation: number,
  session: RemoteSession,
  error: unknown,
  bootstrapSettled: boolean,
  portExhausted: boolean,
  onEvent: NonNullable<BootstrapHooks['onEvent']>,
): Promise<never> {
  if (target.session === session) {
    delete target.session
    await session.close().catch(() => undefined)
  }
  if (generation !== target.generation || error instanceof AttemptCancelled)
    throw new RemoteError('machine-connect-failed', machineId, 'connection cancelled by disconnect')
  const message = ctx.redacted(machineId, messageOf(error))
  if (!bootstrapSettled)
    onEvent('failed', 'bootstrap 失败', { terminal: 'failed', reason: message })
  delete target.progress
  ctx.noteConnectFailure(machineId, message)
  if (portExhausted)
    target.gatewayExhausted = true
  target.phase = 'disconnected'
  ctx.emit(machineId)
  throw new RemoteError('machine-bootstrap-failed', machineId, message)
}

async function gatewayFailure(
  ctx: MachineContext,
  machineId: MachineId,
  tunnel: RemoteStreamHandle,
  line: string,
  dead: boolean,
  attemptConnect: (id: MachineId, profile: MachineProfile) => Promise<RemoteLink>,
): Promise<void> {
  const target = ctx.states.get(machineId)
  if (target === undefined || target.tunnel !== tunnel)
    return
  if (!dead && !await ctx.adapters.tunnelRefused(tunnel.localPort)) {
    recordGatewayIncident(ctx, machineId, `网关转发失败：${line}`)
    return
  }
  detach(ctx, machineId, `网关入口异常退出：${line}`, attemptConnect)
}

function recordGatewayIncident(ctx: MachineContext, machineId: MachineId, reason: string): void {
  const target = ctx.states.get(machineId)
  if (target === undefined)
    return
  target.lastError = ctx.redacted(machineId, reason)
  ctx.adapters.events.append(machineId, 'reconnect', target.lastError)
  ctx.emit(machineId)
}
