import type { Buffer } from 'node:buffer'
import type { IncomingMessage, OutgoingHttpHeaders, ServerResponse } from 'node:http'
import type { Readable, Transform, Writable } from 'node:stream'
import type { RemoteSourceClass } from '../types/index'
import type { ForwardAttempt, GatewayEntry } from './gateway.context'
import { request as httpRequest } from 'node:http'
import { pipeline } from 'node:stream'
import { messageOf } from '../../shared/error'
import { appendVary, codeOf, COMPRESS_MIN_BYTES, contentLengthOf, cookieHeaderOf, emit, headerText, isWriteClass, LONG_TIMEOUT_MS, mintedCookies, SHORT_TIMEOUT_MS, timeoutReasonOf, UPSTREAM_ABORT_REASON, writeGatewayError, writeJson } from './gateway.context'
import { ensureMintedCookie, mintCookie } from './gateway.mint'
import { createCompressor, createDecompressor, forwardHeadersOf, isReplayable, isUpgradeOf, mergeCookieHeader, responseHeadersOf, responsePlanOf, supportsZstd, upstreamPortOf } from './gateway.utils'

export async function forward(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse, source: RemoteSourceClass, session: string, mint = true): Promise<void> {
  const inject = entry.kind !== 'outbound'
  const headers = forwardHeadersOf(request.headers, {
    authority: entry.authority,
    upgrade: isUpgradeOf(request.headers),
    ...inject ? { source, session } : { source: 'public', session: 'outbound' },
    ...entry.kind === 'outbound' ? { identity: true } : {},
  })
  const cookie = mint ? await ensureMintedCookie(entry) : undefined
  if (cookie !== undefined)
    headers.cookie = mergeCookieHeader(cookieHeaderOf(headers.cookie), [cookie])
  await sendUpstream(entry, request, response, headers, { retryable: true, credential: cookie !== undefined }, source)
}

function sendUpstream(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse, headers: OutgoingHttpHeaders, attempt: ForwardAttempt, source: RemoteSourceClass): Promise<void> {
  if (request.socket.destroyed || response.destroyed)
    return Promise.resolve()
  return new Promise((resolve) => {
    const upstream = httpRequest({
      host: entry.upstream.hostname,
      port: upstreamPortOf(entry.upstream),
      method: request.method,
      path: request.url ?? '/',
      headers,
      agent: false,
    })
    entry.requests.add(upstream)
    let settled = false
    let timedOut = false
    const timer = setTimeout(() => {
      timedOut = true
      upstream.destroy()
    }, isWriteClass(request.method) ? LONG_TIMEOUT_MS : SHORT_TIMEOUT_MS)
    const onDownstreamClose = (): void => {
      if (settled || response.writableEnded)
        return
      settled = true
      clearTimeout(timer)
      entry.requests.delete(upstream)
      upstream.destroy()
      resolve()
    }
    response.on('close', onDownstreamClose)
    upstream.on('response', (upstreamResponse) => {
      response.off('close', onDownstreamClose)
      if (settled) {
        upstreamResponse.destroy()
        return
      }
      settled = true
      clearTimeout(timer)
      entry.requests.delete(upstream)
      void respondUpstream(entry, request, response, upstreamResponse, headers, attempt, source)
        .catch((error) => {
          writeGatewayError(entry, response, 500, `网关响应处理失败：${messageOf(error)}`)
        })
        .finally(resolve)
    })
    upstream.on('error', (error) => {
      response.off('close', onDownstreamClose)
      if (settled)
        return
      settled = true
      clearTimeout(timer)
      entry.requests.delete(upstream)
      const reason = timedOut
        ? timeoutReasonOf(entry)
        : `上游不可达：${entry.upstream.origin}（${codeOf(error) ?? messageOf(error)}）`
      writeGatewayError(entry, response, timedOut ? 504 : 502, reason)
      resolve()
    })
    request.pipe(upstream)
  })
}

async function respondUpstream(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse, upstreamResponse: IncomingMessage, headers: OutgoingHttpHeaders, attempt: ForwardAttempt, source: RemoteSourceClass): Promise<void> {
  if (upstreamResponse.statusCode === 401 && attempt.retryable && attempt.credential && entry.tokenProvider !== undefined && isReplayable(request.headers)) {
    upstreamResponse.pause()
    mintedCookies.delete(entry.authority)
    const cookie = await mintCookie(entry)
    if (cookie !== undefined) {
      upstreamResponse.destroy()
      const retried = { ...headers, cookie: mergeCookieHeader(cookieHeaderOf(headers.cookie), [cookie]) }
      await sendUpstream(entry, request, response, retried, { retryable: false, credential: true }, source)
      return
    }
    upstreamResponse.resume()
  }
  writeUpstreamBody(entry, request, response, upstreamResponse, source)
}

