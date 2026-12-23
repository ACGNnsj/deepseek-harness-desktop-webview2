(() => {
  if (window.self !== window.top) return
  if (window.__dshHostPathsInstalled === true) return
  window.__dshHostPathsInstalled = true
  // issue #1651：无 NetworkManager 的宿主会让 Chromium 恒定回报离线且不再派发 online 事件，
  // 核心连接循环会永久等待。本机 Harness 由壳持有，浏览器的网络状态不代表它的可达性。
  if (typeof location !== 'undefined' && location.hostname === '127.0.0.1') {
    try { Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => true }) }
    catch {}
  }

  const ipc = window.__TAURI_INTERNALS__
  const listeners = new Map()
  const stateListeners = new Map()
  const subscriptions = new Map()
  const pendingOpen = []
  const seenOpen = new Set()

  function subscription(event, install) {
    if (!subscriptions.has(event)) {
      const handler = ipc.transformCallback(install)
      const pending = ipc.invoke('plugin:event|listen', {
        event,
        target: { kind: 'Webview', label: ipc.metadata.currentWebview.label },
        handler,
      }).catch((error) => {
        ipc.unregisterCallback(handler)
        subscriptions.delete(event)
        throw error
      })
      subscriptions.set(event, pending)
    }
    return subscriptions.get(event)
  }

  function subscribe(map, lease, listener) {
    let set = map.get(lease)
    if (!set) {
      set = new Set()
      map.set(lease, set)
    }
    set.add(listener)
    return () => {
      set.delete(listener)
      if (!set.size) map.delete(lease)
    }
  }

  function fanOut(map, payload, dispatch) {
    for (const listener of [...(map.get(payload.lease) ?? [])]) {
      try { dispatch(listener, payload) }
      catch (error) { console.error('Desktop browser bridge handler failed', error) }
    }
  }

  function listenOpen() {
    return subscription('dsh-browser-open-requested', ({ payload }) => {
      if (payload.lease) {
        fanOut(listeners, payload, (listener, event) => { listener(event.url) })
        return
      }
      if (payload.seq !== undefined && payload.seq !== null) {
        if (seenOpen.has(payload.seq)) return
        seenOpen.add(payload.seq)
      }
      if (!listeners.size) {
        ipc.invoke('open_external_url', { url: payload.url }).catch((error) => {
          console.error('Desktop browser external open failed', error)
          pendingOpen.push(payload.url)
        })
        return
      }
      for (const set of listeners.values()) {
        for (const listener of [...set]) {
          try { listener(payload.url) }
          catch (error) { console.error('Desktop browser bridge handler failed', error) }
        }
      }
    })
  }

  function listenGuestState() {
    return subscription('dsh-browser-guest-state', ({ payload }) => {
      fanOut(stateListeners, payload, (listener, event) => { listener(event) })
    })
  }

  window.dshDesktop = {
    ...window.dshDesktop,
    protocolVersion: 1,
    deviceInfo: async () => navigator.userAgent,
    browser: {
      async acquire(workspace) {
        await listenOpen()
        return ipc.invoke('acquire_browser_guest', { workspace })
      },
      async release(lease) {
        await ipc.invoke('release_browser_guest', { lease })
        listeners.delete(lease)
        stateListeners.delete(lease)
      },
      onOpenRequested(lease, listener) {
        const unsubscribe = subscribe(listeners, lease, listener)
        for (const url of pendingOpen.splice(0)) {
          try { listener(url) }
          catch (error) { console.error('Desktop browser bridge handler failed', error) }
        }
        return unsubscribe
      },
    },
  }

  // Electron 的 <webview> 标签在这里由原生子 WebView2 顶替：元素只报告自己的矩形，
  // 导航与历史全部走 IPC，标签 API 原样转发，页面侧代码无需区分运行时。
  const shellDocument = typeof location !== 'undefined'
    && (location.protocol === 'tauri:' || location.hostname === 'tauri.localhost')
  if (!shellDocument && typeof document !== 'undefined' && window.customElements && !window.customElements.get('dsh-webview')) {
    class NativeBrowserGuest extends HTMLElement {
      #lease = ''
      #state = { url: '', title: '', loading: false, canGoBack: false, canGoForward: false, error: null }
      #observer
      #trackWindow
      #trackDocument
      #frame
      #unsubscribe

      connectedCallback() {
        this.#lease = this.getAttribute('name') || ''
        if (this.#lease === '' || this.#observer !== undefined) return
        void listenGuestState()
        this.#unsubscribe = subscribe(stateListeners, this.#lease, (state) => { this.#apply(state) })
        this.#observer = new ResizeObserver(() => { this.#pushBounds() })
        this.#observer.observe(this)
        this.#trackWindow = () => { this.#pushBounds() }
        window.addEventListener('resize', this.#trackWindow)
        document.addEventListener('scroll', this.#trackWindow, true)
        this.#trackDocument = new MutationObserver(this.#trackWindow)
        this.#trackDocument.observe(document.documentElement, {
          attributes: true, attributeFilter: ['data-dockkit-pointer'],
        })
        this.#pushBounds()
        this.dispatchEvent(new Event('dom-ready'))
      }

      disconnectedCallback() {
        this.#observer?.disconnect()
        this.#observer = undefined
        if (this.#trackWindow) {
          window.removeEventListener('resize', this.#trackWindow)
          document.removeEventListener('scroll', this.#trackWindow, true)
          this.#trackWindow = undefined
        }
        this.#trackDocument?.disconnect()
        this.#trackDocument = undefined
        if (this.#frame !== undefined) cancelAnimationFrame(this.#frame)
        this.#frame = undefined
        this.#unsubscribe?.()
        this.#unsubscribe = undefined
        if (this.#lease !== '') void ipc.invoke('update_browser_guest', {
          lease: this.#lease, x: 0, y: 0, width: 0, height: 0, visible: false,
        }).catch(() => {})
      }

      loadURL(url) {
        if (this.#lease === '') return Promise.reject(new Error('guest is not attached'))
        return ipc.invoke('navigate_browser_guest', { lease: this.#lease, url })
      }

      getURL() { return this.#state.url }
      getTitle() { return this.#state.title }
      canGoBack() { return this.#state.canGoBack }
      canGoForward() { return this.#state.canGoForward }
      isLoading() { return this.#state.loading }
      clearHistory() { void this.#history('clear') }
      goBack() { void this.#history('back') }
      goForward() { void this.#history('forward') }
      reload() { void this.#history('reload') }

      #history(action) {
        if (this.#lease === '') return Promise.resolve()
        return ipc.invoke('browser_guest_history', { lease: this.#lease, action })
          .catch((error) => { console.error('Desktop browser history failed', error) })
      }

      // 拖动停靠手柄时原生子 webview 会盖住指针，页面里那条 pointer-events 规则对它无效。
      #pushBounds() {
        if (this.#lease === '' || this.#frame !== undefined) return
        this.#frame = requestAnimationFrame(() => {
          this.#frame = undefined
          if (this.#lease === '') return
          const rect = this.getBoundingClientRect()
          const dockDragging = document.documentElement.hasAttribute('data-dockkit-pointer')
          const visible = !dockDragging && this.isConnected && rect.width > 0 && rect.height > 0
          void ipc.invoke('update_browser_guest', {
            lease: this.#lease, x: rect.left, y: rect.top, width: rect.width, height: rect.height, visible,
          }).catch((error) => { console.error('Desktop browser bounds failed', error) })
        })
      }

      #emit(name, detail) {
        this.dispatchEvent(Object.assign(new Event(name), detail))
      }

      #apply(state) {
        const previous = this.#state
        this.#state = state
        if (state.loading && !previous.loading) this.#emit('did-start-loading', {})
        if (state.url !== previous.url) {
          this.#emit('did-start-navigation', { url: state.url, isMainFrame: true })
          this.#emit('did-navigate', { url: state.url, isMainFrame: true })
          this.#emit('did-navigate-in-page', { url: state.url, isMainFrame: true })
        }
        if (state.title !== previous.title) this.#emit('page-title-updated', { title: state.title })
        const failure = state.error
        if (failure && failure.code !== previous.error?.code) {
          this.#emit('did-fail-load', {
            isMainFrame: true, errorCode: failure.code, errorDescription: failure.description,
          })
        }
        if (!state.loading && previous.loading) this.#emit('did-stop-loading', {})
      }
    }

    try {
      // 'webview' 不是合法自定义元素名；用 'dsh-webview' 注册，再改写 createElement
      customElements.define('dsh-webview', NativeBrowserGuest)
      const createElement = document.createElement.bind(document)
      document.createElement = function (name, options) {
        const tag = typeof name === 'string' && name.toLowerCase() === 'webview' ? 'dsh-webview' : name
        return createElement(tag, options)
      }
    } catch (error) {
      console.error('[dsh-browser] guest element failed to install', error)
    }
  }

  if (typeof document === 'undefined') return

  const dropPathByFile = new WeakMap()
  const dropDirByFile = new WeakMap()

  function mimeOf(name) {
    const ext = name.includes('.') ? name.slice(name.lastIndexOf('.') + 1).toLowerCase() : ''
    if (ext === 'png') return 'image/png'
    if (ext === 'jpg' || ext === 'jpeg') return 'image/jpeg'
    if (ext === 'gif') return 'image/gif'
    if (ext === 'webp') return 'image/webp'
    if (ext === 'svg') return 'image/svg+xml'
    if (ext === 'bmp') return 'image/bmp'
    if (ext === 'ico') return 'image/x-icon'
    if (ext === 'avif') return 'image/avif'
    return ''
  }

  function bridgeEntries() {
    try {
      const proto = window.DataTransferItem && DataTransferItem.prototype
      const original = proto && proto.webkitGetAsEntry
      if (proto && typeof original === 'function' && !proto.__dshEntryBridge) {
        proto.__dshEntryBridge = true
        proto.webkitGetAsEntry = function () {
          const file = typeof this.getAsFile === 'function' ? this.getAsFile() : null
          if (file && dropDirByFile.has(file)) return { isDirectory: true }
          return original.call(this)
        }
      }
      const probe = new DataTransfer()
      const probeFile = new File([], 'probe')
      dropDirByFile.set(probeFile, true)
      probe.items.add(probeFile)
      const passed = probe.items[0].webkitGetAsEntry()?.isDirectory === true
      dropDirByFile.delete(probeFile)
      console.warn(`[dsh-host-paths] entry bridge ${passed ? 'ready' : 'unavailable'}`)
    } catch {
      console.warn('[dsh-host-paths] entry bridge failed')
    }
  }

  function registerNativeFilePaths(transfer) {
    try {
      for (const item of transfer.items) {
        if (item.kind !== 'file') continue
        const file = typeof item.getAsFile === 'function' ? item.getAsFile() : null
        if (!file || dropPathByFile.has(file)) continue
        const entry = typeof item.webkitGetAsEntry === 'function' ? item.webkitGetAsEntry() : null
        const fullPath = entry && typeof entry.fullPath === 'string' ? entry.fullPath : ''
        if (fullPath) dropPathByFile.set(file, fullPath)
      }
    } catch {}
  }

  window.__dshShellDropAnnounce = async (items) => {
    if (!Array.isArray(items) || items.length === 0) return
    console.warn(`[dsh-host-paths] shell drop: ${items.length}`)
    const transfer = new DataTransfer()
    for (const item of items) {
      if (!item || typeof item.path !== 'string') continue
      const name = item.path.split(/[/\\]/).pop() || item.path
      if (item.isDir) {
        const file = new File([], name, { type: '' })
        dropPathByFile.set(file, item.path)
        dropDirByFile.set(file, true)
        transfer.items.add(file)
        continue
      }
      const type = mimeOf(name)
      if (type.startsWith('image/')) {
        try {
          const internals = window.__TAURI_INTERNALS__
          if (!internals || typeof internals.invoke !== 'function') throw new Error('invoke unavailable')
          const result = await internals.invoke('read_dropped_file_bytes', { path: item.path })
          const bytes = result instanceof ArrayBuffer
            ? new Uint8Array(result)
            : result instanceof Uint8Array
              ? result
              : Array.isArray(result)
                ? new Uint8Array(result)
                : null
          if (!bytes || bytes.byteLength === 0) throw new Error('empty bytes')
          transfer.items.add(new File([bytes], name, { type }))
        } catch (error) {
          console.warn(`[dsh-host-paths] image skipped: ${name} (${error})`)
          void Promise.resolve().then(() => ipc.invoke('show_drop_error', { message: `${name}: ${error}` }))
            .catch((error) => console.error('[dsh-host-paths] drop feedback failed', error))
        }
        continue
      }
      const file = new File([], name, { type })
      dropPathByFile.set(file, item.path)
      transfer.items.add(file)
    }
    if (transfer.files.length === 0) return
    document.dispatchEvent(new DragEvent('drop', { dataTransfer: transfer, bubbles: true, cancelable: true }))
    console.warn(`[dsh-host-paths] synthetic drop: ${transfer.files.length}`)
  }

  bridgeEntries()

  function hostPathFor(file) {
    const known = file ? dropPathByFile.get(file) : undefined
    if (known) return known
    const nativePath = file && typeof file.path === 'string' ? file.path : ''
    return nativePath || ''
  }
  window.__DSH_HOST_PATHS__ = { pathFor: hostPathFor }
  window.webUtils = { getPathForFile: hostPathFor }
  document.addEventListener('drop', (event) => {
    if (event.dataTransfer) registerNativeFilePaths(event.dataTransfer)
  }, true)
  document.addEventListener('paste', (event) => {
    if (event.clipboardData) registerNativeFilePaths(event.clipboardData)
  }, true)
  const ROW_KEY_ATTR = 'data-row-key'
  const POINTER_DRAG_PX = 6
  let rowFlight = null
  let rowDragFrame
  let suppressRowClick = false
  let firingSyntheticDrag = false

  function asDragRow(element) {
    const row = element instanceof Element ? element.closest(`[${ROW_KEY_ATTR}]`) : null
    if (row === null) return null
    const key = row.getAttribute(ROW_KEY_ATTR) ?? ''
    if (!key.startsWith('workspace:') && !key.startsWith('session:')) return null
    if (row.getAttribute('draggable') !== 'true') return null
    return row
  }

  function fireRowDrag(type, row, clientX, clientY, transfer) {
    const event = new DragEvent(type, { bubbles: true, cancelable: true, clientX, clientY })
    Object.defineProperty(event, 'dataTransfer', { value: transfer, configurable: true })
    firingSyntheticDrag = true
    try { row.dispatchEvent(event) } finally { firingSyntheticDrag = false }
  }

  function endRowFlight(target, suppress) {
    if (rowDragFrame !== undefined) cancelAnimationFrame(rowDragFrame)
    rowDragFrame = undefined
    const flight = rowFlight
    rowFlight = null
    document.documentElement.style.userSelect = ''
    document.documentElement.style.cursor = ''
    if (flight === null || flight.transfer === null) return
    if (suppress) suppressRowClick = true
    if (target !== null) fireRowDrag('drop', target, flight.lastX, flight.lastY, flight.transfer)
    fireRowDrag('dragend', flight.source, flight.lastX, flight.lastY, flight.transfer)
  }

  // keep:effect sidebar pointer-drag flight replaces the dead native loop with synthetic DnD
  document.addEventListener('pointerdown', (e) => {
    suppressRowClick = false
    if (e.button !== 0 || !e.isPrimary || e.pointerType !== 'mouse') return
    const target = e.target instanceof Element ? e.target : null
    if (target === null || target.closest('button, a, input, textarea, select, [role="menu"], [role="menuitem"], [contenteditable="true"]') !== null) return
    const row = asDragRow(target)
    if (row === null) return
    rowFlight = { source: row, startX: e.clientX, startY: e.clientY, lastX: e.clientX, lastY: e.clientY, transfer: null }
  })

  window.addEventListener('pointermove', (e) => {
    if (rowFlight === null || !e.isPrimary) return
    rowFlight.lastX = e.clientX
    rowFlight.lastY = e.clientY
    if (Math.hypot(e.clientX - rowFlight.startX, e.clientY - rowFlight.startY) <= POINTER_DRAG_PX) return
    // 高回报率鼠标下每事件都 elementFromPoint 会以回报率强制同步布局：
    // 这里只记坐标，命中测试与 dragover 合批到每帧一次。
    if (rowDragFrame !== undefined) return
    rowDragFrame = requestAnimationFrame(() => {
      rowDragFrame = undefined
      const flight = rowFlight
      if (flight === null) return
      if (flight.transfer === null) {
        flight.transfer = new DataTransfer()
        document.documentElement.style.userSelect = 'none'
        document.documentElement.style.cursor = 'grabbing'
        fireRowDrag('dragstart', flight.source, flight.lastX, flight.lastY, flight.transfer)
      }
      const row = asDragRow(document.elementFromPoint(flight.lastX, flight.lastY))
      if (row !== null) fireRowDrag('dragover', row, flight.lastX, flight.lastY, flight.transfer)
    })
  })

  window.addEventListener('pointerup', (e) => {
    if (rowFlight === null || !e.isPrimary) return
    rowFlight.lastX = e.clientX
    rowFlight.lastY = e.clientY
    endRowFlight(asDragRow(document.elementFromPoint(e.clientX, e.clientY)), true)
  })

  window.addEventListener('pointercancel', () => { endRowFlight(null, false) })

  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') endRowFlight(null, false)
  })

  document.addEventListener('click', (e) => {
    if (!suppressRowClick) return
    suppressRowClick = false
    e.preventDefault()
    e.stopPropagation()
  }, true)

  document.addEventListener('dragstart', (e) => {
    if (firingSyntheticDrag || asDragRow(e.target) === null) return
    e.preventDefault()
    e.stopPropagation()
  }, true)

  let pasteQueue = Promise.resolve()
  let firingSyntheticPaste = false
  function dispatchPaste(target, transfer) {
    const resumed = new ClipboardEvent("paste", { bubbles: true, cancelable: true, composed: true })
    Object.defineProperty(resumed, "clipboardData", { value: transfer, configurable: true })
    firingSyntheticPaste = true
    try { target.dispatchEvent(resumed) } finally { firingSyntheticPaste = false }
  }
  const IMAGE_PASTE_MAX_EDGE = 2560
  const IMAGE_PASTE_QUALITY = 0.88
  async function compactPastedImage(file) {
    if (typeof createImageBitmap !== 'function') return null
    if (!file || typeof file.type !== 'string' || !file.type.startsWith('image/')) return null
    let bitmap = null
    try {
      bitmap = await createImageBitmap(file)
    } catch {
      return null
    }
    const edge = Math.max(bitmap.width, bitmap.height)
    if (edge <= IMAGE_PASTE_MAX_EDGE) {
      if (typeof bitmap.close === 'function') bitmap.close()
      return null
    }
    const scale = IMAGE_PASTE_MAX_EDGE / edge
    const width = Math.max(1, Math.round(bitmap.width * scale))
    const height = Math.max(1, Math.round(bitmap.height * scale))
    const canvas = document.createElement('canvas')
    canvas.width = width
    canvas.height = height
    const context = canvas.getContext('2d')
    if (context === null) {
      if (typeof bitmap.close === 'function') bitmap.close()
      return null
    }
    context.fillStyle = '#ffffff'
    context.fillRect(0, 0, width, height)
    context.drawImage(bitmap, 0, 0, width, height)
    if (typeof bitmap.close === 'function') bitmap.close()
    const blob = await new Promise((resolve) => canvas.toBlob(resolve, 'image/jpeg', IMAGE_PASTE_QUALITY))
    if (blob === null || blob.size >= file.size) return null
    return new File([blob], file.name.replace(/\.[^.]+$/, '') + '.jpg', { type: 'image/jpeg' })
  }
  async function resolvePaste(event) {
    if (firingSyntheticPaste) return
    const source = event.clipboardData
    if (!source) return
    const incoming = [...source.items].filter((item) => item.kind === 'file')
    if (incoming.length === 0) return
    const snaps = []
    for (const item of incoming) {
      let file = null
      try { file = item.getAsFile() } catch { file = null }
      let nativeEntry = null
      try { nativeEntry = typeof item.webkitGetAsEntry === 'function' ? item.webkitGetAsEntry() : null } catch { nativeEntry = null }
      const isDir = nativeEntry !== null && nativeEntry.isDirectory === true
      const name = (file && file.name) || (nativeEntry && nativeEntry.name) || ''
      if (name === '') continue
      if (file === null && !isDir) continue
      snaps.push({ file, name, isDir })
    }
    const target = event.target instanceof Element ? event.target : document.body
    let plain = ''
    let html = ''
    try { plain = source.getData('text/plain') } catch { plain = '' }
    try { html = source.getData('text/html') } catch { html = '' }
    const resume = (transfer) => dispatchPaste(target, transfer)
    event.preventDefault()
    event.stopPropagation()
    const types = Array.from(source.types || [])
    const allImages = snaps.length > 0 && snaps.every((snap) => !snap.isDir && snap.file !== null && typeof snap.file.type === 'string' && snap.file.type.startsWith('image/'))
    let pendingPaths = Promise.resolve([])
    if (!allImages && types.includes('Files')) {
      try { pendingPaths = ipc.invoke('read_clipboard_file_paths') }
      catch (error) { pendingPaths = Promise.reject(error) }
    }
    pendingPaths = pendingPaths.catch((error) => {
      console.warn(`[dsh-host-paths] clipboard paths unavailable: ${error}`)
      return []
    })
    pasteQueue = pasteQueue.then(async () => {
      const listed = await pendingPaths
      const paths = Array.isArray(listed) ? listed : []
      console.info(`[dsh-host-paths] paste snaps=${snaps.length} paths=${paths.length}`)
      const remaining = new Map()
      for (const entry of paths) {
        if (!entry || typeof entry.path !== 'string' || typeof entry.name !== 'string') continue
        const list = remaining.get(entry.name) || []
        list.push(entry)
        remaining.set(entry.name, list)
      }
      const take = (name, isDir) => {
        const list = remaining.get(name)
        if (!list || list.length === 0) return null
        const at = list.findIndex((entry) => (entry.is_dir === true) === isDir)
        if (at === -1) return null
        const found = list.splice(at, 1)[0]
        return found || null
      }
      const transfer = new DataTransfer()
      for (const snap of snaps) {
        const match = take(snap.name, snap.isDir)
        if (match && match.is_dir === true) {
          const vessel = new File([], match.name, { type: '' })
          dropPathByFile.set(vessel, match.path)
          dropDirByFile.set(vessel, true)
          transfer.items.add(vessel)
          continue
        }
        if (snap.file === null) {
          console.warn(`[dsh-host-paths] paste file unresolved: ${snap.name}`)
          continue
        }
        let file = snap.file
        if (match === null) {
          const compact = await compactPastedImage(file)
          if (compact !== null) {
            console.info(`[dsh-host-paths] paste image compacted ${file.size} -> ${compact.size}`)
            file = compact
          }
        }
        if (match) dropPathByFile.set(file, match.path)
        transfer.items.add(file)
      }
      if (plain !== '') transfer.setData('text/plain', plain)
      if (html !== '') transfer.setData('text/html', html)
      if (transfer.files.length === 0 && plain === '' && html === '') {
        return
      }
      resume(transfer)
    }).catch((error) => console.error('[dsh-host-paths] paste failed', error))
    return pasteQueue
  }
  // keep:effect paste takes over file payloads to resolve shell paths before the editor reads them
  document.addEventListener('paste', (event) => { void resolvePaste(event) }, true)
  const NATIVE_IMAGE_PASTE_REFRESH_MS = 400
  let nativeImageClipboard = false
  let nativeImageClipboardCheckedAt = 0
  let nativeImageClipboardRequest = 0
  function refreshNativeImageClipboard(force = false) {
    const now = Date.now()
    if (!force && now - nativeImageClipboardCheckedAt < NATIVE_IMAGE_PASTE_REFRESH_MS) return
    nativeImageClipboardCheckedAt = now
    const request = ++nativeImageClipboardRequest
    ipc.invoke("read_clipboard_native_image_state")
      .then((state) => { if (request === nativeImageClipboardRequest) nativeImageClipboard = state === true })
      .catch(() => { if (request === nativeImageClipboardRequest) nativeImageClipboard = false })
  }
  function refreshNativeImageClipboardAfterCopy() {
    void Promise.resolve().then(() => refreshNativeImageClipboard(true))
  }
  async function deliverNativeImagePaste() {
    const [imageResult, textResult] = await Promise.allSettled([
      ipc.invoke("read_clipboard_paste_image"),
      ipc.invoke("read_clipboard_text"),
    ])
    if (textResult.status === "rejected") {
      console.warn("[dsh-host-paths] native paste text unavailable", textResult.reason)
    }
    if (imageResult.status === "rejected") {
      console.warn("[dsh-host-paths] native paste image unavailable", imageResult.reason)
      return
    }
    const imageBytes = imageResult.value
    const bytes = imageBytes instanceof ArrayBuffer
      ? new Uint8Array(imageBytes)
      : imageBytes instanceof Uint8Array
        ? imageBytes
        : Array.isArray(imageBytes)
          ? new Uint8Array(imageBytes)
          : null
    const text = typeof textResult.value === "string" ? textResult.value : ""
    if (!bytes || bytes.byteLength === 0) {
      if (text === "") return
      const textOnly = new DataTransfer()
      textOnly.setData("text/plain", text)
      const textTarget = document.activeElement instanceof Element ? document.activeElement : document.body
      dispatchPaste(textTarget, textOnly)
      return
    }
    const header = bytes.byteLength >= 8 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4E && bytes[3] === 0x47 && bytes[4] === 0x0D && bytes[5] === 0x0A && bytes[6] === 0x1A && bytes[7] === 0x0A
    const transfer = new DataTransfer()
    transfer.items.add(header ? new File([bytes], "clipboard.png", { type: "image/png" }) : new File([bytes], "clipboard.jpg", { type: "image/jpeg" }))
    if (text !== "") transfer.setData("text/plain", text)
    const target = document.activeElement instanceof Element ? document.activeElement : document.body
    dispatchPaste(target, transfer)
  }
  // keep:effect 剪贴板带图片时由宿主直读原始字节或解码位图，避免浏览器现场转码大图
  document.addEventListener("keydown", (event) => {
    if (!nativeImageClipboard) return
    if (!event.ctrlKey || event.altKey || event.shiftKey) return
    if (event.code !== "KeyV") return
    event.preventDefault()
    void deliverNativeImagePaste()
  }, true)
  document.addEventListener("keyup", (event) => refreshNativeImageClipboard(), true)
  document.addEventListener("pointerdown", (event) => refreshNativeImageClipboard(), true)
  document.addEventListener("copy", refreshNativeImageClipboardAfterCopy, true)
  document.addEventListener("cut", refreshNativeImageClipboardAfterCopy, true)
  document.addEventListener("visibilitychange", () => refreshNativeImageClipboard())
  window.addEventListener("focus", () => refreshNativeImageClipboard())
})()
