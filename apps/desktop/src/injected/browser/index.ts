import type { DesktopBrowserBridge, Unsubscribe } from '../tauri-internals'
import type { GuestState } from './guest-element'
import { createEventSubscriber, getTauriInternals, injectedWindow } from '../tauri-internals'
import { installClipboardBridge } from './clipboard'
import { installDropBridge } from './drop'
import { installGuestElement } from './guest-element'
import { installNotificationBridge } from './notification'

interface BrowserOpenPayload {
  lease?: string
  url: string
  seq?: number | null
}

interface BrowserGuestStatePayload extends GuestState {
  lease: string
}

function subscribe<T>(map: Map<string, Set<(value: T) => void>>, lease: string, listener: (value: T) => void): Unsubscribe {
  let set = map.get(lease)
  if (!set) {
    set = new Set()
    map.set(lease, set)
  }
  set.add(listener)
  return () => {
    set.delete(listener)
    if (!set.size)
      map.delete(lease)
  }
}

function fanOut<T>(map: Map<string, Set<(value: T) => void>>, lease: string | undefined, value: T): void {
  for (const listener of [...(map.get(lease ?? '') ?? [])]) {
    try {
      listener(value)
    }
    catch (error) {
      console.error('Desktop browser bridge handler failed', error)
    }
  }
}

function installBrowserBridge(): void {
  const injected = injectedWindow()
  if (window.self !== window.top)
    return
  if (injected.__dshHostPathsInstalled === true)
    return
  injected.__dshHostPathsInstalled = true
  // issue #1651：无 NetworkManager 的宿主会让 Chromium 恒定回报离线且不再派发 online 事件，
  // 核心连接循环会永久等待。本机 Harness 由壳持有，浏览器的网络状态不代表它的可达性。
  if (typeof location !== 'undefined' && location.hostname === '127.0.0.1') {
    try {
      Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => true })
    }
    catch {}
  }

  const ipc = getTauriInternals()
  if (!ipc)
    return
  const tauri = ipc
  installNotificationBridge(tauri)
  const subscribers = createEventSubscriber(tauri)
  const listeners = new Map<string, Set<(url: string) => void>>()
  const stateListeners = new Map<string, Set<(state: GuestState) => void>>()
  const pendingOpen: string[] = []
  const seenOpen = new Set<number>()

  function listenOpen(): Promise<number> {
    return subscribers.subscribe<BrowserOpenPayload>('dsh-browser-open-requested', ({ payload }) => {
      if (payload.lease) {
        fanOut(listeners, payload.lease, payload.url)
        return
      }
      if (payload.seq !== undefined && payload.seq !== null) {
        if (seenOpen.has(payload.seq))
          return
        seenOpen.add(payload.seq)
      }
      if (!listeners.size) {
        tauri.invoke('open_external_url', { url: payload.url }).catch((error: unknown) => {
          console.error('Desktop browser external open failed', error)
          pendingOpen.push(payload.url)
        })
        return
      }
      for (const set of listeners.values()) {
        for (const listener of [...set]) {
          try {
            listener(payload.url)
          }
          catch (error) {
            console.error('Desktop browser bridge handler failed', error)
          }
        }
      }
    })
  }

  function listenGuestState(): Promise<number> {
    return subscribers.subscribe<BrowserGuestStatePayload>('dsh-browser-guest-state', ({ payload }) => {
      fanOut(stateListeners, payload.lease, payload)
    })
  }

  injected.dshDesktop = {
    ...(injected.dshDesktop ?? {}),
    protocolVersion: 1,
    deviceInfo: async () => navigator.userAgent,
    browser: {
      async acquire(workspace: string): Promise<unknown> {
        await listenOpen()
        return tauri.invoke('acquire_browser_guest', { workspace })
      },
      async release(lease: string): Promise<void> {
        await tauri.invoke('release_browser_guest', { lease })
        listeners.delete(lease)
        stateListeners.delete(lease)
      },
      onOpenRequested(lease: string, listener: (url: string) => void): Unsubscribe {
        const unsubscribe = subscribe(listeners, lease, listener)
        for (const url of pendingOpen.splice(0)) {
          try {
            listener(url)
          }
          catch (error) {
            console.error('Desktop browser bridge handler failed', error)
          }
        }
        return unsubscribe
      },
    },
  } satisfies Partial<DesktopBrowserBridge> & Record<string, unknown>

  // Electron 的 <webview> 标签在这里由原生子 WebView2 顶替：元素只报告自己的矩形，
  // 导航与历史全部走 IPC，标签 API 原样转发，页面侧代码无需区分运行时。
  const shellDocument = typeof location !== 'undefined'
    && (location.protocol === 'tauri:' || location.hostname === 'tauri.localhost')
  const customElementsRegistry = (window as unknown as { customElements?: CustomElementRegistry }).customElements
  if (!shellDocument && typeof document !== 'undefined' && customElementsRegistry && !customElementsRegistry.get('dsh-webview')) {
    installGuestElement({
      ipc: tauri,
      listenGuestState,
      subscribeState: (lease, listener) => subscribe(stateListeners, lease, listener),
    })
  }

  if (typeof document === 'undefined' || typeof document.addEventListener !== 'function')
    return

  installDropBridge(tauri)
  installClipboardBridge(tauri, subscribers)
}

installBrowserBridge()
