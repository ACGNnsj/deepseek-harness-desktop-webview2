import type { Config } from '../config/schema'
import type { MachineProfile, RemoteMachineStage, RemoteSession } from '../types/index'
import type { BootstrapHooks, BootstrapInstallOptions, BootstrapLogLine, RemoteInstallPlan } from './bootstrap.types'
import semver from 'semver'
import { messageOf } from '../../shared/error'
import { BOOTSTRAP_LOG_PREFIX, REMOTE_ROOT } from '../config/constants'
import { clientUrlsFromBootHtml, looksLikePluginBundle, releaseVersionFromBootHtml } from '../utils/boot-html'
import { assertListenerProfile, listenerSnapshotCommand, parseListenerSnapshot, remoteInstanceStopCommand, remoteSlotClaimShell } from '../utils/instance'
import { shQuote } from '../utils/shell'
import { assertSupportedDshVersion, MINIMUM_DSH_VERSION, UnsupportedDshVersionError } from '../utils/version'
import { buildInstallScript, planRemoteInstall } from './bootstrap.plan'
import { assertRemoteDshVersion, bundleProbeCommand, checkMissingCommand, describeExecFailure, DSH_NPM_ENTRY, DSH_ZIP_ENTRY, logTailCommand, missingComponentsOf, REMOTE_PROBE_NO_DOWNLOADER, rootProbeCommand, rootStatusProbeCommand, safeProfileName, splitBundleProbeStdout, startCommandFor } from './bootstrap.probe'

const BOOTSTRAP_STAGES: Record<RemoteMachineStage, true> = {
  probe: true,
  download: true,
  verify: true,
  install: true,
  launch: true,
  ready: true,
  failed: true,
  auth: true,
  reconnect: true,
}

function isBootstrapStage(value: string): value is RemoteMachineStage {
  return (BOOTSTRAP_STAGES as Record<string, true | undefined>)[value] === true
}

export function parseBootstrapLine(chunk: string): BootstrapLogLine {
  const match = /^::dsh (\w+) (.*)$/u.exec(chunk)
  const stage = match?.[1]
  if (match === null || stage === undefined || !isBootstrapStage(stage))
    return { stage: 'install', line: chunk }
  return { stage, line: match[2] ?? '' }
}

export function createBootstrapLineDispatcher(onLine: (line: string) => void): { push: (chunk: string) => void, flush: () => void } {
  let pending = ''
  return {
    push(chunk: string): void {
      pending = `${pending}${chunk}`
      const lines = pending.split('\n')
      pending = lines.pop() ?? ''
      for (const line of lines) {
        if (line !== '')
          onLine(line)
      }
    },
    flush(): void {
      const line = pending
      pending = ''
      if (line !== '')
        onLine(line)
    },
  }
}

export function skippedVerificationSummary(notes: string[], skipLines: string[]): string {
  const items = [...new Set([...notes, ...skipLines].filter(item => item.includes('跳过')))]
  return items.length === 0 ? '' : `；跳过校验项: ${items.join('；')}`
}

