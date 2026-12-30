import type { MachineProfile, RemoteSession } from '../types/index'
import type { EnvCredentials, RemoteInstallPlan } from './bootstrap.types'
import { readFileSync } from 'node:fs'
import { messageOf } from '../../shared/error'
import { DEFAULT_REMOTE_PROFILE, REMOTE_ROOT, remotePidfile } from '../config/constants'
import { shQuote } from '../utils/shell'
import { assertSupportedDshVersion } from '../utils/version'

/**
 * 旧版桌面拉起的实例写的是整机一份的日志：同一台机器上多个实例都往里追加，
 * 拿最后一行就会拿到别的实例的令牌。读令牌时按端口过滤它，见 remoteWebTokenCommand。
 * issue #1573。
 */
const LEGACY_REMOTE_WEB_LOG = '.dsh/dsh-remote-web.log'

/** 远端实例的日志：按端口区分，一个端口上的实例写自己那份。 */
function remoteWebLog(port: number): string {
  return `.dsh/dsh-remote-web-${port}.log`
}

export const DSH_ZIP_ENTRY = 'node_modules/@deepseek-ai/dsh/lib/bin.js'

export const DSH_NPM_ENTRY = 'lib/bin.js'

export const PNPM_ENTRY = 'bin/pnpm.cjs'

export function checkMissingCommand(): string {
  return [
    `ROOT="$HOME/${REMOTE_ROOT}"`,
    `[ -x "$ROOT/runtime/bin/node" ] || echo node`,
    `[ -f "$ROOT/dependencies/pnpm/${PNPM_ENTRY}" ] || echo pnpm`,
    `if [ ! -f "$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}" ] && [ ! -f "$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}" ]; then echo dsh; fi`,
    'true',
  ].join('\n')
}

export function assertRemoteDshVersion(session: RemoteSession): Promise<string>
export function assertRemoteDshVersion(session: RemoteSession, allowMissing: true): Promise<string | undefined>
export async function assertRemoteDshVersion(session: RemoteSession, allowMissing = false): Promise<string | undefined> {
  const version = await readRemoteDshVersion(session)
  if (allowMissing && version === undefined)
    return
  if (version === undefined)
    throw new Error('REMOTE_NOT_INSTALLED: 远端 DSH 入口不存在')
  assertSupportedDshVersion(version)
  return version
}

export async function readRemoteDshVersion(session: RemoteSession): Promise<string | undefined> {
  const remote = await readRemoteDshPackage(session)
  if (remote.kind === 'unreadable')
    throw new Error(remote.error)
  return remote.kind === 'installed' ? remote.version : undefined
}

export type RemoteDshPackageState
  = | { kind: 'missing' }
    | { kind: 'installed', version: string }
    | { kind: 'unreadable', error: string }

export async function readRemoteDshPackage(session: RemoteSession): Promise<RemoteDshPackageState> {
  const result = await session.exec([
    `ROOT="$HOME/${REMOTE_ROOT}"`,
    `if [ -f "$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}" ]; then REMOTE_DSH_PACKAGE="$ROOT/dependencies/dsh/node_modules/@deepseek-ai/dsh/package.json"`,
    `elif [ -f "$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}" ]; then REMOTE_DSH_PACKAGE="$ROOT/dependencies/dsh/package.json"`,
    'else echo REMOTE_DSH_MISSING; exit 0; fi',
    'cat "$REMOTE_DSH_PACKAGE"',
  ].join('\n'))
  if (result.code === 0 && result.stdout.trim() === 'REMOTE_DSH_MISSING')
    return { kind: 'missing' }
  if (result.code !== 0)
    return { kind: 'unreadable', error: `REMOTE_DSH_PACKAGE_UNREADABLE: ${describeExecFailure(result.code, result.stderr)}` }
  try {
    const pkg: unknown = JSON.parse(result.stdout)
    if (typeof pkg === 'object' && pkg !== null && 'version' in pkg && typeof pkg.version === 'string' && pkg.version !== '')
      return { kind: 'installed', version: pkg.version }
  }
  catch (error) {
    return { kind: 'unreadable', error: `REMOTE_DSH_PACKAGE_INVALID: ${messageOf(error)}` }
  }
  return { kind: 'unreadable', error: 'REMOTE_DSH_PACKAGE_INVALID: 远端 dsh 包元数据缺少有效 version' }
}

