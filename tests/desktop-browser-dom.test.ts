// @vitest-environment jsdom
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { beforeAll, describe, expect, it, vi } from 'vitest'

const script = readFileSync(path.resolve(process.cwd(), 'apps/desktop/src-tauri/src/desktop/browser.js.inc'), 'utf8')

const invoke = vi.fn(async (command: string) => {
  if (command === 'plugin:event|listen')
    return 7
  return undefined
})

beforeAll(() => {
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  Object.assign(window, {
    __TAURI_INTERNALS__: {
      invoke,
      transformCallback: () => 42,
      unregisterCallback: () => {},
      metadata: { currentWebview: { label: 'harness-1' } },
    },
    ResizeObserver: class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  })
  if (typeof window.requestAnimationFrame !== 'function') {
    window.requestAnimationFrame = ((callback: FrameRequestCallback) =>
      setTimeout(() => callback(Date.now()), 16) as unknown as number) as typeof window.requestAnimationFrame
    window.cancelAnimationFrame = ((handle: number) => clearTimeout(handle)) as typeof window.cancelAnimationFrame
  }
  // eslint-disable-next-line no-new-func -- 在真实 DOM 里执行注入脚本
  new Function(script)()
})

describe('desktop browser guest element in a real DOM', () => {
  it('keeps the host path bridge installed while the guest element registers', () => {
    const bridge = (window as unknown as { __DSH_HOST_PATHS__?: { pathFor: unknown } }).__DSH_HOST_PATHS__
    expect(typeof bridge?.pathFor).toBe('function')
  })

  it('serves the upstream <webview> factory with a native guest element', () => {
    const element = document.createElement('webview') as HTMLElement & { loadURL: (url: string) => Promise<unknown> }
    expect(element.tagName.toLowerCase()).toBe('dsh-webview')
    expect(typeof element.loadURL).toBe('function')
  })

  it('reports bounds once the guest is attached', async () => {
    const element = document.createElement('webview')
    element.setAttribute('name', 'lease-a')
    const ready = new Promise<void>(resolve => element.addEventListener('dom-ready', () => resolve(), { once: true }))
    document.body.append(element)
    await ready
    await vi.waitFor(() => {
      expect(invoke.mock.calls.some(([command]) => command === 'update_browser_guest')).toBe(true)
    })
  })
})