async function assertListenerDshVersion(session: RemoteSession, port: number): Promise<void> {
  const unverifiable = (reason: string): never => {
    throw new Error(`REMOTE_DSH_VERSION_UNVERIFIABLE: 无法确认端口 ${port} 的 DSH 版本（${reason}）；需要可识别的 Node DSH 入口及只读进程权限`)
  }
  const command = listenerSnapshotCommand(port)
  const snapshot = await session.exec(command)
  if (snapshot.code !== 0)
    return unverifiable(snapshot.stderr.trim() || 'listener identity unavailable')
  const identity = parseListenerSnapshot(snapshot.stdout)
  if (identity === undefined)
    return unverifiable('invalid listener identity')
  const { cwd, argv } = identity
  const entry = argv[1]
  if (!/(?:^|\/)node(?:js)?$/u.test(argv[0] ?? '') || entry === undefined || entry === '' || entry.startsWith('-'))
    return unverifiable('unknown DSH command entry')
  const metadata = await session.exec([
    `cd ${shQuote(cwd)} || exit 1`,
    `REMOTE_DSH_LISTENER_ENTRY=${shQuote(entry)}`,
    'case "$REMOTE_DSH_LISTENER_ENTRY" in /*) ;; *) REMOTE_DSH_LISTENER_ENTRY="$PWD/$REMOTE_DSH_LISTENER_ENTRY" ;; esac',
    'COUNT=0',
    'while [ -L "$REMOTE_DSH_LISTENER_ENTRY" ]; do',
    '  [ "$COUNT" -lt 16 ] || exit 1; COUNT=$((COUNT + 1))',
    '  LINK=$(readlink "$REMOTE_DSH_LISTENER_ENTRY") || exit 1',
    '  case "$LINK" in /*) REMOTE_DSH_LISTENER_ENTRY=$LINK ;; *) REMOTE_DSH_LISTENER_ENTRY="$(dirname "$REMOTE_DSH_LISTENER_ENTRY")/$LINK" ;; esac',
    'done',
    '[ -f "$REMOTE_DSH_LISTENER_ENTRY" ] || exit 1',
    'DIR=$(CDPATH= cd -P "$(dirname "$REMOTE_DSH_LISTENER_ENTRY")" && pwd) || exit 1',
    'REMOTE_DSH_LISTENER_ENTRY="$DIR/$(basename "$REMOTE_DSH_LISTENER_ENTRY")"',
    'case "$REMOTE_DSH_LISTENER_ENTRY" in */lib/bin.js) ;; *) exit 1 ;; esac',
    `REMOTE_DSH_LISTENER_PACKAGE="\${REMOTE_DSH_LISTENER_ENTRY%/lib/bin.js}/package.json"`,
    'cat "$REMOTE_DSH_LISTENER_PACKAGE"',
  ].join('\n'))
  if (metadata.code !== 0)
    return unverifiable('listener package unreadable')
  let pkg: unknown
  try {
    pkg = JSON.parse(metadata.stdout)
  }
  catch {
    return unverifiable('invalid listener package')
  }
  if (typeof pkg !== 'object' || pkg === null || !('name' in pkg) || pkg.name !== '@deepseek-ai/dsh' || !('version' in pkg) || typeof pkg.version !== 'string')
    return unverifiable('listener is not an identifiable DSH package')
  const confirmed = await session.exec(command)
  if (confirmed.code !== 0 || confirmed.stdout !== snapshot.stdout)
    unverifiable('listener changed during version check')
  assertSupportedDshVersion(pkg.version)
}

