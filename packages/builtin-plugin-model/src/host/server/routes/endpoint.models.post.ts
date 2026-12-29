import type { EventHandlerRequest } from 'h3'
import type { IncomingMessage } from 'node:http'
import type { TLSSocket } from 'node:tls'
import type { EndpointModelsResponse, PostEndpointModelsBody } from './index.types'
import { defineEventHandler, readBody } from 'h3'
import { endpointModels } from '../../service/endpoint-models'

const LOCALHOST_IPS = new Set(['127.0.0.1', '::1', '::ffff:127.0.0.1'])
const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '::1', '[::1]'])

function isAllowedLocalRequest(req: IncomingMessage | undefined): boolean {
  if (!req || !LOCALHOST_IPS.has(req.socket.remoteAddress ?? ''))
    return false
  if (req.headers['x-dsh-remote-source'] !== undefined || req.headers['x-dsh-remote-session'] !== undefined)
    return false
  if (req.headers['sec-fetch-site'] === 'cross-site')
    return false
  const localOrigin = req.headers.host
    ? URL.parse(`${(req.socket as TLSSocket).encrypted ? 'https' : 'http'}://${req.headers.host}`)
    : null
  if (!localOrigin || !LOOPBACK_HOSTS.has(localOrigin.hostname.toLowerCase()))
    return false
  if (req.headers.origin !== undefined) {
    const origin = URL.parse(req.headers.origin)
    if (!origin || origin.origin !== localOrigin.origin)
      return false
  }
  return true
}

export default defineEventHandler<EventHandlerRequest, Promise<EndpointModelsResponse>>(async (event) => {
  const req = event.runtime?.node?.req as IncomingMessage | undefined
  if (!isAllowedLocalRequest(req)) {
    event.res.status = 403
    return { ok: false, error: 'forbidden' }
  }
  let body: PostEndpointModelsBody | undefined
  try {
    body = await readBody<PostEndpointModelsBody>(event, { type: 'json' })
  }
  catch {
    event.res.status = 400
    return { ok: false, error: 'invalid request body' }
  }
  const payload = body && typeof body === 'object' ? body : {}
  const result = await endpointModels.list({
    ns: typeof payload.ns === 'string' ? payload.ns : '',
    profilePath: typeof payload.profilePath === 'string' ? payload.profilePath : undefined,
    baseURL: typeof payload.baseURL === 'string' ? payload.baseURL : undefined,
    apiKey: typeof payload.apiKey === 'string' ? payload.apiKey : undefined,
    headers: typeof payload.headers === 'string' ? payload.headers : undefined,
  })
  if (!result.ok) {
    event.res.status = 502
    return { ok: false, error: result.error }
  }
  return { ok: true, url: result.url, models: result.models }
})
