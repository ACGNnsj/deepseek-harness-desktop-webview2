import type { GatewayEntry } from './gateway.context'
import { request as httpRequest } from 'node:http'
import { messageOf } from '../../shared/error'
import { emit, MINT_TIMEOUT_MS, mintedCookies, mintedInFlight, TOKEN_TIMEOUT_MS } from './gateway.context'
import { cookiePairsOf, upstreamPortOf } from './gateway.utils'

export async function ensureMintedCookie(entry: GatewayEntry): Promise<string | undefined> {
  const cached = mintedCookies.get(entry.authority)
  if (cached !== undefined)
    return cached
  const pending = mintedInFlight.get(entry.authority)
  if (pending !== undefined)
    return await pending
  const minted = mintCookie(entry)
  mintedInFlight.set(entry.authority, minted)
  try {
    return await minted
  }
  finally {
    mintedInFlight.delete(entry.authority)
  }
}

export async function mintCookie(entry: GatewayEntry): Promise<string | undefined> {
  const provider = entry.tokenProvider
  if (provider === undefined)
    return undefined
  let mintUrl: string | undefined
  try {
    mintUrl = await withTimeout(provider(entry.authority))
  }
  catch (error) {
    emit(entry, 'cookie', `DSH 原生 cookie 铸造失败（token 不可用），已透传上游响应：${messageOf(error)}`)
    return undefined
  }
  if (mintUrl === undefined) {
    emit(entry, 'cookie', `DSH 原生 cookie 铸造失败（token 不可用），已透传上游响应（${entry.authority}）`)
    return undefined
  }
  const pairs = await requestMint(entry, mintUrl)
  if (pairs.length === 0) {
    emit(entry, 'cookie', `DSH 原生 cookie 铸造未取到会话 cookie，已透传上游响应（${entry.authority}）`)
    return undefined
  }
  const cookie = pairs.join('; ')
  mintedCookies.set(entry.authority, cookie)
  return cookie
}

function requestMint(entry: GatewayEntry, mintUrl: string): Promise<string[]> {
  return new Promise((resolve) => {
    let path: string
    try {
      const url = new URL(mintUrl)
      path = `${url.pathname}${url.search}`
    }
    catch {
      resolve([])
      return
    }
    const request = httpRequest({
      host: entry.upstream.hostname,
      port: upstreamPortOf(entry.upstream),
      method: 'GET',
      path,
      headers: { host: entry.authority, accept: 'text/html', connection: 'close' },
      agent: false,
    })
    const timer = setTimeout(() => {
      request.destroy()
    }, MINT_TIMEOUT_MS)
    request.on('response', (response) => {
      clearTimeout(timer)
      const pairs = cookiePairsOf(response.headers['set-cookie'])
      response.resume()
      resolve(pairs)
    })
    request.on('error', () => {
      clearTimeout(timer)
      resolve([])
    })
    request.end()
  })
}

/** token provider 本身也必须限时：它一旦永不 settle，挂起的铸造链会一直持有 request、socket 与 head。 */
function withTimeout(pending: Promise<string | undefined>): Promise<string | undefined> {
  let timer: NodeJS.Timeout
  const expiry = new Promise<undefined>((resolve) => {
    timer = setTimeout(resolve, TOKEN_TIMEOUT_MS, undefined)
  })
  void pending.catch(() => undefined).finally(() => clearTimeout(timer))
  return Promise.race([pending, expiry])
}