export async function ensureRemoteInstance(
  session: RemoteSession,
  profile: MachineProfile,
  config: Config,
  hooks: BootstrapHooks = {},
): Promise<string> {
  const { onEvent, onProgress } = hooks
  const target = `${profile.host}:${profile.remotePort}`
  let upgradeFrom: string | undefined
  try {
    try {
      const ready = await judgeReadiness(session, profile, config)
      if (ready !== undefined) {
        emitReady(onEvent, target, ready)
        return target
      }
      if (profile.startCommand === undefined)
        await assertRemoteDshVersion(session, true)
    }
    catch (error) {
      if (!(error instanceof UnsupportedDshVersionError) || !semver.valid(error.version) || profile.startCommand !== undefined)
        throw error
      upgradeFrom = error.version
      const log = `正在升级 DSH ${upgradeFrom}（最低版本 ${MINIMUM_DSH_VERSION}）`
      onProgress?.({ phase: 'installing', log })
      onEvent?.('install', log)
    }
    let plan: RemoteInstallPlan | undefined
    let skipSummary = ''
    if (profile.startCommand === undefined) {
      onEvent?.('probe', '探测远端平台 (uname -srm)')
      const uname = await session.exec('uname -srm')
      if (uname.code !== 0)
        throw new Error(`无法探测远端平台: ${describeExecFailure(uname.code, uname.stderr)}`)
      plan = await planRemoteInstall(uname.stdout, config)
      hooks.assertActive?.()
      onEvent?.('probe', `远端平台 ${plan.os}/${plan.arch}，安装源 ${plan.repo}${plan.dsh.kind === 'pkg-zip' ? ` tag ${plan.dsh.tag}` : ` npm ${plan.dsh.version}`}`)
      for (const note of plan.notes)
        onEvent?.('probe', note)
      const missing = missingComponentsOf((await session.exec(checkMissingCommand())).stdout)
      let skips: string[] = []
      if (upgradeFrom !== undefined || missing.length > 0) {
        const profileName = safeProfileName(profile.profileName)
        if (upgradeFrom !== undefined) {
          await assertListenerProfile(session, profile.remotePort, profileName)
          onEvent?.('install', `升级 DSH ${upgradeFrom} → ${plan.dshVersion}`)
        }
        else {
          onEvent?.('probe', `缺失组件: ${missing.join(', ')}`)
        }
        const version = plan.dshVersion
        hooks.assertActive?.()
        skips = await runInstallScript(session, plan, config.installTimeoutMs!, {
          ...hooks,
          onProgress: progress => onProgress?.(upgradeFrom === undefined ? progress : { ...progress, item: version }),
        }, {
          force: upgradeFrom !== undefined,
          profileName,
          remotePort: profile.remotePort,
        })
      }
      else {
        onEvent?.('probe', '三件套已就绪，跳过安装')
      }
      hooks.assertActive?.()
      await assertRemoteDshVersion(session)
      skipSummary = skippedVerificationSummary(plan.notes, skips)
    }
    onProgress?.({ phase: 'starting' })
    onEvent?.('launch', `拉起远端实例 (端口 ${profile.remotePort})`)
    hooks.assertActive?.()
    const started = await session.exec(startCommandFor(profile, plan))
    if (started.code !== 0) {
      throw new Error(started.stdout.includes('REMOTE_NOT_INSTALLED')
        ? `remote runtime incomplete on "${profile.host}" (REMOTE_NOT_INSTALLED)`
        : `remote instance start failed on "${profile.host}": ${describeExecFailure(started.code, started.stderr)}`)
    }
    for (let attempt = 0; attempt < config.healthPollAttempts; attempt++) {
      onProgress?.({ phase: 'probing', attempt: attempt + 1, total: config.healthPollAttempts })
      await sleep(config.healthPollIntervalMs)
      hooks.assertActive?.()
      const verdict = await judgeReadiness(session, profile, config)
      if (verdict !== undefined) {
        emitReady(onEvent, target, verdict, skipSummary)
        return target
      }
    }
    const tail = await logTail(session, profile.remotePort)
    throw new Error(
      `remote dsh web did not become ready on "${target}" within ${config.healthPollAttempts} polls; `
      + `fallback probe: root ${await rootResponseVerdict(session, profile, config)}; `
      + `remote log tail: ${tail}`,
    )
  }
  catch (error) {
    hooks.assertActive?.()
    const reason = messageOf(error)
    if (upgradeFrom !== undefined && !reason.startsWith('REMOTE_PLATFORM_UNSUPPORTED:') && !reason.startsWith('REMOTE_INSTANCE_PROFILE_MISMATCH:'))
      return failBootstrap(onEvent, `REMOTE_DSH_UPGRADE_FAILED: DSH ${upgradeFrom} 升级失败：${reason}。请检查远端网络、磁盘空间与目录权限，确认端口 ${profile.remotePort} 上的旧实例已停止，再从机器菜单选择「重装 DSH」。`, '升级失败')
    if (error instanceof UnsupportedDshVersionError && profile.startCommand !== undefined)
      return failBootstrap(onEvent, `${reason}，或清除自定义启动命令后重新连接。`)
    return failBootstrap(onEvent, reason)
  }
}

