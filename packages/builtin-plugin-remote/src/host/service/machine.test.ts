import type { Config } from '../config/schema'
import type { MachineProfile, RemoteGatewayEvent, RemoteMachineStatus, RemoteSession } from '../types/index'
import type { MachineAdapters } from './machine/factory'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { MachineId } from '../types/index'
import { createMachine } from './machine/factory'

const BASE_CONFIG: Config = {
  connectTimeoutMs: 1000,
  healthCheckTimeoutMs: 1000,
  healthPollIntervalMs: 1,
  healthPollAttempts: 2,
  keepaliveIntervalMs: 1000,
  keepaliveCountMax: 1,
  reconnectInitialDelayMs: 20,
  reconnectMaxDelayMs: 40,
  reconnectMaxAttempts: 2,
}

function makeProfile(id: MachineId, overrides: Partial<MachineProfile> = {}): MachineProfile {
  return {
    id,
    name: 'dev-box',
    host: 'dev.example',
    port: 22,
    user: 'dev',
    remotePort: 3080,
    ...overrides,
  }
}

function makeFakeSession(overrides: Partial<RemoteSession> = {}): {
  session: RemoteSession
  triggerClosed: () => void
  closed: ReturnType<typeof vi.fn>
} {
  let onClosedHandler: (() => void) | undefined
  const closed = vi.fn(async () => {})
  const session: RemoteSession = {
    exec: vi.fn(async () => ({ code: 0, stdout: 'Linux 6.8 x86_64\n', stderr: '' })),
    stream: vi.fn(async () => ({ localPort: 41234, close: vi.fn(async () => {}) })),
    onClosed: (listener) => {
      onClosedHandler = listener
    },
    close: closed,
    ...overrides,
  }
  return {
    session,
    triggerClosed: () => onClosedHandler?.(),
    closed,
  }
}

function makeHarness(overrides: Partial<MachineAdapters> & {
  connectImpl?: () => Promise<RemoteSession>
  capabilities?: { exec: boolean, stream: boolean }
} = {}) {
  const statuses: RemoteMachineStatus[] = []
  const appended: Array<{ machineId: MachineId, stage: string, line: string }> = []
  const gatewayListeners = new Set<(event: RemoteGatewayEvent) => void>()
  const gatewayStop = vi.fn(async () => {})
  const gatewayStart = vi.fn(async (opts: { id: string, kind: 'outbound', upstream: string, port: number }) => ({
    id: opts.id,
    kind: opts.kind,
    state: 'listening' as const,
    host: '127.0.0.1',
    port: 51234,
    url: 'http://127.0.0.1:51234',
    upstream: opts.upstream,
    connections: 0,
  }))
  const connectFn = vi.fn(overrides.connectImpl ?? (async () => makeFakeSession().session))
  const caps = overrides.capabilities ?? { exec: true, stream: true }
  const table = { enabled: true, machines: new Map<MachineId, MachineProfile>() }

  const machine = createMachine({
    runtimeDeps: () => ({
      transport: { resolve: () => ({ capabilities: caps, connect: connectFn }) },
      emitStatus: (_, status) => statuses.push(status),
      localAllowlist: () => ({ allowBuilds: {}, onlyBuiltDependencies: [] }),
    }),
    config: () => BASE_CONFIG,
    gateway: {
      start: gatewayStart,
      stop: gatewayStop,
      subscribe: (listener) => {
        gatewayListeners.add(listener)
        return () => {
          gatewayListeners.delete(listener)
        }
      },
    },
    events: {
      append: (machineId, stage, line) => {
        appended.push({ machineId, stage, line })
        return { seq: appended.length, ts: '', machineId, stage, line }
      },
      forget: vi.fn(),
    },
    knownHosts: {
      verify: vi.fn(async () => 'accepted' as const),
      accept: vi.fn(async () => {}),
    },
    bootstrap: {
      provision: vi.fn(async () => '0.37.0'),
      install: vi.fn(async () => []),
      restart: vi.fn(async () => '0.37.0'),
    },
    stateStore: {
      load: vi.fn(async () => ({ enabled: table.enabled, machines: {} })),
      save: vi.fn(async () => {}),
      remove: vi.fn(async () => {}),
      setEnabled: vi.fn(async (enabled: boolean) => {
        table.enabled = enabled
      }),
    },
    table: () => table,
    sshConfigBlocks: vi.fn(async () => []),
    resolveSshAuth: async profile => ({ host: profile.host, port: profile.port, username: profile.user, keys: [], proxyJump: [] }),
    harnessHome: () => '/tmp/nonexistent-harness-home',
    tunnelRefused: vi.fn(async () => true),
    copyCredentials: vi.fn(async () => false),
    readRemoteWebToken: vi.fn(async () => undefined),
    syncBundledPlugins: vi.fn(async () => false),
    carryWorkspaceAllowlist: vi.fn(async () => []),
    ...overrides,
  })

  return { machine, statuses, appended, gatewayStart, gatewayStop, gatewayListeners, connectFn }
}

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

