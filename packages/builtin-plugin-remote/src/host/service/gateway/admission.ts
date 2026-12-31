import type { IncomingMessage, OutgoingHttpHeaders, ServerResponse } from 'node:http'
import type { RemoteAuthPolicy, RemoteSessionTicket, RemoteSourceClass } from '../../types/index'
import type { GatewayEntry, GatewayState } from './state'
import { Buffer } from 'node:buffer'
import { isSessionOrDeviceTokenPrefix, rateLimitAfterFailure, rateLimitBlockedMs, signDeviceSession, signSession, tokenMatches, verifyDeviceSession, verifySession } from '../../utils/auth'
import { decideSourceAccess, isAuthConfigured, rateLimitKeyOf } from '../../utils/source'
import { deniedHtml, forwardHeadersOf, isCrossSiteRequest, isNavigationRequest, isUpgradeOf, loginPageHtml, parseCookieHeader, parseFormField, tunnelClientIpOf } from '../gateway.utils'
import { AUTH_QUERY, BANNED_REASON, cookieHeaderOf, CROSS_SITE_REASON, DENIED_REASON, FORM_BODY_LIMIT, headerText, LOGIN_FIELD, MAX_AUTH_FAILURE_BUCKETS, SESSION_COOKIE, sourceOf, writeJson } from './state'

export type HttpAdmission
  = | { kind: 'handled' }
    | { kind: 'forward', source: RemoteSourceClass, session: string, mint: boolean }

export type UpgradeAdmission
  = | { kind: 'reject', status: number, message: string }
    | { kind: 'admit', source: RemoteSourceClass, session: string }

export function prepareForwardHeaders(entry: GatewayEntry, request: IncomingMessage, source: RemoteSourceClass, session: string, upgrade: boolean): OutgoingHttpHeaders {
  const inject = entry.kind !== 'outbound'
  return forwardHeadersOf(request.headers, {
    authority: entry.authority,
    upgrade,
    ...inject ? { source, session } : { source: 'public', session: 'outbound' },
    ...entry.kind === 'outbound' ? { identity: true } : {},
  })
}

export function prepareHttpForwardHeaders(entry: GatewayEntry, request: IncomingMessage, source: RemoteSourceClass, session: string): OutgoingHttpHeaders {
  return prepareForwardHeaders(entry, request, source, session, isUpgradeOf(request.headers))
}

export async function admitHttpRequest(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, response: ServerResponse): Promise<HttpAdmission> {
  const url = new URL(request.url ?? '/', 'http://gateway.invalid')
  const manifest = url.pathname === '/manifest.webmanifest' && (request.method === 'GET' || request.method === 'HEAD')
  if (isCrossSiteRequest(entry.kind, request.headers, entry.publicHost?.(), manifest)) {
    writeDenied(request, response, CROSS_SITE_REASON)
    state.emit(entry, 'source', `已拦下跨站来源请求：${request.method ?? 'GET'} ${request.url ?? '/'}`)
    return { kind: 'handled' }
  }
  const session = state.ensureSourceSession()
  const source = sourceOf(entry, request, session)
  if (manifest)
    return { kind: 'forward', source, session, mint: false }

  const policy = entry.auth?.()
  if (entry.kind !== 'outbound' && url.pathname === '/api/tauri/remote/access/session') {
    handleDeviceSessionEndpoint(state, request, response, policy)
    return { kind: 'handled' }
  }

  const decision = decideSourceAccess(source, policy)
  if (decision === 'deny') {
    writeDenied(request, response, DENIED_REASON)
    return { kind: 'handled' }
  }

  const pairing = url.pathname === '/' && url.searchParams.get('pair') === '1'
  if (entry.kind !== 'outbound' && isAuthConfigured(policy) && pairing && request.method === 'GET' && !url.searchParams.has(AUTH_QUERY)) {
    response.setHeader('set-cookie', `${SESSION_COOKIE}=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax`)
    writeAuthChallenge(request, response, undefined, 401, 0)
    return { kind: 'handled' }
  }

  const exchange = entry.kind !== 'outbound'
    && isAuthConfigured(policy)
    && (source !== 'loopback' || isSessionOrDeviceTokenPrefix(url.searchParams.get(AUTH_QUERY) ?? undefined) || pairing)
    && url.pathname === '/'
    && ((request.method === 'GET' && url.searchParams.has(AUTH_QUERY)) || isLoginSubmission(request))

  if (decision === 'authenticate' || exchange) {
    if (policy === undefined || !await admitAuthenticated(state, entry, request, response, source, policy))
      return { kind: 'handled' }
  }
  return { kind: 'forward', source, session, mint: true }
}

