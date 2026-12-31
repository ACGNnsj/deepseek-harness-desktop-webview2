import type { IncomingMessage, Server, ServerResponse } from 'node:http'
import type { Duplex } from 'node:stream'
import type { RemoteAuthPolicy, RemoteGatewayEvent } from '../types/index'
import type { RemoteGateway } from './gateway/factory'
import { Buffer } from 'node:buffer'
import { createServer, request as httpRequest } from 'node:http'
import { gunzipSync } from 'node:zlib'
import { afterEach, describe, expect, it, vi } from 'vitest'

vi.mock('./gateway.auth', () => ({ gatewayAuthHtml: async () => '<!doctype html><html><body>__MESSAGE__</body></html>' }))

const { createGateway } = await import('./gateway/factory')

interface TestUpstream {
  server: Server
  origin: string
  close: () => Promise<void>
}

interface HttpResult {
  status: number
  headers: Record<string, string | string[] | undefined>
  body: Buffer
}

const cleanups: Array<() => Promise<void>> = []

afterEach(async () => {
  while (cleanups.length > 0) {
    const fn = cleanups.pop()
    if (fn !== undefined)
      await fn()
  }
})

async function startUpstream(
  onRequest: (req: IncomingMessage, res: ServerResponse) => void,
  onUpgrade?: (req: IncomingMessage, socket: Duplex, head: Buffer) => void,
): Promise<TestUpstream> {
  const server = createServer(onRequest)
  if (onUpgrade !== undefined)
    server.on('upgrade', onUpgrade)
  await new Promise<void>((resolve) => {
    server.listen(0, '127.0.0.1', () => resolve())
  })
  const address = server.address()
  const port = typeof address === 'object' && address !== null ? address.port : 0
  const close = async (): Promise<void> => {
    await new Promise<void>((resolve) => {
      server.close(() => resolve())
    })
  }
  cleanups.push(close)
  return { server, origin: `http://127.0.0.1:${port}`, close }
}

function makeGateway(nowRef = { value: 1_700_000_000_000 }): RemoteGateway {
  const gw = createGateway({
    now: () => nowRef.value,
    ensureSourceSession: () => 'test-source-session',
    shortTimeoutMs: 5_000,
    mintTimeoutMs: 2_000,
    tokenTimeoutMs: 2_000,
  })
  cleanups.push(() => gw.dispose())
  return gw
}

function sendHttp(
  port: number,
  path: string,
  options: { method?: string, headers?: Record<string, string>, body?: string } = {},
): Promise<HttpResult> {
  return new Promise((resolve, reject) => {
    const req = httpRequest({
      host: '127.0.0.1',
      port,
      path,
      method: options.method ?? 'GET',
      headers: { 'sec-fetch-site': 'same-origin', ...options.headers },
      agent: false,
    }, (res) => {
      const chunks: Buffer[] = []
      res.on('data', (chunk: Buffer) => chunks.push(chunk))
      res.on('end', () => {
        resolve({
          status: res.statusCode ?? 0,
          headers: res.headers,
          body: Buffer.concat(chunks),
        })
      })
    })
    req.on('error', reject)
    if (options.body !== undefined)
      req.write(options.body)
    req.end()
  })
}

function extractSessionCookie(setCookie: string | string[] | undefined): string {
  const raw = Array.isArray(setCookie) ? setCookie[0] : setCookie
  expect(raw).toBeDefined()
  return (raw ?? '').split(';')[0] ?? ''
}

function authPolicy(overrides: Partial<RemoteAuthPolicy> = {}): RemoteAuthPolicy {
  return {
    enabled: true,
    scope: 'all',
    linkToken: 'test-link-fixture-value',
    pairingCode: '123456',
    sessionSecret: 'a'.repeat(64),
    ...overrides,
  }
}

