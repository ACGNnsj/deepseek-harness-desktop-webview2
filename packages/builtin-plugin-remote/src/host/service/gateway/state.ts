import type { ClientRequest, IncomingMessage, OutgoingHttpHeaders, Server, ServerResponse } from 'node:http'
import type { Duplex } from 'node:stream'
import type { RemoteAuthFailureRecord, RemoteAuthPolicy, RemoteGatewayEntryKind, RemoteGatewayEvent, RemoteGatewayEventKind, RemoteGatewayTokenProvider, RemoteSourceClass } from '../../types/index'
import type { CookieMinter } from './mint'
import { Buffer } from 'node:buffer'
import { ensureSourceSession as defaultEnsureSourceSession } from '../../config/runtime'
import { classifySource } from '../../utils/source'
import { createCookieMinter } from './mint'

export const LOOPBACK = '127.0.0.1'

export const PORT_FALLBACK_LIMIT = 20

export const PORTS_EXHAUSTED_CODE = 'ERR_GATEWAY_PORTS_EXHAUSTED'

export const COMPRESS_MIN_BYTES = 1024

export const SESSION_COOKIE = 'dsh_remote_session'

export const AUTH_QUERY = 'auth'

export const LOGIN_FIELD = 'code'

export const FORM_BODY_LIMIT = 4096

export const DEFAULT_SHORT_TIMEOUT_MS = 30_000

export const DEFAULT_LONG_TIMEOUT_MS = 300_000

export const DEFAULT_MINT_TIMEOUT_MS = 10_000

export const DEFAULT_TOKEN_TIMEOUT_MS = 10_000

export const MAX_AUTH_FAILURE_BUCKETS = 10_000

export const DENIED_REASON = '尚未启用配对认证，公网与隧道来源一律拒绝。请在本机回环来源的「远程 → 访问入口」中启用认证并获取配对码。'

export const CROSS_SITE_REASON = '跨站来源的请求被拒绝：请用访问链接里的同一域名打开页面后重试；若你是在别的站点里嵌入访问地址，改成本机回环来源或带 ?auth= 的链接。'

export const BANNED_REASON = '认证失败次数过多，请稍后重试。'

export const UPSTREAM_ABORT_REASON = '上游响应在传输中途中断。'

export interface GatewayDeps {
  now?: () => number
  ensureSourceSession?: () => string
  shortTimeoutMs?: number
  longTimeoutMs?: number
  mintTimeoutMs?: number
  tokenTimeoutMs?: number
}

export interface GatewayTimeouts {
  shortMs: number
  longMs: number
  mintMs: number
  tokenMs: number
}

export interface GatewayEntry {
  id: string
  kind: RemoteGatewayEntryKind
  upstream: URL
  authority: string
  host: string
  port: number
  listening: boolean
  connections: number
  server: Server | undefined
  sockets: Set<Duplex>
  upstreamSockets: Set<Duplex>
  requests: Set<ClientRequest>
  tokenProvider: RemoteGatewayTokenProvider | undefined
  auth: (() => RemoteAuthPolicy) | undefined
  publicHost: (() => string | undefined) | undefined
}

export interface ForwardAttempt {
  /** 本次请求携带的 DSH 原生 cookie；为 undefined 时 401 只透传，不重铸。 */
  cookie: string | undefined
  retryable: boolean
}

export interface GatewayState {
  readonly entries: Map<string, GatewayEntry>
  readonly usedPorts: Set<number>
  readonly authFailures: Map<string, RemoteAuthFailureRecord>
  readonly subscribers: Set<(event: RemoteGatewayEvent) => void>
  readonly timeouts: GatewayTimeouts
  readonly minter: CookieMinter
  now: () => number
  ensureSourceSession: () => string
  emit: (entry: { id: string }, kind: RemoteGatewayEventKind, line: string) => void
  clear: () => void
}

