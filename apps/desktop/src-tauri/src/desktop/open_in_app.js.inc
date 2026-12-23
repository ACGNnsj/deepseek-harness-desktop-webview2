(() => {
  const ipc = window.__TAURI_INTERNALS__
  if (!ipc) return
  const ROUTE = '/api/open-in-app/open'
  const platformFetch = window.fetch
  window.fetch = function (input, init) {
    const raw = typeof input === 'string' || input instanceof URL ? String(input) : input?.url
    let url
    try {
      url = new URL(raw, location.href)
    } catch {
      return platformFetch.apply(this, arguments)
    }
    if (url.origin !== location.origin || url.pathname !== ROUTE) return platformFetch.apply(this, arguments)
    const method = (input instanceof Request ? input.method : init?.method ?? 'GET').toUpperCase()
    if (method !== 'POST') return platformFetch.apply(this, arguments)
    // 请求发出前先放权：Core 随后 spawn 的目标应用窗口才能合法置顶到 DSH 之上，
    // 不必等 fetch 返回；窗口让位（minimize）仍在受理成功后由 open_in_app 做。
    // 放权与 fetch 不能纯并行：本机 127.0.0.1 的 HTTP 偶尔比 Tauri IPC 先到 Core，
    // 最多等放权 40ms（正常 1-2ms 就返回）再发请求——这是时序收敛而非硬保证：
    // IPC 若超过 40ms 仍按时发车（best-effort），计时器在 IPC 回落时清掉。
    let allowTimer
    const foregroundAllowed = Promise.race([
      ipc.invoke('allow_foreground_window')
        .catch((error) => console.warn('[open-in-app] foreground allow failed', error))
        .finally(() => clearTimeout(allowTimer)),
      new Promise((resolve) => { allowTimer = setTimeout(resolve, 40) }),
    ])
    return foregroundAllowed.then(() => platformFetch.apply(this, arguments)).then((response) => {
      if (response.ok) {
        ipc.invoke('open_in_app')
          .catch((error) => console.warn('[open-in-app] failed', error))
      }
      return response
    })
  }
})()