export function admitUpgradeRequest(state: GatewayState, entry: GatewayEntry, request: IncomingMessage): UpgradeAdmission {
  if (isCrossSiteRequest(entry.kind, request.headers, entry.publicHost?.())) {
    state.emit(entry, 'source', '已拦下跨站来源的 WebSocket 握手')
    return { kind: 'reject', status: 403, message: CROSS_SITE_REASON }
  }
  const session = state.ensureSourceSession()
  const source = sourceOf(entry, request, session)
  const policy = entry.auth?.()
  const decision = decideSourceAccess(source, policy)
  const admitted = decision === 'allow'
    || (decision === 'authenticate' && policy !== undefined && verifySession(parseCookieHeader(cookieHeaderOf(request.headers.cookie)).get(SESSION_COOKIE), policy.sessionSecret, state.now()))
  if (!admitted) {
    return {
      kind: 'reject',
      status: decision === 'deny' ? 403 : 401,
      message: decision === 'deny' ? DENIED_REASON : '需要认证后才能访问。',
    }
  }
  return { kind: 'admit', source, session }
}

function handleDeviceSessionEndpoint(state: GatewayState, request: IncomingMessage, response: ServerResponse, policy: RemoteAuthPolicy | undefined): void {
  if (request.method === 'DELETE') {
    response.writeHead(204, { 'set-cookie': `${SESSION_COOKIE}=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax`, 'cache-control': 'no-store' })
    response.end()
    return
  }
  if (request.method !== 'GET') {
    response.setHeader('allow', 'GET, DELETE')
    writeJson(response, 405, '该端点仅支持 GET 与 DELETE。', 0)
    return
  }
  const now = state.now()
  if (!isAuthConfigured(policy) || !verifySession(parseCookieHeader(cookieHeaderOf(request.headers.cookie)).get(SESSION_COOKIE), policy.sessionSecret, now)) {
    writeAuthChallenge(request, response, undefined, 401, 0)
    return
  }
  const ticket = signDeviceSession(policy.sessionSecret, now)
  const body = JSON.stringify({ token: ticket.value, expiresAt: ticket.expiresAt })
  response.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'content-length': String(Buffer.byteLength(body)), 'cache-control': 'no-store' })
  response.end(body)
}

async function admitAuthenticated(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, response: ServerResponse, source: RemoteSourceClass, policy: RemoteAuthPolicy): Promise<boolean> {
  const now = state.now()
  const bucket = rateLimitKeyOf(source, request.socket.remoteAddress, tunnelClientIpOf(request.headers))
  const url = new URL(request.url ?? '/', 'http://gateway.invalid')
  const provided = request.method === 'GET' && url.pathname === '/' ? url.searchParams.get(AUTH_QUERY) ?? undefined : undefined
  const pairing = url.pathname === '/' && url.searchParams.get('pair') === '1'
  const authenticated = !pairing && verifySession(parseCookieHeader(cookieHeaderOf(request.headers.cookie)).get(SESSION_COOKIE), policy.sessionSecret, now)

  if (verifyDeviceSession(provided, policy.sessionSecret, now) || (authenticated && isSessionOrDeviceTokenPrefix(provided))) {
    state.authFailures.delete(bucket)
    writeSessionRedirect(response, policy, url.pathname, now, entry.kind === 'tunnel')
    return false
  }
  if (authenticated)
    return true

  const banned = rateLimitBlockedMs(state.authFailures.get(bucket), now)
  if (banned > 0) {
    writeAuthChallenge(request, response, BANNED_REASON, 429, banned)
    return false
  }
  if (request.method === 'GET' && url.pathname === '/' && url.searchParams.has(AUTH_QUERY)) {
    if (tokenMatches(provided, policy.linkToken) || (provided !== undefined && (policy.consumePairingCode?.(provided) ?? tokenMatches(provided, policy.pairingCode ?? null)))) {
      state.authFailures.delete(bucket)
      writeSessionRedirect(response, policy, url.pathname, now, entry.kind === 'tunnel')
      return false
    }
    failAuth(state, bucket, now, request, response, '链接已失效，请输入新的配对码。')
    return false
  }
  if (isLoginSubmission(request)) {
    const submitted = parseFormField(await readFormBody(request), LOGIN_FIELD)
    const latest = entry.auth?.()
    const completedAt = state.now()
    if (submitted !== undefined && isAuthConfigured(latest) && (tokenMatches(submitted, latest.linkToken) || (latest.consumePairingCode?.(submitted) ?? tokenMatches(submitted, latest.pairingCode ?? null)))) {
      state.authFailures.delete(bucket)
      writeSessionRedirect(response, latest, pairing ? '/' : `${url.pathname}${url.search}`, completedAt, entry.kind === 'tunnel')
      return false
    }
    failAuth(state, bucket, completedAt, request, response, '配对码不正确或已失效。')
    return false
  }
  writeAuthChallenge(request, response, undefined, 401, 0)
  return false
}