describe('remote gateway', () => {
  it('manages entry lifecycle, port fallback, events, and isolated instances', async () => {
    const upstream = await startUpstream((_req, res) => {
      res.writeHead(200, { 'content-type': 'text/plain' })
      res.end('ok')
    })
    const gw1 = makeGateway()
    const gw2 = makeGateway()
    const events: RemoteGatewayEvent[] = []
    const unsubscribe = gw1.subscribe(event => events.push(event))

    const first = await gw1.start({ id: 'entry-a', kind: 'inbound', port: 0, upstream: upstream.origin })
    expect(first.state).toBe('listening')
    expect(first.port).toBeGreaterThan(0)
    expect(gw1.status('entry-a')?.port).toBe(first.port)
    expect(gw2.status('entry-a')).toBeUndefined()

    // Starting a second entry requesting the occupied port falls back cleanly
    const second = await gw1.start({ id: 'entry-b', kind: 'outbound', port: first.port, upstream: upstream.origin })
    expect(second.port).not.toBe(first.port)
    expect(gw1.list()).toHaveLength(2)
    expect(events.some(e => e.id === 'entry-b' && e.kind === 'port')).toBe(true)

    await gw1.stop('entry-a')
    expect(gw1.status('entry-a')?.state).toBe('stopped')
    expect(events.some(e => e.id === 'entry-a' && e.kind === 'stopped')).toBe(true)

    unsubscribe()
    await gw1.dispose()
    expect(gw1.list()).toHaveLength(0)
  })

  it('blocks cross-site requests and unauthenticated tunnel traffic', async () => {
    const upstream = await startUpstream((_req, res) => {
      res.writeHead(200)
      res.end('ok')
    })
    const gw = makeGateway()
    const events: RemoteGatewayEvent[] = []
    gw.subscribe(event => events.push(event))

    const entry = await gw.start({
      id: 'tunnel-denied',
      kind: 'tunnel',
      port: 0,
      upstream: upstream.origin,
      publicHost: () => 'remote.example.com',
      auth: () => ({ enabled: false, scope: 'all', linkToken: null, sessionSecret: 's'.repeat(64) }),
    })

    const crossSite = await sendHttp(entry.port, '/api/ping', {
      headers: { 'sec-fetch-site': 'cross-site', 'origin': 'https://evil.example' },
    })
    expect(crossSite.status).toBe(403)
    expect(events.some(e => e.kind === 'source')).toBe(true)

    const unauth = await sendHttp(entry.port, '/api/ping', {
      headers: { host: 'remote.example.com' },
    })
    expect(unauth.status).toBe(403)
  })

  it('authenticates via link token, enforces rate limiting, and exchanges Device Session tokens', async () => {
    const upstream = await startUpstream((_req, res) => {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ ok: true }))
    })
    const clock = { value: 1_700_000_000_000 }
    const gw = makeGateway(clock)
    const policy = authPolicy()

    const entry = await gw.start({
      id: 'tunnel-auth',
      kind: 'tunnel',
      port: 0,
      upstream: upstream.origin,
      auth: () => policy,
    })

    // Unauthenticated API call returns 401
    const denied = await sendHttp(entry.port, '/api/data')
    expect(denied.status).toBe(401)

    // Repeated wrong tokens trigger 429 rate limit
    let rateLimited = false
    for (let i = 0; i < 8; i++) {
      const attempt = await sendHttp(entry.port, '/?auth=wrong-token')
      if (attempt.status === 429) {
        rateLimited = true
        break
      }
      expect(attempt.status).toBe(401)
    }
    expect(rateLimited).toBe(true)

    // Advance clock past rate-limit window, then exchange linkToken for session cookie
    clock.value += 3_600_000
    const login = await sendHttp(entry.port, `/?auth=${policy.linkToken}`)
    expect(login.status).toBe(302)
    const sessionCookie = extractSessionCookie(login.headers['set-cookie'])
    expect(sessionCookie).toContain('dsh_remote_session=')

    // Authenticated request reaches upstream
    const ok = await sendHttp(entry.port, '/api/data', { headers: { cookie: sessionCookie } })
    expect(ok.status).toBe(200)

    // Issue Device Session token and exchange it for a fresh browser session
    const deviceRes = await sendHttp(entry.port, '/api/tauri/remote/access/session', {
      headers: { cookie: sessionCookie },
    })
    expect(deviceRes.status).toBe(200)
    const { token } = JSON.parse(deviceRes.body.toString('utf8')) as { token: string }
    expect(token.startsWith('d1.')).toBe(true)

    const exchanged = await sendHttp(entry.port, `/?auth=${encodeURIComponent(token)}`)
    expect(exchanged.status).toBe(302)
    expect(extractSessionCookie(exchanged.headers['set-cookie'])).toContain('dsh_remote_session=')

    // DELETE clears session cookie
    const logout = await sendHttp(entry.port, '/api/tauri/remote/access/session', { method: 'DELETE' })
    expect(logout.status).toBe(204)
    expect(String(logout.headers['set-cookie'])).toContain('Max-Age=0')
  })

  it('compresses large non-loopback responses and deduplicates concurrent 401 cookie remints', async () => {
    let validCookie = 'dsh_sid=v1'
    let mintCalls = 0
    const largePayload = 'x'.repeat(2048)

    const upstream = await startUpstream((req, res) => {
      if (req.url === '/mint') {
        mintCalls += 1
        const issued = mintCalls === 1 ? 'dsh_sid=v1' : 'dsh_sid=v2'
        validCookie = issued
        setTimeout(() => {
          res.writeHead(200, { 'set-cookie': `${issued}; Path=/; HttpOnly` })
          res.end('minted')
        }, 30)
        return
      }
      if (!(req.headers.cookie ?? '').includes(validCookie)) {
        res.writeHead(401, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ error: 'expired' }))
        return
      }
      res.writeHead(200, { 'content-type': 'text/plain; charset=utf-8' })
      res.end(largePayload)
    })

    const gw = makeGateway()
    const policy = authPolicy()
    const entry = await gw.start({
      id: 'tunnel-mint',
      kind: 'tunnel',
      port: 0,
      upstream: upstream.origin,
      auth: () => policy,
      tokenProvider: async () => `${upstream.origin}/mint`,
    })

    const login = await sendHttp(entry.port, `/?auth=${policy.linkToken}`)
    const sessionCookie = extractSessionCookie(login.headers['set-cookie'])

    // Initial request mints v1 and compresses large non-loopback payload with gzip
    const first = await sendHttp(entry.port, '/api/large', {
      headers: { 'cookie': sessionCookie, 'accept-encoding': 'gzip' },
    })
    expect(first.status).toBe(200)
    expect(first.headers['content-encoding']).toBe('gzip')
    expect(gunzipSync(first.body).toString('utf8')).toBe(largePayload)
    expect(mintCalls).toBe(1)

    // Expire v1 on upstream so two concurrent requests both hit 401 simultaneously
    validCookie = 'dsh_sid=v2'
    const [r1, r2] = await Promise.all([
      sendHttp(entry.port, '/api/large', { headers: { cookie: sessionCookie } }),
      sendHttp(entry.port, '/api/large', { headers: { cookie: sessionCookie } }),
    ])
    expect(r1.status).toBe(200)
    expect(r2.status).toBe(200)
    // Single-flight remint ensures only ONE extra mint occurred across both concurrent 401s
    expect(mintCalls).toBe(2)
  })

  it('forwards authenticated WebSocket upgrades and disconnects non-outbound sockets on revoke()', async () => {
    const upstreamSockets: Duplex[] = []
    const upstream = await startUpstream(
      (_req, res) => {
        res.writeHead(200)
        res.end('ok')
      },
      (_req, socket) => {
        upstreamSockets.push(socket)
        socket.write('HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n')
      },
    )

    const gw = makeGateway()
    const policy = authPolicy()
    const tunnelEntry = await gw.start({
      id: 'tunnel-ws',
      kind: 'tunnel',
      port: 0,
      upstream: upstream.origin,
      auth: () => policy,
    })

    // Unauthenticated upgrade is rejected with 401
    const rejectedStatus = await new Promise<number>((resolve, reject) => {
      const req = httpRequest({
        host: '127.0.0.1',
        port: tunnelEntry.port,
        path: '/ws',
        headers: { 'connection': 'Upgrade', 'upgrade': 'websocket', 'sec-fetch-site': 'same-origin' },
        agent: false,
      })
      req.on('response', (res) => {
        res.resume()
        resolve(res.statusCode ?? 0)
      })
      req.on('error', reject)
      req.end()
    })
    expect(rejectedStatus).toBe(401)

    // Authenticated upgrade succeeds with 101 and is torn down by revoke()
    const login = await sendHttp(tunnelEntry.port, `/?auth=${policy.linkToken}`)
    const sessionCookie = extractSessionCookie(login.headers['set-cookie'])

    const clientSocket = await new Promise<Duplex>((resolve, reject) => {
      const req = httpRequest({
        host: '127.0.0.1',
        port: tunnelEntry.port,
        path: '/ws',
        headers: { 'connection': 'Upgrade', 'upgrade': 'websocket', 'sec-fetch-site': 'same-origin', 'cookie': sessionCookie },
        agent: false,
      })
      req.on('upgrade', (_res, socket) => resolve(socket))
      req.on('response', res => reject(new Error(`unexpected status ${res.statusCode}`)))
      req.on('error', reject)
      req.end()
    })

    const closed = new Promise<void>((resolve) => {
      clientSocket.on('close', () => resolve())
    })
    gw.revoke()
    await closed
    for (const socket of upstreamSockets)
      socket.destroy()
  })
})
