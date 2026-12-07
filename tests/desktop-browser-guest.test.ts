// @vitest-environment jsdom
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { runInThisContext } from 'node:vm'
import { beforeAll, describe, expect, it, vi } from 'vitest'

interface GuestError {
  code: number
  description: string
}

interface GuestState {
  lease: string
  url: string
  title: string
  loading: boolean
  canGoBack: boolean
  canGoForward: boolean
  error: GuestError | null
}

interface FailureEvent {
  isMainFrame: boolean
  errorCode: number
  errorDescription: string
}

const script = readFileSync(resolve(process.cwd(), 'apps/desktop/src-tauri/src/desktop/browser.js.inc'), 'utf8')

let push: (state: GuestState) => void = () => {}

function state(lease: string, overrides: Partial<GuestState> = {}): GuestState {
  return {
    lease,
    url: 'https://a.example',
    title: '',
    loading: false,
    canGoBack: false,
    canGoForward: false,
    error: null,
    ...overrides,
  }
}

function mount(lease: string): HTMLElement {
  const element = document.createElement('webview')
  element.setAttribute('name', lease)
  document.body.append(element)
  return element
}

beforeAll(() => {
  class Observer {
    observe() {}
    disconnect() {}
  }
  Object.assign(globalThis, { ResizeObserver: Observer })
  const ipc = {
    invoke: vi.fn(async () => 7),
    transformCallback: vi.fn((handler: (event: { payload: GuestState }) => void) => {
      push = (next) => {
        handler({ payload: next })
      }
      return 1
    }),
    unregisterCallback: vi.fn(),
    metadata: { currentWebview: { label: 'harness-1' } },
  }
  Object.assign(window, { __TAURI_INTERNALS__: ipc, dshDesktop: undefined })
  vi.spyOn(console, 'error').mockImplementation(() => {})
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  runInThisContext(script)
})

describe('native browser guest element', () => {
  it('reports a main-frame load failure with the code on the event itself', () => {
    const element = mount('browser-1')
    const seen: FailureEvent[] = []
    element.addEventListener('did-fail-load', (event) => {
      seen.push(event as unknown as FailureEvent)
    })
    push(state('browser-1', { loading: true }))
    push(state('browser-1', { error: { code: -105, description: 'ERR_NAME_NOT_RESOLVED' } }))
    expect(seen).toHaveLength(1)
    expect(seen[0]).toMatchObject({ isMainFrame: true, errorCode: -105, errorDescription: 'ERR_NAME_NOT_RESOLVED' })
  })

  it('stays silent while the same failure is reported again', () => {
    const element = mount('browser-2')
    const listener = vi.fn()
    element.addEventListener('did-fail-load', listener)
    const failed = state('browser-2', { error: { code: -102, description: 'ERR_CONNECTION_REFUSED' } })
    push(state('browser-2'))
    push(failed)
    push({ ...failed, title: 'A' })
    expect(listener).toHaveBeenCalledTimes(1)
  })
})
