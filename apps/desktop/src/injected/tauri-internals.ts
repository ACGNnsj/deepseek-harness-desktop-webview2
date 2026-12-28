export interface TauriEvent<T = unknown> {
  event: string
  id: number
  payload: T
}

export type TauriEventCallback<T = unknown> = (event: TauriEvent<T>) => void

export interface TauriInternals {
  metadata: {
    currentWebview: {
      label: string
    }
  }
  invoke: <T = unknown>(command: string, args?: Record<string, unknown>) => Promise<T>
  transformCallback: <T = unknown>(callback: TauriEventCallback<T>, once?: boolean) => number
  unregisterCallback: (id: number) => void
}

export type Unsubscribe = () => void

export interface EventSubscriber {
  subscribe: <T>(event: string, install: TauriEventCallback<T>) => Promise<number>
}

export interface ShellDropAnnounceItem {
  path?: unknown
  isDir?: unknown
}

export interface DesktopBrowserBridge {
  protocolVersion: number
  deviceInfo: () => Promise<string>
  browser: {
    acquire: (workspace: string) => Promise<unknown>
    release: (lease: string) => Promise<void>
    onOpenRequested: (lease: string, listener: (url: string) => void) => Unsubscribe
  }
}

export interface InjectedWindow {
  __TAURI_INTERNALS__?: TauriInternals
  __DSH_NOTIFICATIONS_AVAILABLE__?: boolean
  Notification?: unknown
  __DSH_SHELL__?: {
    window?: string
    guest?: string
  }
  __dshHostPathsInstalled?: boolean
  __dshShellDropAnnounce?: (items: ShellDropAnnounceItem[]) => Promise<void>
  __DSH_HOST_PATHS__?: {
    pathFor: (file: File | null) => string
  }
  webUtils?: {
    getPathForFile: (file: File | null) => string
  }
  dshDesktop?: Record<string, unknown>
}

export function injectedWindow(): InjectedWindow {
  return window as unknown as InjectedWindow
}

export function getTauriInternals(): TauriInternals | undefined {
  return injectedWindow().__TAURI_INTERNALS__
}

export function normalizeBytes(value: unknown): Uint8Array<ArrayBuffer> | null {
  if (value instanceof ArrayBuffer)
    return new Uint8Array(value)
  if (value instanceof Uint8Array)
    return value as Uint8Array<ArrayBuffer>
  if (Array.isArray(value))
    return new Uint8Array(value)
  return null
}

export function createEventSubscriber(ipc: TauriInternals): EventSubscriber {
  const subscriptions = new Map<string, Promise<number>>()

  function subscribe<T>(event: string, install: TauriEventCallback<T>): Promise<number> {
    const existing = subscriptions.get(event)
    if (existing !== undefined)
      return existing
    const handler = ipc.transformCallback(install)
    const pending = ipc.invoke<number>('plugin:event|listen', {
      event,
      target: { kind: 'Webview', label: ipc.metadata.currentWebview.label },
      handler,
    }).catch((error: unknown) => {
      ipc.unregisterCallback(handler)
      subscriptions.delete(event)
      throw error
    })
    subscriptions.set(event, pending)
    return pending
  }

  return { subscribe }
}
