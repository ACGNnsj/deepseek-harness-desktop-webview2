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
      #trackScroll
      #trackDocument
      #frame
      #lastBounds = null
      #sentBounds = null
      #boundsInFlight = false
      #unsubscribe

      connectedCallback() {
        this.#lease = this.getAttribute('name') || ''
        if (this.#lease === '' || this.#observer !== undefined) return
        void listenGuestState()
        this.#unsubscribe = subscribe(stateListeners, this.#lease, (state) => { this.#apply(state) })
        this.#observer = new ResizeObserver(() => { this.#pushBounds() })
        this.#observer.observe(this)
        this.#trackWindow = () => { this.#pushBounds() }
        // 只跟随窗口自身布局相关的滚动：页面内任意区域滚动不影响子 webview 矩形，
        // 全局捕获每次都 getBoundingClientRect 回流纯属浪费。
        this.#trackScroll = (event) => {
          const target = event.target
          if (target === document || target === window || (target instanceof Node && target.contains(this))) {
            this.#pushBounds()
          }
        }
        window.addEventListener('resize', this.#trackWindow)
        document.addEventListener('scroll', this.#trackScroll, true)
        this.#trackDocument = new MutationObserver(this.#trackWindow)
        this.#trackDocument.observe(document.documentElement, {
          attributes: true, attributeFilter: ['data-dockkit-pointer', 'data-dsh-shell-overlay'],
        })
        this.#pushBounds()
        this.dispatchEvent(new Event('dom-ready'))
      }

      disconnectedCallback() {
        this.#observer?.disconnect()
        this.#observer = undefined
        if (this.#trackWindow) {
          window.removeEventListener('resize', this.#trackWindow)
          document.removeEventListener('scroll', this.#trackScroll, true)
          this.#trackWindow = undefined
          this.#trackScroll = undefined
        }
        this.#trackDocument?.disconnect()
        this.#trackDocument = undefined
        if (this.#frame !== undefined) cancelAnimationFrame(this.#frame)
        this.#frame = undefined
        this.#unsubscribe?.()
        this.#unsubscribe = undefined
        if (this.#lease !== '') {
          // 隐藏也走单飞队列：在途的可见更新完成后才发隐藏，避免并发 IPC 乱序又把它显示出来。
          this.#lastBounds = { x: 0, y: 0, width: 0, height: 0, visible: false, sx: 0, sy: 0, dpr: 1 }
          this.#drainBounds()
        }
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
          // 壳层弹窗打开期间原生子视图必须自隐：独立 HWND 会穿透盖住弹窗。
          const shellOverlay = document.documentElement.hasAttribute('data-dsh-shell-overlay')
          const visible = !dockDragging && !shellOverlay && this.isConnected && rect.width > 0 && rect.height > 0
          // 坐标脏检查：subpixel 抖动下限量化到 0.5，未变化就不发 IPC、不打断合成器。
          const x = Math.round(rect.left * 2) / 2
          const y = Math.round(rect.top * 2) / 2
          const width = Math.round(rect.width * 2) / 2
          const height = Math.round(rect.height * 2) / 2
          // 脏检查键须含窗口屏幕位置与 DPR：CSS 矩形不变但窗口跨屏/改缩放时，
          // Rust 侧按逻辑矩形（含 zoom 与宿主偏移）比较才能发现变化；
          // 只比 CSS 会把这类变化挡在 JS 门外永远到不了 Rust。
          const sx = window.screenX
          const sy = window.screenY
          const dpr = window.devicePixelRatio
          const prev = this.#lastBounds
          if (prev && prev.x === x && prev.y === y && prev.width === width && prev.height === height && prev.visible === visible && prev.sx === sx && prev.sy === sy && prev.dpr === dpr) {
            return
          }
          const next = { x, y, width, height, visible, sx, sy, dpr }
          this.#lastBounds = next
          this.#drainBounds()
        })
      }

      // 单飞发送：同一时刻只允许一条 update_browser_guest 在途，期间最新的矩形只记在
      // #lastBounds，待当前 IPC 落定后再发；连续缩放/拖拽不会堆积并发 IPC，后发必定
      // 后到，不会被较早请求的晚到完成把子视图写回旧坐标。
      #drainBounds() {
        if (this.#boundsInFlight || this.#lease === '') return
        const next = this.#lastBounds
        if (next === null || next === this.#sentBounds) return
        this.#boundsInFlight = true
        this.#sentBounds = next
        const lease = this.#lease
        void ipc.invoke('update_browser_guest', {
          lease, x: next.x, y: next.y, width: next.width, height: next.height, visible: next.visible,
        }).catch((error) => {
          // IPC 失败时回滚乐观记录（且仅当没有更新的 bounds 已覆盖它时），
          // 否则同坐标重试会被脏检查永远挡掉、原生子视图停在旧矩形。
          if (this.#sentBounds === next) this.#sentBounds = null
          if (this.#lastBounds === next) this.#lastBounds = null
          console.error('Desktop browser bounds failed', error)
        }).finally(() => {
          this.#boundsInFlight = false
          // 在途期间又变了（或上一条失败回滚）就补发最新目标。
          if (this.#lastBounds !== null && this.#lastBounds !== this.#sentBounds) this.#drainBounds()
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
    // 图片字节并发读取（Promise.all 保序），目录与普通文件仍同步登记路径。
    const reads = items.map(async (item) => {
      if (!item || typeof item.path !== 'string') return null
      const name = item.path.split(/[/\\]/).pop() || item.path
      if (item.isDir) {
        const file = new File([], name, { type: '' })
        dropPathByFile.set(file, item.path)
        dropDirByFile.set(file, true)
        return file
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
          return new File([bytes], name, { type })
        } catch (error) {
          console.warn(`[dsh-host-paths] image skipped: ${name} (${error})`)
          void Promise.resolve().then(() => ipc.invoke('show_drop_error', { message: `${name}: ${error}` }))
            .catch((error) => console.error('[dsh-host-paths] drop feedback failed', error))
          return null
        }
      }
      const file = new File([], name, { type })
      dropPathByFile.set(file, item.path)
      return file
    })
    for (const file of await Promise.all(reads)) {
      if (file !== null) transfer.items.add(file)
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

  // 切窗（Alt+Tab / 原生拖拽触发）时收不到 pointerup：失焦即收尾，
  // 避免 rowFlight 与 grabbing 光标/userSelect 残留卡住直到按 Esc。
  window.addEventListener('blur', () => { endRowFlight(null, false) })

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
    // 不按体积跳过解码：纯色/高压缩截图可几百 KB 却有 4000+ 边长，边长上限必须以解码尺寸为准。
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
      // 先同步规划（take 顺序敏感），再并行压缩多图，最后按原序组装。
      const planned = []
      for (const snap of snaps) {
        const match = take(snap.name, snap.isDir)
        if (match && match.is_dir === true) {
          planned.push({ file: null, match, isDir: true })
          continue
        }
        if (snap.file === null) {
          console.warn(`[dsh-host-paths] paste file unresolved: ${snap.name}`)
          continue
        }
        planned.push({ file: snap.file, match, isDir: false })
      }
      const compacted = await Promise.all(planned.map(async (entry) => {
        if (entry.isDir || entry.match !== null) return null
        const compact = await compactPastedImage(entry.file)
        if (compact !== null) {
          console.info(`[dsh-host-paths] paste image compacted ${entry.file.size} -> ${compact.size}`)
        }
        return compact
      }))
      planned.forEach((entry, index) => {
        if (entry.isDir) {
          const vessel = new File([], entry.match.name, { type: '' })
          dropPathByFile.set(vessel, entry.match.path)
          dropDirByFile.set(vessel, true)
          transfer.items.add(vessel)
          return
        }
        const file = compacted[index] !== null ? compacted[index] : entry.file
        if (entry.match) dropPathByFile.set(file, entry.match.path)
        transfer.items.add(file)
      })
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
  // 系统剪贴板变更由宿主 Win32 监听主动推送（子 WebView/剪贴板工具里的复制同样触发），
  // 状态不再依赖 focus/copy 刷新而过期；推送缺席的平台仍走下面的探测刷新。
  const clipboardStateReady = subscription('clipboard-image-state', ({ payload }) => {
    // 推送即最新真相：递增请求号让在途探测的旧响应失效，不能覆盖推送状态。
    nativeImageClipboardRequest += 1
    nativeImageClipboard = payload === true
  }).catch((error) => console.warn('[dsh-host-paths] clipboard state subscription failed', error))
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
  // 订阅注册完成（或失败）后才发启动探测：冷启动窗口已聚焦、不会再触发 focus，
  // 这次探测同步初始状态并拉起宿主 Win32 监听线程（见 clipboard.rs）；先探测的话，
  // 「读取后、注册前」的剪贴板变更没有监听器会丢。订阅失败也照常探测并拉起监听。
  void clipboardStateReady.then(() => refreshNativeImageClipboard(true))
  function refreshNativeImageClipboardAfterCopy() {
    void Promise.resolve().then(() => refreshNativeImageClipboard(true))
  }
  async function deliverNativeImagePaste() {
    // 串行先图后文：Windows 剪贴板是全局单锁，并发 OpenClipboard 互抢只会等待/失败；
    // 文本读取本身毫秒级，串行总时延不比并发差（并发时它也要等图读完锁）。
    let imageResult = null
    let imageError = null
    try { imageResult = await ipc.invoke("read_clipboard_paste_image") }
    catch (error) { imageError = error }
    let textResult = ""
    try { textResult = await ipc.invoke("read_clipboard_text") || "" }
    catch (error) {
      console.warn("[dsh-host-paths] native paste text unavailable", error)
    }
    if (imageError !== null) {
      console.warn("[dsh-host-paths] native paste image unavailable", imageError)
      return
    }
    const imageBytes = imageResult
    const bytes = imageBytes instanceof ArrayBuffer
      ? new Uint8Array(imageBytes)
      : imageBytes instanceof Uint8Array
        ? imageBytes
        : Array.isArray(imageBytes)
          ? new Uint8Array(imageBytes)
          : null
    const text = typeof textResult === "string" ? textResult : ""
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
  let nativePasteInFlight = false
  document.addEventListener("keydown", (event) => {
    if (!nativeImageClipboard) return
    if (!event.ctrlKey || event.altKey || event.shiftKey) return
    if (event.code !== "KeyV") return
    // 先压掉默认粘贴再谈跳过：repeat 与在途第二击若漏到浏览器原生 paste，
    // 会走 resolvePaste 的慢速转码路径并可能重复派发。
    event.preventDefault()
    if (event.repeat || nativePasteInFlight) return
    nativePasteInFlight = true
    void deliverNativeImagePaste().finally(() => { nativePasteInFlight = false })
  }, true)
  // 不再监听 keyup/pointerdown 高频轮询剪贴板状态：外部截图工具切回窗口必触发
  // focus，应用内复制必触发 copy，探测 IPC 只在这些节点点发生。
  document.addEventListener("copy", refreshNativeImageClipboardAfterCopy, true)
  document.addEventListener("cut", refreshNativeImageClipboardAfterCopy, true)
  document.addEventListener("visibilitychange", () => refreshNativeImageClipboard())
  window.addEventListener("focus", () => refreshNativeImageClipboard())
})()