function writeUpstreamBody(entry: GatewayEntry, request: IncomingMessage, response: ServerResponse, upstreamResponse: IncomingMessage, source: RemoteSourceClass): void {
  const plan = responsePlanOf({
    acceptEncoding: headerText(request.headers['accept-encoding']),
    contentType: headerText(upstreamResponse.headers['content-type']),
    contentLength: contentLengthOf(upstreamResponse.headers['content-length']),
    upstreamEncoding: headerText(upstreamResponse.headers['content-encoding']),
    supportsZstd: supportsZstd(),
    compress: source !== 'loopback',
    minBytes: COMPRESS_MIN_BYTES,
  })
  const headers = responseHeadersOf(upstreamResponse.headers)
  if (entry.kind !== 'outbound')
    delete headers['set-cookie']
  const status = upstreamResponse.statusCode ?? 200
  const decompressor = plan.decode === undefined ? undefined : createDecompressor(plan.decode)
  const coding = plan.coding !== undefined && (plan.decode === undefined || decompressor !== undefined) ? plan.coding : undefined
  if (source !== 'loopback')
    appendVary(headers)
  if (coding === undefined) {
    if (decompressor === undefined) {
      pipeThrough(entry, upstreamResponse, response, status, headers, undefined)
      return
    }
    delete headers['content-encoding']
    delete headers['content-length']
    pipeThrough(entry, upstreamResponse, response, status, headers, decompressor)
    return
  }
  delete headers['content-length']
  delete headers['content-encoding']
  headers['content-encoding'] = coding
  if (!plan.buffered) {
    pipeThrough(entry, upstreamResponse, response, status, headers, decompressor, createCompressor(coding, plan.streaming))
    return
  }
  pipeBuffered(entry, upstreamResponse, response, status, headers, coding)
}

function pipeThrough(entry: GatewayEntry, upstreamResponse: IncomingMessage, response: ServerResponse, status: number, headers: OutgoingHttpHeaders, decompressor?: Transform, compressor?: Transform): void {
  response.writeHead(status, headers)
  const stages: (Readable | Writable)[] = [upstreamResponse]
  if (decompressor !== undefined)
    stages.push(decompressor)
  if (compressor !== undefined)
    stages.push(compressor)
  stages.push(response)
  pipeline(stages, (error) => {
    if (error != null && (!upstreamResponse.complete || codeOf(error) !== 'ERR_STREAM_PREMATURE_CLOSE'))
      emit(entry, 'compression', `响应流中断：${messageOf(error)}（${entry.upstream.origin}）`)
  })
}

function pipeBuffered(entry: GatewayEntry, upstreamResponse: IncomingMessage, response: ServerResponse, status: number, headers: OutgoingHttpHeaders, coding: 'zstd' | 'gzip'): void {
  const chunks: Buffer[] = []
  let total = 0
  let decided = false
  let compressor: Transform | undefined

  function onData(chunk: Buffer): void {
    chunks.push(chunk)
    total += chunk.length
    if (total >= COMPRESS_MIN_BYTES)
      decide(true)
  }

  function decide(compress: boolean): void {
    if (decided)
      return
    decided = true
    upstreamResponse.off('data', onData)
    upstreamResponse.pause()
    if (!compress) {
      delete headers['content-encoding']
      headers['content-length'] = String(total)
      response.writeHead(status, headers)
      for (const chunk of chunks)
        response.write(chunk)
      upstreamResponse.pipe(response)
    }
    else {
      response.writeHead(status, headers)
      compressor = createCompressor(coding, false)
      compressor.pipe(response)
      for (const chunk of chunks)
        compressor.write(chunk)
      upstreamResponse.pipe(compressor)
    }
    upstreamResponse.resume()
  }

  function fail(error: unknown): void {
    const reason = messageOf(error)
    if (!decided) {
      decided = true
      upstreamResponse.off('data', onData)
      upstreamResponse.destroy()
      emit(entry, 'compression', `上游响应流错误，已终止该响应：${entry.upstream.origin}（${reason}）`)
      if (!response.headersSent)
        writeJson(response, 502, `${UPSTREAM_ABORT_REASON}（${entry.upstream.origin}）`, 0)
      return
    }
    emit(entry, 'compression', `上游响应流错误，已中止压缩响应：${reason}`)
    compressor?.destroy()
    response.destroy()
  }

  upstreamResponse.on('data', onData)
  upstreamResponse.on('end', () => {
    decide(false)
  })
  upstreamResponse.on('error', fail)
  response.on('close', () => {
    if (!decided) {
      decided = true
      upstreamResponse.destroy()
    }
  })
}
