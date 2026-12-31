import type { IncomingMessage, Server, ServerResponse } from 'node:http'
import type { RemoteGatewayEntryStatus, RemoteGatewayEvent, RemoteGatewayStartOptions } from '../types/index'
import type { GatewayDeps, GatewayEntry, GatewayState } from './gateway/state'
import { createServer } from 'node:http'
import { defineService } from 'dsh-tauri'
import { messageOf } from '../../shared/error'
import { admitHttpRequest } from './gateway/admission'
import { forward } from './gateway/forward'
import { codeOf, createGatewayState, LOOPBACK, PORT_FALLBACK_LIMIT, PORTS_EXHAUSTED_CODE, writeGatewayError } from './gateway/state'
import { handleUpgrade } from './gateway/upgrade'
import { authorityFor, entryUrlOf } from './gateway.utils'

export type { GatewayDeps } from './gateway/state'

export interface RemoteGateway {
  start: (options: RemoteGatewayStartOptions) => Promise<RemoteGatewayEntryStatus>
  stop: (id: string) => Promise<void>
  revoke: () => void
  status: (id: string) => RemoteGatewayEntryStatus | undefined
  list: () => RemoteGatewayEntryStatus[]
  subscribe: (listener: (event: RemoteGatewayEvent) => void) => () => void
  dispose: () => Promise<void>
}

export function createGateway(deps?: GatewayDeps): RemoteGateway {
  const state = createGatewayState(deps)

  return {
    async start(options: RemoteGatewayStartOptions): Promise<RemoteGatewayEntryStatus> {
      return await startEntry(state, options)
    },

    async stop(id: string): Promise<void> {
      await stopEntry(state, id)
    },

    revoke(): void {
      for (const entry of state.entries.values()) {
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
      const entry = state.entries.get(id)
      return entry === undefined ? undefined : entryStatus(entry)
    },

    list(): RemoteGatewayEntryStatus[] {
      return [...state.entries.values()].map(entryStatus)
    },

    subscribe(listener: (event: RemoteGatewayEvent) => void): () => void {
      state.subscribers.add(listener)
      return () => {
        state.subscribers.delete(listener)
      }
    },

    async dispose(): Promise<void> {
      for (const id of [...state.entries.keys()])
        await stopEntry(state, id)
      state.clear()
    },
  }
}

export const gateway = defineService(createGateway())

// --- internal ---
async function startEntry(state: GatewayState, options: RemoteGatewayStartOptions): Promise<RemoteGatewayEntryStatus> {
  await stopEntry(state, options.id)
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
  state.entries.set(entry.id, entry)
  try {
    const binding = await bindEntry(state, entry, options.port)
    entry.server = binding.server
    entry.port = binding.port
    entry.listening = true
    state.usedPorts.add(binding.port)
  }
  catch (error) {
    state.entries.delete(entry.id)
    entry.listening = false
    entry.port = 0
    throw error
  }
  if (options.port !== 0 && entry.port !== options.port)
    state.emit(entry, 'port', `首选端口 ${options.port} 不可用，已回落到 ${entry.port}`)
  state.emit(entry, 'listening', `网关入口已监听 ${entryUrlOf(entry.host, entry.port)}，上游 ${options.upstream}`)
  return entryStatus(entry)
}

async function stopEntry(state: GatewayState, id: string): Promise<void> {
  const entry = state.entries.get(id)
  if (entry === undefined)
    return
  const wasListening = entry.listening
  const stoppedPort = entry.port
  const stoppedAuthority = entry.authority
  entry.listening = false
  entry.connections = 0
  if (stoppedPort !== 0)
    state.usedPorts.delete(stoppedPort)
  state.minter.invalidate(stoppedAuthority)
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
    state.emit(entry, 'stopped', `网关入口已停止 ${entryUrlOf(entry.host, stoppedPort)}`)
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

async function bindEntry(state: GatewayState, entry: GatewayEntry, preferred: number): Promise<{ server: Server, port: number }> {
  let lastError: unknown
  for (let offset = 0; offset <= PORT_FALLBACK_LIMIT; offset++) {
    const candidate = preferred + offset
    if (candidate > 65535 || state.usedPorts.has(candidate))
      continue
    entry.port = candidate
    entry.authority = authorityFor(entry.kind, entry.upstream, candidate)
    try {
      const server = await listenAt(state, entry, candidate)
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

function listenAt(state: GatewayState, entry: GatewayEntry, port: number): Promise<Server> {
  return new Promise((resolve, reject) => {
    const server = createServer((request, response) => {
      void handleRequest(state, entry, request, response)
    })
    server.on('upgrade', (request, socket, head) => {
      void handleUpgrade(state, entry, request, socket, head)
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
        state.emit(entry, 'upstream', `网关入口监听错误：${messageOf(error)}`)
      })
      resolve(server)
    })
  })
}

function handleRequest(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, response: ServerResponse): Promise<void> {
  return dispatchRequest(state, entry, request, response).catch((error) => {
    writeGatewayError(state, entry, response, 500, `网关请求处理失败：${messageOf(error)}`)
  })
}

async function dispatchRequest(state: GatewayState, entry: GatewayEntry, request: IncomingMessage, response: ServerResponse): Promise<void> {
  const admission = await admitHttpRequest(state, entry, request, response)
  if (admission.kind === 'handled')
    return
  await forward(state, entry, request, response, admission.source, admission.session, admission.mint)
}