export function missingComponentsOf(stdout: string): string[] {
  return stdout.split('\n').map(line => line.trim()).filter(line => line !== '' && ['node', 'dsh', 'pnpm'].includes(line))
}

export function layoutDshEntry(plan?: RemoteInstallPlan): string {
  return `$HOME/${REMOTE_ROOT}/dependencies/dsh/${plan?.dshEntry ?? DSH_ZIP_ENTRY}`
}

export function layoutNodeBinary(): string {
  return `"$HOME/${REMOTE_ROOT}/runtime/bin/node"`
}

export function layoutBinDir(): string {
  return `$HOME/${REMOTE_ROOT}/runtime/bin`
}

export function ensurePnpmCommand(): string {
  const shim = `#!/bin/sh\nexec "$HOME/${REMOTE_ROOT}/runtime/bin/node" "$HOME/${REMOTE_ROOT}/dependencies/pnpm/${PNPM_ENTRY}" "$@"\n`
  return `B="${layoutBinDir()}"; [ -x "$B/pnpm" ] || { mkdir -p "$B" && printf %s ${shQuote(shim)} > "$B/pnpm" && chmod +x "$B/pnpm"; }`
}

export function dshEntryProbeCommand(): string {
  return [
    `ROOT="$HOME/${REMOTE_ROOT}"`,
    `if [ -f "$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}" ]; then printf '%s\\n' "$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}"`,
    `elif [ -f "$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}" ]; then printf '%s\\n' "$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}"`,
    'fi',
    'true',
  ].join('\n')
}

/**
 * 取远端实例的启动令牌。
 *
 * 令牌属于实例，不属于机器：整机一份日志里取最后一行，拿到的是最后启动的那个实例的令牌。
 * 现在每个实例写自己那份日志（旧版桌面起的实例仍写整机日志，按端口过滤回退），
 * 取到的令牌就一定是这个端口上的实例的。issue #1573。
 */
export function remoteWebTokenCommand(port: number): string {
  return [
    `LOG="$HOME/${remoteWebLog(port)}"`,
    `LEGACY="$HOME/${LEGACY_REMOTE_WEB_LOG}"`,
    'TOKEN=""',
    'if [ -f "$LOG" ]; then TOKEN="$(grep -oE \'token=[A-Za-z0-9._~-]+\' "$LOG" 2>/dev/null | tail -n 1 | cut -d= -f2)"; fi',
    `if [ -z "$TOKEN" ] && [ -f "$LEGACY" ]; then TOKEN="$(grep -E ":${port}[/?]" "$LEGACY" 2>/dev/null | grep -oE 'token=[A-Za-z0-9._~-]+' | tail -n 1 | cut -d= -f2)"; fi`,
    'if [ -z "$TOKEN" ] && [ -f "$LEGACY" ]; then COUNT="$(grep -c -oE \'token=[A-Za-z0-9._~-]+\' "$LEGACY" 2>/dev/null || true)"; if [ "$COUNT" = "1" ]; then TOKEN="$(grep -oE \'token=[A-Za-z0-9._~-]+\' "$LEGACY" 2>/dev/null | tail -n 1 | cut -d= -f2)"; fi; fi',
    'printf \'%s\' "$TOKEN"',
  ].join('\n')
}

export function safeProfileName(raw: string | undefined): string {
  return raw !== undefined && /^[\w-]+$/.test(raw) ? raw : DEFAULT_REMOTE_PROFILE
}

