import { getTauriInternals } from '../tauri-internals'

const OPEN_IN_APP_ROUTE = '/api/open-in-app/open'
const FOREGROUND_GRANT_TIMEOUT_MS = 40

function installOpenInAppBridge(): void {
  const host = window as Window & { __dshOpenInAppInstalled?: boolean }
  if (host.__dshOpenInAppInstalled === true)
    return
  const ipc = getTauriInternals()
  if (!ipc)
    return
  host.__dshOpenInAppInstalled = true
  const platformFetch = window.fetch
  window.fetch = function (this: Window, ...args: [input: RequestInfo | URL, init?: RequestInit]): Promise<Response> {
    const [input, init] = args
    const raw = typeof input === 'string' || input instanceof URL ? String(input) : (input as Request | null | undefined)?.url
    let url: URL
    try {
      url = new URL(String(raw), location.href)
    }
    catch {
      return platformFetch.apply(this, args)
    }
    if (url.origin !== location.origin || url.pathname !== OPEN_IN_APP_ROUTE)
      return platformFetch.apply(this, args)
    const method = (input instanceof Request ? input.method : init?.method ?? 'GET').toUpperCase()
    if (method !== 'POST')
      return platformFetch.apply(this, args)
    // 请求发出前先放权：Core 随后 spawn 的目标应用窗口才能合法置顶到 DSH 之上，
    // 不必等 fetch 返回；窗口让位（minimize）仍在受理成功后由 open_in_app 做。
    // 放权与 fetch 不能纯并行：本机 127.0.0.1 的 HTTP 偶尔比 Tauri IPC 先到 Core，
    // 最多等放权 40ms（正常 1-2ms 就返回）再发请求——这是时序收敛而非硬保证：
    // IPC 若超过 40ms 仍按时发车（best-effort），计时器在 IPC 回落时清掉。
    let allowTimer: ReturnType<typeof setTimeout> | undefined
    const foregroundAllowed = Promise.race([
      ipc.invoke('allow_foreground_window')
        .catch((error: unknown) => {
          console.warn('[open-in-app] foreground allow failed', error)
        })
        .finally(() => {
          if (allowTimer !== undefined)
            clearTimeout(allowTimer)
        }),
      new Promise<void>((resolve) => {
        allowTimer = setTimeout(resolve, FOREGROUND_GRANT_TIMEOUT_MS)
      }),
    ])
    return foregroundAllowed.then(() => platformFetch.apply(this, args)).then((response) => {
      if (response.ok) {
        ipc.invoke('open_in_app')
          .catch((error: unknown) => {
            console.warn('[open-in-app] failed', error)
          })
      }
      return response
    })
  }
}

installOpenInAppBridge()
