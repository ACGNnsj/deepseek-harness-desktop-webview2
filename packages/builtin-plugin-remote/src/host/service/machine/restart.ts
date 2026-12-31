import type { MachineId, MachineProfile } from '../../types/index'
import type { MachineContext } from './state'
import { messageOf } from '../../../shared/error'
import { RemoteError } from '../../types/index'

export async function performRestart(ctx: MachineContext, machineId: MachineId, profile: MachineProfile): Promise<void> {
  const target = ctx.ensureState(machineId)
  const generation = target.generation
  const session = await ctx.openSessionOrFail(machineId, profile)
  try {
    target.progress = { phase: 'starting' }
    ctx.emit(machineId)
    await ctx.adapters.bootstrap.restart(session, profile, {
      onEvent: (stage, line, options) => {
        if (generation === target.generation)
          ctx.adapters.events.append(machineId, stage, line, options)
      },
      onProgress: (progress) => {
        if (generation !== target.generation)
          return
        target.progress = progress
        ctx.emit(machineId)
      },
    })
  }
  catch (error) {
    if (error instanceof RemoteError)
      throw error
    throw new RemoteError('machine-restart-failed', machineId, ctx.redacted(machineId, messageOf(error)))
  }
  finally {
    if (generation === target.generation) {
      delete target.progress
      ctx.emit(machineId)
    }
    await session.close().catch(() => undefined)
  }
}
