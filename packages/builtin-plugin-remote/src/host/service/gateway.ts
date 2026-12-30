import type { IncomingMessage, Server, ServerResponse } from 'node:http'
import type { RemoteAuthPolicy, RemoteGatewayEntryStatus, RemoteGatewayEvent, RemoteGatewayStartOptions, RemoteSessionTicket, RemoteSourceClass } from '../types/index'
import type { GatewayEntry } from './gateway.context'
import { Buffer } from 'node:buffer'
import { createServer } from 'node:http'
import { defineService } from 'dsh-tauri'
import { messageOf } from '../../shared/error'
import { ensureSourceSession } from '../config/runtime'
import { isSessionOrDeviceTokenPrefix, rateLimitAfterFailure, rateLimitBlockedMs, signDeviceSession, signSession, tokenMatches, verifyDeviceSession, verifySession } from '../utils/auth'
import { decideSourceAccess, isAuthConfigured, rateLimitKeyOf } from '../utils/source'
import { AUTH_QUERY, authFailures, BANNED_REASON, codeOf, cookieHeaderOf, CROSS_SITE_REASON, DENIED_REASON, emit, entries, FORM_BODY_LIMIT, headerText, LOGIN_FIELD, LOOPBACK, MAX_AUTH_FAILURE_BUCKETS, mintedCookies, mintedInFlight, PORT_FALLBACK_LIMIT, PORTS_EXHAUSTED_CODE, SESSION_COOKIE, sourceOf, subscribers, usedPorts, writeGatewayError, writeJson } from './gateway.context'
import { forward } from './gateway.forward'
import { handleUpgrade } from './gateway.upgrade'
import { authorityFor, deniedHtml, entryUrlOf, isCrossSiteRequest, isNavigationRequest, loginPageHtml, parseCookieHeader, parseFormField, tunnelClientIpOf } from './gateway.utils'

export const gateway = defineService({
  async start(options: RemoteGatewayStartOptions): Promise<RemoteGatewayEntryStatus> {
    return await startEntry(options)
  },

  async stop(id: string): Promise<void> {
    await stopEntry(id)
  },

  revoke(): void {
    for (const entry of entries.values()) {
      if (entry.kind === 'outbound')
        continue
      for (const socket of entry.sockets)
        socket.destroy()
      for (const request of entry.requests)
        request.destroy()
      for (const socket of entry.upstreamSockets)
        socket.destroy()
    }
  },

  status(id: string): RemoteGatewayEntryStatus | undefined {
    const entry = entries.get(id)
    return entry === undefined ? undefined : entryStatus(entry)
  },

  list(): RemoteGatewayEntryStatus[] {
    return [...entries.values()].map(entryStatus)
  },

  subscribe(listener: (event: RemoteGatewayEvent) => void): () => void {
    subscribers.add(listener)
    return () => {
      subscribers.delete(listener)
    }
  },

  async dispose(): Promise<void> {
    for (const id of [...entries.keys()])
      await stopEntry(id)
    entries.clear()
    usedPorts.clear()
    mintedCookies.clear()
    mintedInFlight.clear()
    authFailures.clear()
    subscribers.clear()
  },
})

// --- internal ---
async function startEntry(options: RemoteGatewayStartOptions): Promise<RemoteGatewayEntryStatus> {
  await stopEntry(options.id)
  const upstream = new URL(options.upstream)
  if (upstream.protocol !== 'http:')
    throw new TypeError(`网关上游必须是 http URL：${options.upstream}`)
  const host = options.kind === 'inbound' ? options.host ?? LOOPBACK : LOOPBACK
  const entry: GatewayEntry = {
    id: options.id,
    kind: options.kind,
    upstream,
    authority: authorityFor(options.kind, upstream, options.port),
    host,
    port: 0,
    listening: false,
    connections: 0,
    server: undefined,
    sockets: new Set(),
    upstreamSockets: new Set(),
    requests: new Set(),
    tokenProvider: options.tokenProvider,
    auth: options.auth,
    publicHost: options.publicHost,
  }
  entries.set(entry.id, entry)
  try {
    const binding = await bindEntry(entry, options.port)
    entry.server = binding.server
    entry.port = binding.port
    entry.listening = true
    usedPorts.add(binding.port)
  }
  catch (error) {
    entries.delete(entry.id)
    entry.listening = false
    entry.port = 0
    throw error
  }
  if (options.port !== 0 && entry.port !== options.port)
    emit(entry, 'port', `首选端口 ${options.port} 不可用，已回落到 ${entry.port}`)
  emit(entry, 'listening', `网关入口已监听 ${entryUrlOf(entry.host, entry.port)}，上游 ${options.upstream}`)
  return entryStatus(entry)
}

