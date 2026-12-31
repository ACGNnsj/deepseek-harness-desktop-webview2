import type { MachineId, MachineProfile, RemoteLink } from '../../types/index'
import type { MachineState, ReconnectState } from '../machine.types'
import type { MachineContext } from './state'
import { describeSshFailure } from '../machine.profiles'
import { AttemptCancelled, stopReconnect, terminalConnectFailure } from './state'

export type ConnectAttempt = (machineId: MachineId, profile: MachineProfile) => Promise<RemoteLink>

export function detach(ctx: MachineContext, machineId: MachineId, reason: string, attemptConnect: ConnectAttempt): void {
  const target = ctx.states.get(machineId)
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
  target.lastError = ctx.redacted(machineId, reason)
  if (entry !== undefined)
    entry.unsubscribe()
  const pending = Promise.all([
    entry === undefined ? undefined : ctx.adapters.gateway.stop(entry.id).catch(() => undefined),
    tunnel === undefined ? undefined : tunnel.close().catch(() => undefined),
    session === undefined ? undefined : session.close().catch(() => undefined),
  ]).then(() => undefined)
  beginReconnect(ctx, machineId, attemptConnect, pending)
}

export function beginReconnect(ctx: MachineContext, machineId: MachineId, attemptConnect: ConnectAttempt, pending?: Promise<void>): void {
  const target = ctx.ensureState(machineId)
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
  scheduleReconnect(ctx, machineId, attemptConnect)
}

export function giveUp(ctx: MachineContext, machineId: MachineId, target: MachineState): void {
  const rec = target.reconnect
  stopReconnect(target)
  delete target.progress
  target.phase = 'given-up'
  const last = rec?.reasons[rec.reasons.length - 1] ?? target.lastError ?? 'connection failed'
  target.lastError = rec === undefined
    ? ctx.redacted(machineId, last)
    : ctx.redacted(machineId, `connect failed after ${rec.reasons.length} tries: ${last}`)
  ctx.emit(machineId)
  ctx.adapters.events.append(machineId, 'reconnect', target.lastError, { terminal: 'failed', reason: target.lastError })
}

function scheduleReconnect(ctx: MachineContext, machineId: MachineId, attemptConnect: ConnectAttempt): void {
  const target = ctx.states.get(machineId)
  const rec = target?.reconnect
  if (target === undefined || rec === undefined)
    return
  const config = ctx.adapters.config()
  rec.attempt += 1
  if (rec.attempt > config.reconnectMaxAttempts) {
    giveUp(ctx, machineId, target)
    return
  }
  const delay = Math.min(config.reconnectInitialDelayMs * 2 ** (rec.attempt - 1), config.reconnectMaxDelayMs)
  rec.nextRetryAt = ctx.adapters.now() + delay
  target.phase = 'reconnecting'
  delete target.progress
  ctx.emit(machineId)
  ctx.adapters.events.append(
    machineId,
    'reconnect',
    ctx.redacted(machineId, `retrying in ${Math.round(delay / 100) / 10} s (attempt ${rec.attempt} of ${config.reconnectMaxAttempts})`),
  )
  rec.timer = setTimeout(() => {
    void attemptReconnect(ctx, machineId, rec, attemptConnect)
  }, delay)
  rec.timer.unref?.()
}

async function attemptReconnect(ctx: MachineContext, machineId: MachineId, expected: ReconnectState, attemptConnect: ConnectAttempt): Promise<void> {
  const target = ctx.states.get(machineId)
  const rec = target?.reconnect
  if (target === undefined || rec !== expected || rec.generation !== target.generation)
    return
  const profile = ctx.profiles.get(machineId)
  if (profile === undefined)
    return
  const pending = rec.pending
  delete rec.pending
  if (pending !== undefined)
    await pending
  const current = ctx.states.get(machineId)
  const active = current?.reconnect
  if (current === undefined || active !== rec || rec.generation !== current.generation)
    return
  delete rec.nextRetryAt
  current.progress = { phase: 'handshake' }
  ctx.emit(machineId)
  try {
    await attemptConnect(machineId, profile)
  }
  catch (error) {
    if (error instanceof AttemptCancelled)
      return
    const after = ctx.states.get(machineId)
    const loop = after?.reconnect
    if (after === undefined || loop !== rec || rec.generation !== after.generation)
      return
    loop.reasons.push(after.lastError ?? describeSshFailure(error))
    if (terminalConnectFailure(error, after)) {
      giveUp(ctx, machineId, after)
      return
    }
    scheduleReconnect(ctx, machineId, attemptConnect)
  }
}
