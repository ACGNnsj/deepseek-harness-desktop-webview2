import type { Middleware } from 'h3'
import type { IncomingMessage } from 'node:http'
import type { TLSSocket } from 'node:tls'
import { getServerContext } from 'dsh-h3/utils'

const LOCALHOST_IPS = new Set(['127.0.0.1', '::1', '::ffff:127.0.0.1'])
const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '::1', '[::1]'])
const MUTATION_METHODS = new Set(['POST', 'PUT', 'PATCH', 'DELETE'])

interface LegacyConnectionGate {
  requestRejection?: (request: IncomingMessage) => number | undefined
}

function rejectionPayload(rejection: number): { error: string } {
  return { error: rejection === 401 ? 'unauthorized' : rejection === 503 ? 'unavailable' : 'forbidden' }
}

function isLoopbackHost(host: string | undefined, encrypted: boolean): URL | null {
  if (!host)
    return null
  const parsed = URL.parse(`${encrypted ? 'https' : 'http'}://${host}`)
  if (!parsed || !LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase()))
    return null
  return parsed
}

export const guard: Middleware = async (event, next) => {
  const ctx = getServerContext(event)
  const req = event.runtime?.node?.req as IncomingMessage | undefined

  if (!req) {
    event.res.status = 403
    return { error: 'forbidden' }
  }

  const connection = (ctx as unknown as { connection?: LegacyConnectionGate }).connection
  const rejection = connection?.requestRejection?.(req)
  if (rejection !== undefined) {
    event.res.status = rejection
    return rejectionPayload(rejection)
  }

  if (MUTATION_METHODS.has(event.req.method)) {
    if (req.headers['x-dsh-remote-source'] !== undefined || req.headers['x-dsh-remote-session'] !== undefined) {
      event.res.status = 403
      return { error: 'Change operation is limited to local machine (127.0.0.1) calls only' }
    }
    if (!LOCALHOST_IPS.has(req.socket.remoteAddress ?? '')) {
      event.res.status = 403
      return { error: 'Change operation is limited to local machine (127.0.0.1) calls only' }
    }
    if (req.headers['sec-fetch-site'] === 'cross-site') {
      event.res.status = 403
      return { error: 'cross-origin-request' }
    }
    const localOrigin = isLoopbackHost(req.headers.host, Boolean((req.socket as TLSSocket).encrypted))
    if (!localOrigin) {
      event.res.status = 403
      return { error: 'cross-origin-request' }
    }
    if (req.headers.origin !== undefined) {
      const origin = URL.parse(req.headers.origin)
      if (!origin || origin.origin !== localOrigin.origin) {
        event.res.status = 403
        return { error: 'cross-origin-request' }
      }
    }
  }

  try {
    return await next()
  }
  catch (error) {
    ctx.logger?.error(`[dsh-tauri] Routing processing failed: ${error instanceof Error ? error.stack ?? error.message : String(error)}`)
    throw error
  }
}