export function startCommandFor(profile: MachineProfile, plan?: RemoteInstallPlan, entry?: string): string {
  if (plan !== undefined)
    assertSupportedDshVersion(plan.dshVersion)
  if (profile.startCommand !== undefined)
    return `mkdir -p "$HOME/.dsh" && ( ${profile.startCommand} >>"$HOME/${remoteWebLog(profile.remotePort)}" 2>&1 < /dev/null & ) &`
  const node = `$HOME/${REMOTE_ROOT}/runtime/bin/node`
  const dshBin = entry ?? layoutDshEntry(plan)
  const profileName = safeProfileName(profile.profileName)
  return [
    `ROOT="$HOME/${REMOTE_ROOT}"`,
    `NODE=${node}`,
    `DSH_BIN=${dshBin}`,
    `LOG_DIR="$HOME/.dsh"`,
    `LOG="$LOG_DIR/dsh-remote-web-${profile.remotePort}.log"`,
    `if [ ! -x "$NODE" ] || [ ! -f "$DSH_BIN" ]; then echo "REMOTE_NOT_INSTALLED: 远端三件套未安装完整"; exit 1; fi`,
    `mkdir -p "$LOG_DIR"`,
    `export PATH="$ROOT/runtime/bin:$PATH"`,
    // 远端核心要与本机桌面侧用同一套 TLS 信任库：Node 默认只信自带的 CA 列表，
    // 远端若经 TLS 中间人的代理出网（代理地址取远端自己的环境），证书校验会失败
    // （UNABLE_TO_VERIFY_LEAF_SIGNATURE）。先用远端自己的 node 试一次开关：不认就
    // 跳过，不能让一个不认的 flag 把远端核心带崩。
    `if "$NODE" --use-system-ca -e 0 2>/dev/null; then export NODE_OPTIONS="\${NODE_OPTIONS:-} --use-system-ca"; fi`,
    `export DSH_TELEMETRY_DISABLED=1 NO_COLOR=1 DSH_WEB_PORT=${profile.remotePort}`,
    `export DSH_REMOTE_SESSION_ORIGIN=${shQuote(profile.name)}`,
    `( sh -c 'echo $$ > "$1"; exec "$2" "$3" --profile "$5" --host 127.0.0.1 --port "$4" --no-open' dsh-remote "$HOME/${remotePidfile(profile.remotePort)}" "$NODE" "$DSH_BIN" ${profile.remotePort} ${profileName} </dev/null >>"$LOG" 2>&1 & )`,
    `echo "远端实例已拉起（档案: ${profileName}, 日志: $LOG）"`,
  ].join('\n')
}

export function readEnvCredentials(path: string): EnvCredentials {
  let text: string
  try {
    text = readFileSync(path, 'utf8')
  }
  catch {
    return {}
  }
  const out: EnvCredentials = {}
  const apiKey = envValueOf(text, 'DEEPSEEK_API_KEY')
  /* v8 ignore next -- attribution artifact: both arms are exercised by the credentials tests */
  if (apiKey !== undefined)
    out.apiKey = apiKey
  const baseUrl = envValueOf(text, 'DEEPSEEK_BASE_URL')
  if (baseUrl !== undefined)
    out.baseUrl = baseUrl
  return out
}

export function credentialsCopyCommand(credentials: EnvCredentials & { apiKey: string }): string {
  const managed = ['DEEPSEEK_API_KEY', ...(credentials.baseUrl === undefined ? [] : ['DEEPSEEK_BASE_URL'])]
  const writes = [`printf 'DEEPSEEK_API_KEY=%s\\n' ${shQuote(credentials.apiKey)}`]
  if (credentials.baseUrl !== undefined)
    writes.push(`printf 'DEEPSEEK_BASE_URL=%s\\n' ${shQuote(credentials.baseUrl)}`)
  const filter = managed.map(key => `^${key}=`).join('|')
  return [
    `mkdir -p "$HOME/.dsh"`,
    `if grep -q '^DEEPSEEK_API_KEY=' "$HOME/.dsh/.env" 2>/dev/null; then echo existing; else umask 077 && { grep -v -E '${filter}' "$HOME/.dsh/.env" 2>/dev/null || true; ${writes.join('; ')}; } > "$HOME/.dsh/.env.new" && mv -f "$HOME/.dsh/.env.new" "$HOME/.dsh/.env" && echo copied; fi`,
  ].join(' && ')
}

