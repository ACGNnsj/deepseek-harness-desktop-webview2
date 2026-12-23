// @vitest-environment jsdom
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { afterEach, describe, expect, it, vi } from 'vitest'

const scriptPath = resolve(process.cwd(), 'apps/desktop/dist.injected/open_in_app.js')
const originalFetch = window.fetch

interface TestInternals {
  __TAURI_INTERNALS__?: {
    invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown>
  }
}

let runCounter = 0

async function executeScript(): Promise<void> {
  const url = pathToFileURL(scriptPath)
  url.searchParams.set('run', String(++runCounter))
  await import(/* @vite-ignore */ url.href)
}

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
  window.fetch = originalFetch
  delete (window as unknown as TestInternals).__TAURI_INTERNALS__
})

describe('open_in_app injected bridge', () => {
  it('waits up to 40ms for foreground grant before posting and triggers open_in_app on ok response', async () => {
    vi.useFakeTimers()
    const calls: string[] = []
    let resolveAllow: (() => void) | undefined
    const allowGate = new Promise<void>((resolve) => {
      resolveAllow = resolve
    })
    ;(window as unknown as TestInternals).__TAURI_INTERNALS__ = {
      invoke: async (command: string) => {
        calls.push(command)
        if (command === 'allow_foreground_window')
          return allowGate
        return undefined
      },
    }
    const fetchCalls: Array<{ input: unknown, init: unknown }> = []
    window.fetch = ((input: unknown, init?: unknown) => {
      calls.push('fetch')
      fetchCalls.push({ input, init })
      return Promise.resolve({ ok: true })
    }) as unknown as typeof window.fetch

    await executeScript()
    const pending = window.fetch('/api/open-in-app/open', { method: 'POST' })
    await vi.advanceTimersByTimeAsync(39)
    expect(calls).toEqual(['allow_foreground_window'])

    await vi.advanceTimersByTimeAsync(1)
    await pending
    expect(calls).toEqual(['allow_foreground_window', 'fetch', 'open_in_app'])
    expect(fetchCalls).toEqual([{ input: '/api/open-in-app/open', init: { method: 'POST' } }])
    resolveAllow?.()
  })

  it('posts immediately after a fast grant and clears the fallback timer', async () => {
    vi.useFakeTimers()
    const calls: string[] = []
    ;(window as unknown as TestInternals).__TAURI_INTERNALS__ = {
      invoke: async (command: string) => {
        calls.push(command)
        return undefined
      },
    }
    window.fetch = ((input: unknown, init?: unknown) => {
      calls.push('fetch')
      return Promise.resolve({ ok: true, input, init })
    }) as unknown as typeof window.fetch

    await executeScript()
    const pending = window.fetch('/api/open-in-app/open', { method: 'POST' })
    await vi.advanceTimersByTimeAsync(0)
    await pending

    expect(calls).toEqual(['allow_foreground_window', 'fetch', 'open_in_app'])
    expect(vi.getTimerCount()).toBe(0)
  })
})
