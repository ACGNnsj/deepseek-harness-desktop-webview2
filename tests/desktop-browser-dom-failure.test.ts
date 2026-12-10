// @vitest-environment jsdom
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { beforeAll, describe, expect, it, vi } from 'vitest'

const script = readFileSync(path.resolve(process.cwd(), 'apps/desktop/src-tauri/src/desktop/browser.js.inc'), 'utf8')

const error = vi.spyOn(console, 'error').mockImplementation(() => {})
let reported = false

beforeAll(() => {
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  Object.assign(window, {
    __TAURI_INTERNALS__: {
      invoke: async () => undefined,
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
  Object.defineProperty(Object.getPrototypeOf(window.customElements), 'define', { value: () => { throw new Error('registration refused') }, configurable: true, writable: true })
  window.customElements.define = (() => {
    throw new Error('registration refused')
  }) as typeof window.customElements.define
  // eslint-disable-next-line no-new-func -- 在真实 DOM 里执行注入脚本
  new Function(script)()
  reported = error.mock.calls.some(call => call.some(arg => String(arg).includes('guest element failed to install')))
})

describe('desktop browser guest element when registration fails', () => {
  it('keeps the host path bridge installed', () => {
    const bridge = (window as unknown as { __DSH_HOST_PATHS__?: { pathFor: unknown } }).__DSH_HOST_PATHS__
    expect(typeof bridge?.pathFor).toBe('function')
  })

  it('reports the failed installation', () => {
    expect(reported).toBe(true)
  })
})
