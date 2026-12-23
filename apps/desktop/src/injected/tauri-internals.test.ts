import type { TauriEvent, TauriInternals } from './tauri-internals'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createEventSubscriber, getTauriInternals, injectedWindow, normalizeBytes } from './tauri-internals'

interface RecordedInvoke {
  command: string
  args?: Record<string, unknown>
}

function createIpc(handler?: (command: string, args?: Record<string, unknown>) => Promise<unknown>) {
  const calls: RecordedInvoke[] = []
  const callbacks = new Map<number, (event: TauriEvent) => void>()
  let nextId = 1
  const unregisterCallback = vi.fn((id: number) => {
    callbacks.delete(id)
  })
  const ipc: TauriInternals = {
    metadata: { currentWebview: { label: 'harness-1' } },
    invoke: async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
      calls.push({ command, args })
      const result = handler ? await handler(command, args) : undefined
      return result as T
    },
    transformCallback: <T>(callback: (event: TauriEvent<T>) => void): number => {
      const id = nextId++
      callbacks.set(id, callback as unknown as (event: TauriEvent) => void)
      return id
    },
    unregisterCallback,
  }
  return { ipc, calls, callbacks, unregisterCallback }
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('createEventSubscriber', () => {
  it('registers one callback per event, reuses the pending listen, and forwards payloads', async () => {
    const { ipc, calls, callbacks } = createIpc(async command => command === 'plugin:event|listen' ? 17 : undefined)
    const subscriber = createEventSubscriber(ipc)
    const listener = vi.fn()
    const first = subscriber.subscribe<{ url: string }>('open-requested', listener)
    const second = subscriber.subscribe('open-requested', listener)

    expect(second).toBe(first)
    await expect(first).resolves.toBe(17)
    expect(calls).toEqual([{
      command: 'plugin:event|listen',
      args: {
        event: 'open-requested',
        target: { kind: 'Webview', label: 'harness-1' },
        handler: 1,
      },
    }])
    const callback = callbacks.get(1)
    if (!callback)
      throw new Error('callback not registered')
    const event = { event: 'open-requested', id: 1, payload: { url: 'https://example.test' } }
    callback(event)
    expect(listener).toHaveBeenCalledExactlyOnceWith(event)
  })

  it('unregisters the callback and clears cache after listen rejection so retry gets a fresh handler', async () => {
    let attempts = 0
    const { ipc, callbacks, unregisterCallback } = createIpc(async (command) => {
      if (command !== 'plugin:event|listen')
        return undefined
      attempts += 1
      if (attempts === 1)
        throw new Error('listen denied')
      return 9
    })
    const subscriber = createEventSubscriber(ipc)
    const listener = vi.fn()
    const first = subscriber.subscribe('boot', listener)

    await expect(first).rejects.toThrow('listen denied')
    expect(unregisterCallback).toHaveBeenCalledExactlyOnceWith(1)
    expect(callbacks.has(1)).toBe(false)

    const retry = subscriber.subscribe('boot', listener)
    expect(retry).not.toBe(first)
    await expect(retry).resolves.toBe(9)
    expect(attempts).toBe(2)
    expect(callbacks.has(2)).toBe(true)
  })
})

describe('injectedWindow and normalizeBytes', () => {
  it('reads internals from the injected window view', () => {
    const { ipc } = createIpc()
    const host = { __TAURI_INTERNALS__: ipc }
    vi.stubGlobal('window', host)

    expect(injectedWindow()).toBe(host)
    expect(getTauriInternals()).toBe(ipc)
  })

  it('normalizes the IPC byte shapes accepted by the injected bridges', () => {
    const buffer = new Uint8Array([1, 2]).buffer
    const fromBuffer = normalizeBytes(buffer)
    expect(fromBuffer).toBeInstanceOf(Uint8Array)
    expect(Array.from(fromBuffer ?? [])).toEqual([1, 2])

    const view = new Uint8Array([3, 4])
    expect(normalizeBytes(view)).toBe(view)

    const fromArray = normalizeBytes([5, 6])
    expect(Array.from(fromArray ?? [])).toEqual([5, 6])
    expect(normalizeBytes(null)).toBeNull()
    expect(normalizeBytes({})).toBeNull()
  })
})
