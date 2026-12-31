import type { IncomingMessage, OutgoingHttpHeaders } from 'node:http'
import type { Duplex } from 'node:stream'
import type { ForwardAttempt, GatewayEntry, GatewayState } from './state'
import { Buffer } from 'node:buffer'
import { request as httpRequest } from 'node:http'
import { mergeCookieHeader, responseHeadersOf, upstreamPortOf } from '../gateway.utils'
import { admitUpgradeRequest, prepareForwardHeaders } from './admission'
import { contentLengthOf, cookieHeaderOf, timeoutReasonOf } from './state'

export function handleUpgrade(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, socket: Duplex, head: Buffer): Promise<void> {
  return dispatchUpgrade(state, entry, request, socket, head).catch(() => {
    rejectUpgrade(socket, 500, '网关升级处理失败。')
  })
}

async function dispatchUpgrade(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, socket: Duplex, head: Buffer): Promise<void> {
  const admission = admitUpgradeRequest(state, entry, request)
  if (admission.kind === 'reject') {
    rejectUpgrade(socket, admission.status, admission.message)
    return
  }
  const headers = prepareForwardHeaders(entry, request, admission.source, admission.session, true)
  const release = guardUpgradeSocket(socket)
  let cookie: string | undefined
  try {
    cookie = await state.minter.ensure(entry)
  }
  finally {
    release()
  }
  if (socket.destroyed)
    return
  if (cookie !== undefined)
    headers.cookie = mergeCookieHeader(cookieHeaderOf(headers.cookie), [cookie])
  openUpgrade(state, entry, request, socket, head, headers, { retryable: true, cookie })
}

/**
 * 铸造窗口的活性守卫：冷缓存下 `minter.ensure` 会 await 到远端 token，期间客户端可能已经断开，
 * 而 `openUpgrade` 的 end/close 监听要到铸造之后才注册——两个事件都已错过，之后仍会向上游完成 101
 * 却再没有代码销毁下游 socket，半开 fd 与 §10 的活跃连接数一起泄漏。守卫必须早于 await 注册，
 * 断开时直接销毁 socket，`socket.destroyed` 即铸造之后判定是否还要向上游拨号的依据。
 */
function guardUpgradeSocket(socket: Duplex): () => void {
  const close = (): void => {
    socket.destroy()
  }
  socket.on('close', close)
  socket.on('end', close)
  return () => {
    socket.off('close', close)
    socket.off('end', close)
  }
}

/** 升级被拒或超时：网关自行组帧（content-length 与正文一致），不复制上游的逐跳头。 */
function rejectUpgrade(socket: Duplex, status: number, message: string): void {
  const body = JSON.stringify({ error: message })
  socket.end(`HTTP/1.1 ${status} ${statusTextOf(status)}\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: ${Buffer.byteLength(body)}\r\nconnection: close\r\n\r\n${body}`)
}

/** 非 101 的上游响应已经过分块解码，转发时必须剥掉逐跳头、按真实长度重新组帧并显式收束连接（S2 §8.4）。 */
function rejectFromUpstream(entry: GatewayEntry, socket: Duplex, upstreamResponse: IncomingMessage): void {
  const headers = responseHeadersOf(upstreamResponse.headers)
  if (entry.kind !== 'outbound')
    delete headers['set-cookie']
  const declared = contentLengthOf(upstreamResponse.headers['content-length'])
  delete headers['content-length']
  headers.connection = 'close'
  const head = [`HTTP/1.1 ${upstreamResponse.statusCode ?? 502} ${upstreamResponse.statusMessage ?? ''}`]
  for (const [name, value] of Object.entries(headers)) {
    for (const item of Array.isArray(value) ? value : [value])
      head.push(`${name}: ${item ?? ''}`)
  }
  if (declared !== undefined)
    head.push(`content-length: ${declared}`)
  writeSocket(socket, `${head.join('\r\n')}\r\n\r\n`)
  upstreamResponse.pipe(socket)
}

