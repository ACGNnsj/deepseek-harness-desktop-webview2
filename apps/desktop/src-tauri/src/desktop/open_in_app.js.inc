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
    let pathPromise = Promise.resolve(undefined)
    try {
      if (typeof init?.body === 'string') {
        pathPromise = Promise.resolve(JSON.parse(init.body)?.path)
      }
      else if (input instanceof Request) {
        pathPromise = input.clone().text()
          .then((text) => { try { return JSON.parse(text)?.path } catch { return undefined } })
          .catch(() => undefined)
      }
    } catch {
      pathPromise = Promise.resolve(undefined)
    }
    // 请求发出前先放权：Core 随后 spawn 的目标应用窗口才能合法置顶到 DSH 之上，
    // 不必等 fetch 返回；窗口让位（minimize）仍在受理成功后由 open_in_app 做。
    ipc.invoke('allow_foreground_window').catch((error) => console.warn('[open-in-app] foreground allow failed', error))
    return platformFetch.apply(this, arguments).then(async (response) => {
      if (response.ok) {
        const path = await pathPromise
        ipc.invoke('open_in_app', { path: typeof path === 'string' ? path : null })
          .catch((error) => console.warn('[open-in-app] failed', error))
      }
      return response
    })
  }
})()