describe('remote machine', () => {
  it('isolates profiles and runtime state across createMachine instances and handles test()', async () => {
    const idA = MachineId('box-a')
    const idB = MachineId('box-b')
    const h1 = makeHarness()
    const h2 = makeHarness({ capabilities: { exec: false, stream: false } })

    h1.machine.refreshProfiles(new Map([[idA, makeProfile(idA)]]))
    expect(h1.machine.profile(idA).host).toBe('dev.example')
    expect(() => h2.machine.profile(idA)).toThrow('no SSH machine profile')

    h2.machine.refreshProfiles(new Map([[idB, makeProfile(idB)]]))
    expect(h1.machine.status(idA).state).toBe('disconnected')

    const ok = await h1.machine.test(idA)
    expect(ok).toEqual({ ok: true, banner: 'Linux 6.8 x86_64' })
    expect(h1.machine.status(idA).state).toBe('disconnected')

    const unsupported = await h2.machine.test(idB)
    expect(unsupported.ok).toBe(false)
    if (!unsupported.ok)
      expect(unsupported.message).toContain('cannot exec')

    // Re-enabling after setEnabled(false) preserves registered profiles
    await h1.machine.setEnabled(false)
    await h1.machine.setEnabled(true)
    expect(h1.machine.profile(idA).host).toBe('dev.example')

    await h1.machine.dispose()
    await h2.machine.dispose()
  })

  it('transitions connected -> reconnecting -> given-up on disconnect and refuses concurrent ops while reconnecting', async () => {
    vi.useFakeTimers()
    const id = MachineId('box-reconnect')
    const first = makeFakeSession()
    let calls = 0
    const h = makeHarness({
      connectImpl: async () => {
        calls += 1
        if (calls === 1)
          return first.session
        throw new Error('ECONNRESET')
      },
    })
    h.machine.refreshProfiles(new Map([[id, makeProfile(id)]]))

    const link = await h.machine.connect(id)
    expect(link).toEqual({ machineId: id, tunnelBaseUrl: 'http://127.0.0.1:51234' })
    expect(h.machine.status(id).state).toBe('connected')

    // Simulate SSH session drop -> triggers detach & reconnect loop
    first.triggerClosed()
    expect(h.machine.status(id).state).toBe('reconnecting')

    // Concurrent operations are refused while reconnecting
    await expect(h.machine.connect(id)).rejects.toThrow('machine is reconnecting')
    await expect(h.machine.openSession(id)).rejects.toThrow('machine is reconnecting')

    // Exhaust reconnectMaxAttempts (2) -> transitions to given-up
    await vi.advanceTimersByTimeAsync(200)
    expect(h.machine.status(id).state).toBe('given-up')
    expect(h.machine.status(id).lastError).toContain('connect failed after')

    await h.machine.dispose()
  })

  it('cancels an in-flight connect cleanly when disconnect() increments Machine Generation', async () => {
    const id = MachineId('box-cancel')
    let releaseConnect!: (session: RemoteSession) => void
    const pendingSession = makeFakeSession()
    const h = makeHarness({
      connectImpl: () => new Promise<RemoteSession>((resolve) => {
        releaseConnect = resolve
      }),
    })
    h.machine.refreshProfiles(new Map([[id, makeProfile(id)]]))

    const attempt = h.machine.connect(id)
    expect(h.machine.status(id).state).toBe('connecting')

    await h.machine.disconnect(id)
    releaseConnect(pendingSession.session)

    await expect(attempt).rejects.toThrow('connection cancelled by disconnect')
    expect(pendingSession.closed).toHaveBeenCalledOnce()
    expect(h.machine.status(id).state).toBe('disconnected')
    expect(h.gatewayStart).not.toHaveBeenCalled()

    await h.machine.dispose()
  })

  it('enforces mutual exclusion between install() and restart()', async () => {
    const id = MachineId('box-mutex')
    let markStarted!: () => void
    const restartStarted = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    let releaseRestart!: () => void
    const h = makeHarness({
      bootstrap: {
        provision: vi.fn(async () => '0.37.0'),
        install: vi.fn(async () => []),
        restart: vi.fn(() => {
          markStarted()
          return new Promise<string>((done) => {
            releaseRestart = () => done('0.37.0')
          })
        }),
      },
    })
    h.machine.refreshProfiles(new Map([[id, makeProfile(id)]]))

    const restartPromise = h.machine.restart(id)
    await restartStarted
    await expect(h.machine.install(id)).rejects.toThrow('machine is restarting')
    releaseRestart()
    await restartPromise
    await h.machine.dispose()
  })
})