function upgradeHeadLines(entry: GatewayEntry, status: number, statusMessage: string, rawHeaders: string[]): string {
  const lines = [`HTTP/1.1 ${status} ${statusMessage}`]
  for (let index = 0; index < rawHeaders.length; index += 2) {
    const name = rawHeaders[index] ?? ''
    if (entry.kind !== 'outbound' && name.toLowerCase() === 'set-cookie')
      continue
    lines.push(`${name}: ${rawHeaders[index + 1] ?? ''}`)
  }
  return `${lines.join('\r\n')}\r\n\r\n`
}

function openUpgrade(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, socket: Duplex, head: Buffer, headers: OutgoingHttpHeaders, attempt: ForwardAttempt): void {
  const upstream = httpRequest({
    host: entry.upstream.hostname,
    port: upstreamPortOf(entry.upstream),
    method: request.method,
    path: request.url ?? '/',
    headers,
    agent: false,
  })
  entry.requests.add(upstream)
  let live = true
  let timer: NodeJS.Timeout
  const settle = (): boolean => {
    clearTimeout(timer)
    entry.requests.delete(upstream)
    socket.off('close', endUpgrade)
    socket.off('end', endUpgrade)
    const first = live
    live = false
    return first
  }
  /** 客户端在慢上游应答前断开时 socket 只报 'end' 不报 'close'，两者都必须归位：否则定时器、fd 与上游请求无界累积。 */
  function endUpgrade(): void {
    settle()
    socket.destroy()
    upstream.destroy()
  }
  const timeout = (): void => {
    settle()
    rejectUpgrade(socket, 504, timeoutReasonOf(entry))
    socket.destroy()
    upstream.destroy()
  }
  timer = setTimeout(timeout, state.timeouts.shortMs)
  socket.on('close', endUpgrade)
  socket.on('end', endUpgrade)
  upstream.on('upgrade', (upstreamResponse, upstreamSocket, upstreamHead) => {
    if (!settle()) {
      upstreamSocket.destroy()
      return
    }
    entry.upstreamSockets.add(upstreamSocket)
    upstreamSocket.on('close', () => entry.upstreamSockets.delete(upstreamSocket))
    writeSocket(socket, upgradeHeadLines(entry, upstreamResponse.statusCode ?? 101, upstreamResponse.statusMessage ?? 'Switching Protocols', upstreamResponse.rawHeaders))
    if (upstreamHead.length > 0)
      writeSocket(socket, upstreamHead)
    upstreamSocket.on('error', () => upstreamSocket.destroy())
    socket.pipe(upstreamSocket)
    upstreamSocket.pipe(socket)
    socket.on('end', () => upstreamSocket.destroy())
    upstreamSocket.on('end', () => socket.destroy())
    socket.on('close', () => upstreamSocket.destroy())
    upstreamSocket.on('close', () => socket.destroy())
  })
  upstream.on('response', (upstreamResponse) => {
    if (!settle())
      return
    if (upstreamResponse.statusCode === 401 && attempt.retryable && attempt.cookie !== undefined && entry.tokenProvider !== undefined) {
      upstreamResponse.resume()
      const release = guardUpgradeSocket(socket)
      void state.minter.remint(entry, attempt.cookie).then((cookie) => {
        if (cookie === undefined) {
          rejectUpgrade(socket, 401, '需要认证后才能访问。')
          return
        }
        if (socket.destroyed)
          return
        openUpgrade(state, entry, request, socket, head, { ...headers, cookie: mergeCookieHeader(cookieHeaderOf(headers.cookie), [cookie]) }, { retryable: false, cookie })
      }).catch(() => {
        rejectUpgrade(socket, 502, 'DSH 原生 cookie 重铸失败。')
      }).finally(release)
      return
    }
    rejectFromUpstream(entry, socket, upstreamResponse)
  })
  upstream.on('error', () => {
    settle()
    socket.destroy()
  })
  if (head.length > 0)
    upstream.write(head)
  request.pipe(upstream)
}

function statusTextOf(status: number): string {
  switch (status) {
    case 401:
      return 'Unauthorized'
    case 403:
      return 'Forbidden'
    case 502:
      return 'Bad Gateway'
    case 504:
      return 'Gateway Timeout'
    default:
      return 'Internal Server Error'
  }
}

function writeSocket(socket: Duplex, chunk: string | Buffer): void {
  if (!socket.destroyed && socket.writable)
    socket.write(chunk)
}