export function buildRestartScript(profile: MachineProfile): string {
  const profileName = safeProfileName(profile.profileName)
  const managed = profile.startCommand === undefined
  const entrySection = managed
    ? [
        `if [ -f "$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}" ]; then DSH_BIN="$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}"`,
        `elif [ -f "$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}" ]; then DSH_BIN="$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}"`,
        'else echo "REMOTE_NOT_INSTALLED: 远端三件套未安装完整"; exit 1',
        'fi',
      ]
    : []
  const startSection = managed
    ? startCommandFor(profile, undefined, '"$DSH_BIN"').split('\n')
    : [startCommandFor(profile)]
  return [
    'set -eu',
    `ROOT="$HOME/${REMOTE_ROOT}"`,
    `TMP="$ROOT/tmp/restart.$$"`,
    'mkdir -p "$ROOT/dependencies" "$TMP"',
    'CLAIM=""',
    'cleanup() { rm -rf "$TMP"; rm -f "$CLAIM"; }',
    'trap cleanup EXIT',
    `log() { printf '${BOOTSTRAP_LOG_PREFIX}%s %s\\n' "$1" "$2"; }`,
    ...remoteSlotClaimShell('dsh', { busyText: '远端实例正被其它操作改动（切换核心、强制重装或插件同步）' }),
    ...remoteInstanceStopCommand(profileName, profile.remotePort),
    ...entrySection,
    ...startSection,
  ].join('\n')
}

export async function restartRemoteInstance(
  session: RemoteSession,
  profile: MachineProfile,
  config: Config,
  hooks: BootstrapHooks = {},
): Promise<string> {
  const { onEvent, onProgress } = hooks
  const target = `${profile.host}:${profile.remotePort}`
  const profileName = safeProfileName(profile.profileName)
  onEvent?.('launch', `重启远端实例（端口 ${profile.remotePort}，档案 ${profileName}）`)
  onProgress?.({ phase: 'starting' })
  const restarted = await session.exec(buildRestartScript(profile))
  if (restarted.code !== 0) {
    const message = restarted.stdout.includes('REMOTE_NOT_INSTALLED')
      ? `remote runtime incomplete on "${profile.host}" (REMOTE_NOT_INSTALLED)`
      : `remote instance restart failed on "${target}": ${describeExecFailure(restarted.code, restarted.stderr)}`
    return failBootstrap(onEvent, message, '重启失败')
  }
  for (let attempt = 0; attempt < config.healthPollAttempts; attempt++) {
    onProgress?.({ phase: 'probing', attempt: attempt + 1, total: config.healthPollAttempts })
    await sleep(config.healthPollIntervalMs)
    let verdict: string | undefined
    try {
      verdict = await judgeReadiness(session, profile, config)
    }
    catch (error) {
      return failBootstrap(onEvent, messageOf(error), '重启失败')
    }
    if (verdict !== undefined) {
      emitReady(onEvent, target, verdict)
      return target
    }
  }
  const tail = await logTail(session, profile.remotePort)
  return failBootstrap(
    onEvent,
    `remote dsh web did not become ready on "${target}" within ${config.healthPollAttempts} polls after restart; `
    + `fallback probe: root ${await rootResponseVerdict(session, profile, config)}; `
    + `remote log tail: ${tail}`,
    '重启失败',
  )
}

async function judgeReadiness(session: RemoteSession, profile: MachineProfile, config: Config): Promise<string | undefined> {
  const verdict = await probeReadiness(session, profile, config)
  if (verdict === undefined)
    return undefined
  // 端口上跑的是不是自己以为的那个档案：认得出且不是它就报错，不再静默复用别人的实例。
  await assertListenerProfile(session, profile.remotePort, safeProfileName(profile.profileName))
  return verdict
}