function isLoginSubmission(request: IncomingMessage): boolean {
  if (request.method !== 'POST' || !isNavigationRequest(request.headers))
    return false
  return headerText(request.headers['content-type'])?.toLowerCase().startsWith('application/x-www-form-urlencoded') === true
}

function pruneAuthFailures(state: GatewayState, now: number): void {
  if (state.authFailures.size < MAX_AUTH_FAILURE_BUCKETS)
    return
  for (const [key, entry] of state.authFailures) {
    if (rateLimitBlockedMs(entry, now) === 0 && entry.bannedUntil > 0)
      state.authFailures.delete(key)
  }
  while (state.authFailures.size >= MAX_AUTH_FAILURE_BUCKETS) {
    const oldest = state.authFailures.keys().next().value
    if (oldest === undefined)
      break
    state.authFailures.delete(oldest)
  }
}

function failAuth(state: GatewayState, bucket: string, now: number, request: IncomingMessage, response: ServerResponse, reason: string): void {
  pruneAuthFailures(state, now)
  const record = rateLimitAfterFailure(state.authFailures.get(bucket), now)
  state.authFailures.delete(bucket)
  state.authFailures.set(bucket, record)
  const remaining = rateLimitBlockedMs(record, now)
  writeAuthChallenge(
    request,
    response,
    remaining > 0 ? `${BANNED_REASON}（剩余 ${Math.ceil(remaining / 1000)} 秒）` : reason,
    remaining > 0 ? 429 : 401,
    remaining,
  )
}

function writeAuthChallenge(request: IncomingMessage, response: ServerResponse, message: string | undefined, status: number, retryAfterMs: number): void {
  const text = message ?? '需要认证后才能访问。'
  if (!isNavigationRequest(request.headers)) {
    writeJson(response, status, text, retryAfterMs)
    return
  }
  const html = loginPageHtml(message)
  response.writeHead(status, {
    'content-type': 'text/html; charset=utf-8',
    'content-length': String(Buffer.byteLength(html)),
    'cache-control': 'no-store',
    'referrer-policy': 'same-origin',
    ...retryAfterMs > 0 ? { 'retry-after': String(Math.ceil(retryAfterMs / 1000)) } : {},
  })
  response.end(html)
}

function writeSessionRedirect(response: ServerResponse, policy: RemoteAuthPolicy, target: string, now: number, secure = false): void {
  const ticket = signSession(policy.sessionSecret, now)
  response.writeHead(302, {
    'location': target,
    'set-cookie': sessionCookieOf(ticket, now, secure),
    'cache-control': 'no-store',
    'referrer-policy': 'no-referrer',
  })
  response.end()
}

function sessionCookieOf(ticket: RemoteSessionTicket, now: number, secure = false): string {
  const maxAge = Math.max(0, Math.floor((ticket.expiresAt - now) / 1000))
  return `${SESSION_COOKIE}=${ticket.value}; Max-Age=${maxAge}; Path=/; HttpOnly; SameSite=Lax${secure ? '; Secure' : ''}`
}

function writeDenied(request: IncomingMessage, response: ServerResponse, reason: string): void {
  if (!isNavigationRequest(request.headers)) {
    writeJson(response, 403, reason, 0)
    return
  }
  const html = deniedHtml(reason)
  response.writeHead(403, {
    'content-type': 'text/html; charset=utf-8',
    'content-length': String(Buffer.byteLength(html)),
    'cache-control': 'no-store',
  })
  response.end(html)
}

async function readFormBody(request: IncomingMessage): Promise<string> {
  const chunks: Buffer[] = []
  let total = 0
  for await (const chunk of request) {
    const buffer = Buffer.isBuffer(chunk) ? chunk : Buffer.from(String(chunk))
    total += buffer.length
    if (total > FORM_BODY_LIMIT)
      return ''
    chunks.push(buffer)
  }
  return Buffer.concat(chunks).toString('utf8')
}