function envValueOf(text: string, key: string): string | undefined {
  for (const line of text.split('\n')) {
    if (!line.startsWith(`${key}=`))
      continue
    const value = line.slice(key.length + 1).trim().replace(/^"(.*)"$/u, '$1')
    return value === '' ? undefined : value
  }
  return undefined
}

export function firstLineOf(stdout: string): string {
  for (const line of stdout.split('\n')) {
    const trimmed = line.trim()
    if (trimmed !== '')
      return trimmed
  }
  return ''
}

export const REMOTE_PROBE_NO_DOWNLOADER = 'REMOTE_PROBE_NO_DOWNLOADER'

function withDownloaderFallback(curlArm: string, wgetArm: string): string {
  return [
    `if [ -n "$(command -v curl)" ]; then ${curlArm}`,
    `elif [ -n "$(command -v wget)" ]; then ${wgetArm}`,
    `else echo "${REMOTE_PROBE_NO_DOWNLOADER}: 远端缺少 curl 与 wget，无法探测就绪状态" >&2; exit 1; fi`,
  ].join('; ')
}

export function rootProbeCommand(remotePort: number, timeoutMs: number): string {
  const seconds = Math.max(1, Math.ceil(timeoutMs / 1000))
  return withDownloaderFallback(
    `curl -s -m ${seconds} http://127.0.0.1:${remotePort}/`,
    `wget -q -T ${seconds} -O - http://127.0.0.1:${remotePort}/; case $? in 0|6|8) ;; *) exit 1 ;; esac`,
  )
}

export function bundleProbeCommand(url: string, timeoutMs: number): string {
  const seconds = Math.max(1, Math.ceil(timeoutMs / 1000))
  return withDownloaderFallback(
    `curl -s -m ${seconds} -w '\\n%{http_code}' ${shQuote(url)}`,
    `wget -q -T ${seconds} -O - ${shQuote(url)} && printf '\\n200\\n' || printf '\\n0\\n'`,
  )
}

export function splitBundleProbeStdout(stdout: string): { body: string, status: number } {
  const trimmed = stdout.replace(/\n$/u, '')
  const index = trimmed.lastIndexOf('\n')
  if (index < 0) {
    const status = Number.parseInt(trimmed, 10)
    return Number.isNaN(status) ? { body: trimmed, status: 0 } : { body: '', status }
  }
  const status = Number.parseInt(trimmed.slice(index + 1).trim(), 10)
  return Number.isNaN(status) ? { body: trimmed, status: 0 } : { body: trimmed.slice(0, index), status }
}

export function logTailCommand(port: number): string {
  return [
    `LOG="$HOME/${remoteWebLog(port)}"`,
    `LEGACY="$HOME/${LEGACY_REMOTE_WEB_LOG}"`,
    'if [ -f "$LOG" ]; then tail -n 20 "$LOG"; elif [ -f "$LEGACY" ]; then tail -n 20 "$LEGACY"; fi',
  ].join('\n')
}

export function describeExecFailure(code: number | null, stderr: string): string {
  const tail = stderr.trim().split('\n').slice(-3).join(' | ')
  return `exit ${code ?? '?'}${tail === '' ? '' : `: ${tail}`}`
}

export function rootStatusProbeCommand(remotePort: number, timeoutMs: number): string {
  const seconds = Math.max(1, Math.ceil(timeoutMs / 1000))
  return [
    `if [ -n "$(command -v curl)" ]; then curl -s -o /dev/null -m ${seconds} -w '%{http_code}' http://127.0.0.1:${remotePort}/`,
    `elif [ -n "$(command -v wget)" ]; then wget -S -T ${seconds} -O /dev/null http://127.0.0.1:${remotePort}/ 2>&1 | { status=; while read -r protocol code rest; do case "$protocol" in HTTP/*) status=$code ;; esac; done; [ -n "$status" ] && printf '%s\\n' "$status"; }`,
    `else echo ${REMOTE_PROBE_NO_DOWNLOADER}; fi`,
  ].join('; ')
}