async function probeReadiness(session: RemoteSession, profile: MachineProfile, config: Config): Promise<string | undefined> {
  const root = await session.exec(rootProbeCommand(profile.remotePort, config.healthCheckTimeoutMs))
  if (root.code !== 0)
    return undefined
  const release = releaseVersionFromBootHtml(root.stdout)
  if (release !== undefined)
    assertSupportedDshVersion(release)
  const urls = clientUrlsFromBootHtml(profile.remotePort, root.stdout)
  if (urls === undefined) {
    const status = await session.exec(rootStatusProbeCommand(profile.remotePort, config.healthCheckTimeoutMs))
    if (status.code !== 0 || status.stdout.trim() !== '401')
      return undefined
    await assertListenerDshVersion(session, profile.remotePort)
    return 'auth required (HTTP 401)'
  }
  if (release === undefined)
    await assertListenerDshVersion(session, profile.remotePort)
  const first = urls[0]
  if (first === undefined)
    return undefined
  const probe = await session.exec(bundleProbeCommand(first, config.healthCheckTimeoutMs))
  const { body, status } = splitBundleProbeStdout(probe.stdout)
  if (probe.code === 0 && status >= 200 && status < 300 && looksLikePluginBundle(true, body))
    return `boot manifest (${urls.length} bundles)`
  return undefined
}

async function rootResponseVerdict(session: RemoteSession, profile: MachineProfile, config: Config): Promise<string> {
  const probe = await session.exec(rootStatusProbeCommand(profile.remotePort, config.healthCheckTimeoutMs))
  if (probe.stdout.includes(REMOTE_PROBE_NO_DOWNLOADER))
    return `no downloader (${REMOTE_PROBE_NO_DOWNLOADER}: 远端缺少 curl 与 wget，无法探测就绪状态)`
  return probe.code === 0 ? `root answered ${probe.stdout.trim() || '?'}` : 'no answer'
}

export async function runInstallScript(
  session: RemoteSession,
  plan: RemoteInstallPlan,
  installTimeoutMs: number,
  hooks: BootstrapHooks,
  options: BootstrapInstallOptions = {},
): Promise<string[]> {
  const { onEvent, onProgress } = hooks
  let log = ''
  const skips: string[] = []
  const dispatch = createBootstrapLineDispatcher((line) => {
    const parsed = parseBootstrapLine(line)
    if (parsed.stage === 'verify' && parsed.line.includes('跳过'))
      skips.push(parsed.line)
    onEvent?.(parsed.stage, parsed.line)
  })
  const result = await session.exec(buildInstallScript(plan, options), {
    timeoutMs: installTimeoutMs,
    onData: (chunk) => {
      log = `${log}${chunk}`.slice(-2000)
      dispatch.push(chunk)
      onProgress?.({ phase: 'installing', log })
    },
  })
  dispatch.flush()
  if (result.code !== 0) {
    const stream = [log.trim() || result.stdout.trim(), result.stderr.trim()].filter(Boolean).join('\n')
    const tail = stream === '' ? '(no output captured)' : stream.split('\n').slice(-5).join(' | ')
    throw new Error(`install failed on remote (exit ${result.code ?? '?'}): ${tail}`)
  }
  return skips
}

function emitReady(
  onEvent: BootstrapHooks['onEvent'],
  target: string,
  verdict: string,
  skipSummary = '',
): void {
  const base = verdict.startsWith('boot')
    ? `远端实例已就绪 (${target})`
    : `远端实例已就绪（${verdict}）`
  onEvent?.('ready', `${base}${skipSummary}`, { terminal: 'success' })
}

function failBootstrap(onEvent: BootstrapHooks['onEvent'], reason: string, line = 'bootstrap 失败'): never {
  onEvent?.('failed', line, { terminal: 'failed', reason })
  throw new Error(reason)
}

async function logTail(session: RemoteSession, remotePort: number): Promise<string> {
  try {
    const result = await session.exec(logTailCommand(remotePort))
    const tail = result.stdout.trim()
    return tail === '' ? '(log is empty)' : tail.split('\n').slice(-5).join(' | ')
  }
  catch {
    return '(log unreadable)'
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms))
}