export function createGatewayState(deps: GatewayDeps = {}): GatewayState {
  const entries = new Map<string, GatewayEntry>()
  const usedPorts = new Set<number>()
  const authFailures = new Map<string, RemoteAuthFailureRecord>()
  const subscribers = new Set<(event: RemoteGatewayEvent) => void>()
  let eventSeq = 0

  const timeouts: GatewayTimeouts = {
    shortMs: deps.shortTimeoutMs ?? DEFAULT_SHORT_TIMEOUT_MS,
    longMs: deps.longTimeoutMs ?? DEFAULT_LONG_TIMEOUT_MS,
    mintMs: deps.mintTimeoutMs ?? DEFAULT_MINT_TIMEOUT_MS,
    tokenMs: deps.tokenTimeoutMs ?? DEFAULT_TOKEN_TIMEOUT_MS,
  }

  const now = deps.now ?? (() => Date.now())
  const ensureSourceSession = deps.ensureSourceSession ?? defaultEnsureSourceSession

  const emit = (entry: { id: string }, kind: RemoteGatewayEventKind, line: string): void => {
    eventSeq += 1
    const event: RemoteGatewayEvent = {
      seq: eventSeq,
      ts: new Date(now()).toISOString(),
      id: entry.id,
      kind,
      line,
    }
    for (const listener of [...subscribers]) {
      try {
        listener(event)
      }
      catch {
        continue
      }
    }
  }

  const minter = createCookieMinter({ emit, mintTimeoutMs: timeouts.mintMs, tokenTimeoutMs: timeouts.tokenMs })

  return {
    entries,
    usedPorts,
    authFailures,
    subscribers,
    timeouts,
    minter,
    now,
    ensureSourceSession,
    emit,
    clear(): void {
      entries.clear()
      usedPorts.clear()
      minter.clear()
      authFailures.clear()
      subscribers.clear()
    },
  }
}

/** 隧道入口的物理对端恒为回环，来源分类恒为 tunnel：不得采信任何请求头，否则 §7.2 门禁可被自报头绕过（S2 §7.1、§9）。 */
export function sourceOf(entry: GatewayEntry, request: IncomingMessage, session: string): RemoteSourceClass {
  return entry.kind === 'tunnel' ? 'tunnel' : classifySource(request.headers, request.socket.remoteAddress, session)
}

export function writeJson(response: ServerResponse, status: number, message: string, retryAfterMs: number): void {
  const body = JSON.stringify({ error: message })
  response.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': String(Buffer.byteLength(body)),
    'cache-control': 'no-store',
    ...retryAfterMs > 0 ? { 'retry-after': String(Math.ceil(retryAfterMs / 1000)) } : {},
  })
  response.end(body)
}

export function writeGatewayError(state: GatewayState, entry: GatewayEntry, response: ServerResponse, status: number, reason: string): void {
  state.emit(entry, 'upstream', reason)
  if (response.headersSent) {
    response.destroy()
    return
  }
  writeJson(response, status, reason, 0)
}

export function appendVary(headers: OutgoingHttpHeaders): void {
  const existing = headers.vary
  const value = Array.isArray(existing) ? existing.join(', ') : typeof existing === 'string' ? existing : ''
  const tokens = value.toLowerCase().split(',').map(token => token.trim())
  if (!tokens.includes('accept-encoding'))
    headers.vary = value === '' ? 'accept-encoding' : `${value}, accept-encoding`
}

export function cookieHeaderOf(value: number | string | string[] | undefined): string | undefined {
  if (Array.isArray(value))
    return value.join('; ')
  return value === undefined ? undefined : String(value)
}

export function headerText(value: number | string | string[] | undefined): string | undefined {
  if (Array.isArray(value))
    return value[0]
  return value === undefined ? undefined : String(value)
}

export function contentLengthOf(value: number | string | string[] | undefined): number | undefined {
  const text = headerText(value)
  if (text === undefined)
    return undefined
  const parsed = Number(text)
  return Number.isInteger(parsed) && parsed >= 0 ? parsed : undefined
}

export function isWriteClass(method: string | undefined): boolean {
  return method !== undefined && method !== 'GET' && method !== 'HEAD' && method !== 'OPTIONS'
}

export function timeoutReasonOf(entry: GatewayEntry): string {
  return `上游超时：${entry.upstream.origin}`
}

export function codeOf(error: unknown): string | undefined {
  if (typeof error !== 'object' || error === null)
    return undefined
  const code = (error as { code?: unknown }).code
  return typeof code === 'string' ? code : undefined
}