async function stopEntry(id: string): Promise<void> {
  const entry = entries.get(id)
  if (entry === undefined)
    return
  const wasListening = entry.listening
  const stoppedPort = entry.port
  const stoppedAuthority = entry.authority
  entry.listening = false
  entry.connections = 0
  if (stoppedPort !== 0)
    usedPorts.delete(stoppedPort)
  mintedCookies.delete(stoppedAuthority)
  mintedInFlight.delete(stoppedAuthority)
  entry.port = 0
  for (const request of entry.requests)
    request.destroy()
  entry.requests.clear()
  for (const socket of entry.upstreamSockets)
    socket.destroy()
  entry.upstreamSockets.clear()
  const server = entry.server
  entry.server = undefined
  if (server !== undefined) {
    const closed = new Promise<void>((resolve) => {
      server.close(() => resolve())
    })
    for (const socket of [...entry.sockets])
      socket.destroy()
    await closed
  }
  entry.sockets.clear()
  if (wasListening)
    emit(entry, 'stopped', `网关入口已停止 ${entryUrlOf(entry.host, stoppedPort)}`)
}

function entryStatus(entry: GatewayEntry): RemoteGatewayEntryStatus {
  return {
    id: entry.id,
    kind: entry.kind,
    state: entry.listening ? 'listening' : 'stopped',
    host: entry.host,
    port: entry.port,
    url: entry.listening ? entryUrlOf(entry.host, entry.port) : '',
    upstream: entry.upstream.origin,
    connections: entry.connections,
  }
}

async function bindEntry(entry: GatewayEntry, preferred: number): Promise<{ server: Server, port: number }> {
  let lastError: unknown
  for (let offset = 0; offset <= PORT_FALLBACK_LIMIT; offset++) {
    const candidate = preferred + offset
    if (candidate > 65535 || usedPorts.has(candidate))
      continue
    entry.port = candidate
    entry.authority = authorityFor(entry.kind, entry.upstream, candidate)
    try {
      const server = await listenAt(entry, candidate)
      const address = server.address()
      const bound = typeof address === 'object' && address !== null ? address.port : candidate
      entry.port = bound
      entry.authority = authorityFor(entry.kind, entry.upstream, bound)
      return { server, port: bound }
    }
    catch (error) {
      lastError = error
      if (codeOf(error) !== 'EADDRINUSE')
        throw error
    }
  }
  const error = new Error(`网关端口全部占用：已尝试 ${preferred}-${Math.min(preferred + PORT_FALLBACK_LIMIT, 65535)}${lastError === undefined ? '' : `（${messageOf(lastError)}）`}`) as NodeJS.ErrnoException
  error.code = PORTS_EXHAUSTED_CODE
  throw error
}

function listenAt(entry: GatewayEntry, port: number): Promise<Server> {
  return new Promise((resolve, reject) => {
    const server = createServer((request, response) => {
      void handleRequest(entry, request, response)
    })
    server.on('upgrade', (request, socket, head) => {
      void handleUpgrade(entry, request, socket, head)
    })
    server.on('connection', (socket) => {
      entry.sockets.add(socket)
      entry.connections += 1
      socket.on('error', () => socket.destroy())
      socket.on('close', () => {
        entry.sockets.delete(socket)
        entry.connections = Math.max(0, entry.connections - 1)
      })
    })
    const onError = (error: Error) => {
      reject(error)
    }
    server.once('error', onError)
    server.listen(port, entry.host, () => {
      server.off('error', onError)
      server.on('error', (error) => {
        emit(entry, 'upstream', `网关入口监听错误：${messageOf(error)}`)
      })
      resolve(server)
    })
  })
}

function handleRequest(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse): Promise<void> {
  return dispatchRequest(entry, request, response).catch((error) => {
    writeGatewayError(entry, response, 500, `网关请求处理失败：${messageOf(error)}`)
  })
}

