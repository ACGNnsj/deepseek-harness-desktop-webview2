import type { RemoteGatewayEventKind } from '../../types/index'
import type { GatewayEntry } from './state'
import { request as httpRequest } from 'node:http'
import { messageOf } from '../../../shared/error'
import { cookiePairsOf, upstreamPortOf } from '../gateway.utils'

export interface CookieMinterOptions {
  emit: (entry: { id: string }, kind: RemoteGatewayEventKind, line: string) => void
  mintTimeoutMs: number
  tokenTimeoutMs: number
}

export interface CookieMinter {
  ensure: (entry: GatewayEntry) => Promise<string | undefined>
  /** 上游返回 401 时的 single-flight 重铸：若已被并发请求刷新为新 cookie 则直接复用。 */
  remint: (entry: GatewayEntry, failedCookie: string) => Promise<string | undefined>
  invalidate: (authority: string) => void
  clear: () => void
}

export function createCookieMinter(options: CookieMinterOptions): CookieMinter {
  const mintedCookies = new Map<string, string>()
  const mintedInFlight = new Map<string, Promise<string | undefined>>()

  function runSingleFlight(entry: GatewayEntry): Promise<string | undefined> {
    const pending = mintedInFlight.get(entry.authority)
    if (pending !== undefined)
      return pending
    const minted = mintCookie(entry)
    mintedInFlight.set(entry.authority, minted)
    return minted.finally(() => {
      if (mintedInFlight.get(entry.authority) === minted)
        mintedInFlight.delete(entry.authority)
    })
  }

  async function mintCookie(entry: GatewayEntry): Promise<string | undefined> {
    const provider = entry.tokenProvider
    if (provider === undefined)
      return undefined
    let mintUrl: string | undefined
    try {
      mintUrl = await withTimeout(provider(entry.authority), options.tokenTimeoutMs)
    }
    catch (error) {
      options.emit(entry, 'cookie', `DSH 原生 cookie 铸造失败（token 不可用），已透传上游响应：${messageOf(error)}`)
      return undefined
    }
    if (mintUrl === undefined) {
      options.emit(entry, 'cookie', `DSH 原生 cookie 铸造失败（token 不可用），已透传上游响应（${entry.authority}）`)
      return undefined
    }
    const pairs = await requestMint(entry, mintUrl, options.mintTimeoutMs)
    if (pairs.length === 0) {
      options.emit(entry, 'cookie', `DSH 原生 cookie 铸造未取到会话 cookie，已透传上游响应（${entry.authority}）`)
      return undefined
    }
    const cookie = pairs.join('; ')
    mintedCookies.set(entry.authority, cookie)
    return cookie
  }

  return {
    async ensure(entry: GatewayEntry): Promise<string | undefined> {
      const cached = mintedCookies.get(entry.authority)
      if (cached !== undefined)
        return cached
      return await runSingleFlight(entry)
    },

    async remint(entry: GatewayEntry, failedCookie: string): Promise<string | undefined> {
      const pending = mintedInFlight.get(entry.authority)
      if (pending !== undefined)
        return await pending
      const cached = mintedCookies.get(entry.authority)
      if (cached !== undefined && cached !== failedCookie)
        return cached
      mintedCookies.delete(entry.authority)
      return await runSingleFlight(entry)
    },

    invalidate(authority: string): void {
      mintedCookies.delete(authority)
      mintedInFlight.delete(authority)
    },

    clear(): void {
      mintedCookies.clear()
      mintedInFlight.clear()
    },
  }
}

function requestMint(entry: GatewayEntry, mintUrl: string, mintTimeoutMs: number): Promise<string[]> {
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
    }, mintTimeoutMs)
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
function withTimeout(pending: Promise<string | undefined>, tokenTimeoutMs: number): Promise<string | undefined> {
  let timer: NodeJS.Timeout
  const expiry = new Promise<undefined>((resolve) => {
    timer = setTimeout(resolve, tokenTimeoutMs, undefined)
  })
  void pending.catch(() => undefined).finally(() => clearTimeout(timer))
  return Promise.race([pending, expiry])
}
