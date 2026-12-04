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
    let path
    try {
      path = JSON.parse(typeof init?.body === 'string' ? init.body : '')?.path
    } catch {
      path = undefined
    }
    return platformFetch.apply(this, arguments).then((response) => {
      if (response.ok) ipc.invoke('open_in_app', { path: typeof path === 'string' ? path : null }).catch(() => {})
      return response
    })
  }
})()