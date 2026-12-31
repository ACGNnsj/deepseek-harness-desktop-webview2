import type { MachineId, MachineProfile, RemoteInstallResult, RemoteSession } from '../../types/index'
import type { BootstrapHooks } from '../bootstrap.types'
import type { MachineState } from '../machine.types'
import type { MachineContext } from './state'
import { messageOf } from '../../../shared/error'
import { REMOTE_ROOT } from '../../config/constants'
import { RemoteError } from '../../types/index'
import { readListenerState } from '../../utils/instance'
import { skippedVerificationSummary } from '../bootstrap.instance'
import { planRemoteInstall } from '../bootstrap.plan'
import { assertRemoteDshVersion, checkMissingCommand, describeExecFailure, firstLineOf, missingComponentsOf, safeProfileName } from '../bootstrap.probe'
import { performConnect } from './connect'
import { beginReconnect } from './reconnect'
import { AttemptCancelled } from './state'

export async function performInstall(
  ctx: MachineContext,
  machineId: MachineId,
  profile: MachineProfile,
  options: { force?: boolean, ackProfileMismatch?: boolean },
  signal: AbortSignal | undefined,
  connectAfterInstall: (machineId: MachineId) => Promise<unknown>,
): Promise<RemoteInstallResult> {
  const force = options.force === true
  const target = ctx.ensureState(machineId)
  const generation = target.generation
  let settled = false
  const onEvent = ctx.settlingEventSink(machineId, () => {
    settled = true
  })
  const session = await ctx.openSessionOrFail(
    machineId,
    profile,
    signal,
    () => beginReconnect(ctx, machineId, (id, p) => performConnect(ctx, id, p)),
  )
  try {
    const result = await runInstallFlow(ctx, machineId, profile, target, generation, session, force, options.ackProfileMismatch === true, onEvent)
    await session.close().catch(() => undefined)
    if (generation === target.generation) {
      delete target.progress
      delete target.dshMissing
      delete target.lastError
      target.phase = 'disconnected'
      ctx.emit(machineId)
      void connectAfterInstall(machineId).catch(() => undefined)
    }
    return result
  }
  catch (error) {
    await session.close().catch(() => undefined)
    if (error instanceof AttemptCancelled)
      throw new RemoteError('machine-install-failed', machineId, 'install cancelled by disconnect')
    const message = ctx.redacted(machineId, messageOf(error))
    if (generation === target.generation && !settled)
      onEvent('failed', 'install 失败', { terminal: 'failed', reason: message })
    if (generation === target.generation) {
      delete target.progress
      target.lastError = message
      target.phase = 'disconnected'
      ctx.emit(machineId)
    }
    if (error instanceof RemoteError)
      throw error
    throw new RemoteError('machine-install-failed', machineId, message)
  }
}

async function runInstallFlow(
  ctx: MachineContext,
  machineId: MachineId,
  profile: MachineProfile,
  target: MachineState,
  generation: number,
  session: RemoteSession,
  force: boolean,
  ackProfileMismatch: boolean,
  onEvent: NonNullable<BootstrapHooks['onEvent']>,
): Promise<RemoteInstallResult> {
  onEvent('probe', '探测远端平台 (uname -srm)')
  const uname = await session.exec('uname -srm')
  if (uname.code !== 0)
    throw new Error(`cannot probe remote platform: ${describeExecFailure(uname.code, uname.stderr)}`)
  const plan = await planRemoteInstall(uname.stdout, ctx.adapters.config())
  onEvent('probe', `远端平台 ${plan.os}/${plan.arch}，安装源 ${plan.repo}${plan.dsh.kind === 'pkg-zip' ? ` tag ${plan.dsh.tag}` : ` npm ${plan.dsh.version}`}`)
  for (const note of plan.notes)
    onEvent('probe', note)

  const profileName = safeProfileName(profile.profileName)
  await verifyInstallPreconditions(session, profile, profileName, force, ackProfileMismatch, onEvent)

  const missing = missingComponentsOf((await session.exec(checkMissingCommand())).stdout)
  const skips: string[] = []
  if (missing.length > 0 || force) {
    onEvent('probe', missing.length > 0 ? `缺失组件: ${missing.join(', ')}` : '重新安装: 按请求强制重装远端三件套')
    skips.push(...await ctx.adapters.bootstrap.install(session, plan, {
      onEvent,
      onProgress: (progress) => {
        if (generation !== target.generation)
          return
        target.progress = progress
        ctx.emit(machineId)
      },
    }, { force, profileName, remotePort: profile.remotePort }))
    if (generation !== target.generation)
      throw new AttemptCancelled()
  }
  else {
    onEvent('probe', '三件套已就绪，跳过安装')
  }

  const dshPath = await verifyInstalledEntry(machineId, profile, session, plan.dshEntry)
  const dshVersion = await assertRemoteDshVersion(session)
  const { copied, error: credentialsError } = await tryCopyCredentials(ctx, session)
  const dshRef = plan.dsh.kind === 'pkg-zip' ? plan.dsh.tag : `npm:${plan.dsh.version}`
  onEvent('install', `dsh 安装成功 (${dshVersion})${skippedVerificationSummary(plan.notes, skips)}`, { terminal: 'success' })
  return {
    installed: missing,
    dshRef,
    dshVersion,
    dshPath,
    credentialsCopied: copied,
    ...credentialsError === undefined ? {} : { credentialsError },
  }
}

async function verifyInstallPreconditions(
  session: RemoteSession,
  profile: MachineProfile,
  profileName: string,
  force: boolean,
  ackProfileMismatch: boolean,
  onEvent: NonNullable<BootstrapHooks['onEvent']>,
): Promise<void> {
  if (!force) {
    await assertRemoteDshVersion(session, true)
    return
  }
  const state = await readListenerState(session, profile.remotePort, profileName)
  if (state.verdict === 'mismatch' && !ackProfileMismatch) {
    throw new Error(`REMOTE_PROFILE_MISMATCH_CONFIRM_REQUIRED: 端口 ${profile.remotePort} 上跑的是远端档案「${state.actual}」，本机这条远端机器配的是「${profileName}」。强制重装会中断该实例，确认后重试。`)
  }
  if (state.verdict === 'mismatch')
    onEvent('probe', `已确认：端口 ${profile.remotePort} 上的实例用的是档案「${state.actual}」，与配置的「${profileName}」不符，继续强制重装`)
}

async function verifyInstalledEntry(
  machineId: MachineId,
  profile: MachineProfile,
  session: RemoteSession,
  dshEntry: string,
): Promise<string> {
  const dshExpr = `"$HOME/${REMOTE_ROOT}/dependencies/dsh/${dshEntry}"`
  const entryCheck = await session.exec(`test -f ${dshExpr} && printf '%s\\n' ${dshExpr}`)
  const dshPath = firstLineOf(entryCheck.stdout)
  if (entryCheck.code !== 0 || dshPath === '') {
    throw new RemoteError(
      'machine-dsh-missing',
      machineId,
      `dsh install finished on "${profile.host}" but the entry ${dshExpr} is not present`,
    )
  }
  return dshPath
}

async function tryCopyCredentials(ctx: MachineContext, session: RemoteSession): Promise<{ copied: boolean, error?: string }> {
  try {
    return { copied: await ctx.adapters.copyCredentials(session, ctx.adapters.harnessHome()) }
  }
  catch (error) {
    return { copied: false, error: error instanceof Error ? error.message : String(error) }
  }
}