async function dispatchRequest(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse): Promise<void> {
  const url = new URL(request.url ?? '/', 'http://gateway.invalid')
  const manifest = url.pathname === '/manifest.webmanifest' && (request.method === 'GET' || request.method === 'HEAD')
  if (isCrossSiteRequest(entry.kind, request.headers, entry.publicHost?.(), manifest)) {
    writeDenied(request, response, CROSS_SITE_REASON)
    emit(entry, 'source', `已拦下跨站来源请求：${request.method ?? 'GET'} ${request.url ?? '/'}`)
    return
  }
  const session = ensureSourceSession()
  const source = sourceOf(entry, request, session)
  if (manifest) {
    await forward(entry, request, response, source, session, false)
    return
  }
  const policy = entry.auth?.()
  if (entry.kind !== 'outbound' && url.pathname === '/api/tauri/remote/access/session') {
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
    const now = Date.now()
    if (!isAuthConfigured(policy) || !verifySession(parseCookieHeader(cookieHeaderOf(request.headers.cookie)).get(SESSION_COOKIE), policy.sessionSecret, now)) {
      writeAuthChallenge(request, response, undefined, 401, 0)
      return
    }
    const ticket = signDeviceSession(policy.sessionSecret, now)
    const body = JSON.stringify({ token: ticket.value, expiresAt: ticket.expiresAt })
    response.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'content-length': String(Buffer.byteLength(body)), 'cache-control': 'no-store' })
    response.end(body)
    return
  }
  const decision = decideSourceAccess(source, policy)
  if (decision === 'deny') {
    writeDenied(request, response, DENIED_REASON)
    return
  }
  const pairing = url.pathname === '/' && url.searchParams.get('pair') === '1'
  if (entry.kind !== 'outbound' && isAuthConfigured(policy) && pairing && request.method === 'GET' && !url.searchParams.has(AUTH_QUERY)) {
    response.setHeader('set-cookie', `${SESSION_COOKIE}=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax`)
    writeAuthChallenge(request, response, undefined, 401, 0)
    return
  }
  const exchange = entry.kind !== 'outbound' && isAuthConfigured(policy) && (source !== 'loopback' || isSessionOrDeviceTokenPrefix(url.searchParams.get(AUTH_QUERY) ?? undefined) || pairing) && url.pathname === '/' && ((request.method === 'GET' && url.searchParams.has(AUTH_QUERY)) || isLoginSubmission(request))
  if (decision === 'authenticate' || exchange) {
    if (policy === undefined || !await admitAuthenticated(entry, request, response, source, policy))
      return
  }
  await forward(entry, request, response, source, session)
}

async function admitAuthenticated(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse, source: RemoteSourceClass, policy: RemoteAuthPolicy): Promise<boolean> {
  const now = Date.now()
  const bucket = rateLimitKeyOf(source, request.socket.remoteAddress, tunnelClientIpOf(request.headers))
  const url = new URL(request.url ?? '/', 'http://gateway.invalid')
  const provided = request.method === 'GET' && url.pathname === '/' ? url.searchParams.get(AUTH_QUERY) ?? undefined : undefined
  const pairing = url.pathname === '/' && url.searchParams.get('pair') === '1'
  const authenticated = !pairing && verifySession(parseCookieHeader(cookieHeaderOf(request.headers.cookie)).get(SESSION_COOKIE), policy.sessionSecret, now)
  if (verifyDeviceSession(provided, policy.sessionSecret, now) || (authenticated && isSessionOrDeviceTokenPrefix(provided))) {
    authFailures.delete(bucket)
    writeSessionRedirect(response, policy, url.pathname, now, entry.kind === 'tunnel')
    return false
  }
  if (authenticated)
    return true
  const banned = rateLimitBlockedMs(authFailures.get(bucket), now)
  if (banned > 0) {
    writeAuthChallenge(request, response, BANNED_REASON, 429, banned)
    return false
  }
  if (request.method === 'GET' && url.pathname === '/' && url.searchParams.has(AUTH_QUERY)) {
    if (tokenMatches(provided, policy.linkToken) || (provided !== undefined && (policy.consumePairingCode?.(provided) ?? tokenMatches(provided, policy.pairingCode ?? null)))) {
      authFailures.delete(bucket)
      writeSessionRedirect(response, policy, url.pathname, now, entry.kind === 'tunnel')
      return false
    }
    failAuth(bucket, now, request, response, '链接已失效，请输入新的配对码。')
    return false
  }
  if (isLoginSubmission(request)) {
    const submitted = parseFormField(await readFormBody(request), LOGIN_FIELD)
    const latest = entry.auth?.()
    const completedAt = Date.now()
    if (submitted !== undefined && isAuthConfigured(latest) && (tokenMatches(submitted, latest.linkToken) || (latest.consumePairingCode?.(submitted) ?? tokenMatches(submitted, latest.pairingCode ?? null)))) {
      authFailures.delete(bucket)
      writeSessionRedirect(response, latest, pairing ? '/' : `${url.pathname}${url.search}`, completedAt, entry.kind === 'tunnel')
      return false
    }
    failAuth(bucket, completedAt, request, response, '配对码不正确或已失效。')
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

function pruneAuthFailures(now: number): void {
  if (authFailures.size < MAX_AUTH_FAILURE_BUCKETS)
    return
  for (const [key, entry] of authFailures) {
    if (rateLimitBlockedMs(entry, now) === 0 && entry.bannedUntil > 0)
      authFailures.delete(key)
  }
  while (authFailures.size >= MAX_AUTH_FAILURE_BUCKETS) {
    const oldest = authFailures.keys().next().value
    if (oldest === undefined)
      break
    authFailures.delete(oldest)
  }
}

function failAuth(bucket: string, now: number, request: IncomingMessage, response: ServerResponse, reason: string): void {
  pruneAuthFailures(now)
  const record = rateLimitAfterFailure(authFailures.get(bucket), now)
  authFailures.delete(bucket)
  authFailures.set(bucket, record)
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
