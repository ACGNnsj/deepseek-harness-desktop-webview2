import type { TauriInternals, Unsubscribe } from '../tauri-internals'

export interface GuestError {
  code: number
  description: string
}

export interface GuestState {
  url: string
  title: string
  loading: boolean
  canGoBack: boolean
  canGoForward: boolean
  error: GuestError | null
}

interface GuestBounds {
  x: number
  y: number
  width: number
  height: number
  visible: boolean
  sx: number
  sy: number
  dpr: number
}

export interface GuestElementOptions {
  ipc: TauriInternals
  listenGuestState: () => Promise<unknown>
  subscribeState: (lease: string, listener: (state: GuestState) => void) => Unsubscribe
}

export function installGuestElement(options: GuestElementOptions): void {
  const { ipc, listenGuestState, subscribeState } = options

  class NativeBrowserGuest extends HTMLElement {
    #lease = ''
    #state: GuestState = { url: '', title: '', loading: false, canGoBack: false, canGoForward: false, error: null }
    #observer: ResizeObserver | undefined
    #trackWindow: (() => void) | undefined
    #trackScroll: ((event: Event) => void) | undefined
    #trackDocument: MutationObserver | undefined
    #frame: number | undefined
    #lastBounds: GuestBounds | null = null
    #sentBounds: GuestBounds | null = null
    #boundsInFlight = false
    #unsubscribe: Unsubscribe | undefined

    connectedCallback(): void {
      this.#lease = this.getAttribute('name') || ''
      if (this.#lease === '' || this.#observer !== undefined)
        return
      void listenGuestState()
      this.#unsubscribe = subscribeState(this.#lease, (state) => {
        this.#apply(state)
      })
      this.#observer = new ResizeObserver(() => {
        this.#pushBounds()
      })
      this.#observer.observe(this)
      const trackWindow = (): void => {
        this.#pushBounds()
      }
      this.#trackWindow = trackWindow
      // 只跟随窗口自身布局相关的滚动：页面内任意区域滚动不影响子 webview 矩形，
      // 全局捕获每次都 getBoundingClientRect 回流纯属浪费。
      const trackScroll = (event: Event): void => {
        const target = event.target
        if (target === document || target === window || (target instanceof Node && target.contains(this))) {
          this.#pushBounds()
        }
      }
      this.#trackScroll = trackScroll
      window.addEventListener('resize', trackWindow)
      document.addEventListener('scroll', trackScroll, true)
      this.#trackDocument = new MutationObserver(trackWindow)
      this.#trackDocument.observe(document.documentElement, {
        attributes: true,
        attributeFilter: ['data-dockkit-pointer', 'data-dsh-shell-overlay'],
      })
      this.#pushBounds()
      this.dispatchEvent(new Event('dom-ready'))
    }

    disconnectedCallback(): void {
      this.#observer?.disconnect()
      this.#observer = undefined
      if (this.#trackWindow) {
        window.removeEventListener('resize', this.#trackWindow)
      }
      if (this.#trackScroll) {
        document.removeEventListener('scroll', this.#trackScroll, true)
      }
      this.#trackWindow = undefined
      this.#trackScroll = undefined
      this.#trackDocument?.disconnect()
      this.#trackDocument = undefined
      if (this.#frame !== undefined)
        cancelAnimationFrame(this.#frame)
      this.#frame = undefined
      this.#unsubscribe?.()
      this.#unsubscribe = undefined
      if (this.#lease !== '') {
        // 隐藏也走单飞队列：在途的可见更新完成后才发隐藏，避免并发 IPC 乱序又把它显示出来。
        this.#lastBounds = { x: 0, y: 0, width: 0, height: 0, visible: false, sx: 0, sy: 0, dpr: 1 }
        this.#drainBounds()
      }
    }

    loadURL(url: string): Promise<unknown> {
      if (this.#lease === '')
        return Promise.reject(new Error('guest is not attached'))
      return ipc.invoke('navigate_browser_guest', { lease: this.#lease, url })
    }

    getURL(): string { return this.#state.url }
    getTitle(): string { return this.#state.title }
    canGoBack(): boolean { return this.#state.canGoBack }
    canGoForward(): boolean { return this.#state.canGoForward }
    isLoading(): boolean { return this.#state.loading }
    clearHistory(): void { void this.#history('clear') }
    goBack(): void { void this.#history('back') }
    goForward(): void { void this.#history('forward') }
    reload(): void { void this.#history('reload') }

    #history(action: 'clear' | 'back' | 'forward' | 'reload'): Promise<unknown> {
      if (this.#lease === '')
        return Promise.resolve()
      return ipc.invoke('browser_guest_history', { lease: this.#lease, action })
        .catch((error: unknown) => { console.error('Desktop browser history failed', error) })
    }

    // 拖动停靠手柄时原生子 webview 会盖住指针，页面里那条 pointer-events 规则对它无效。
    #pushBounds(): void {
      if (this.#lease === '' || this.#frame !== undefined)
        return
      this.#frame = requestAnimationFrame(() => {
        this.#frame = undefined
        if (this.#lease === '')
          return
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
    #drainBounds(): void {
      if (this.#boundsInFlight || this.#lease === '')
        return
      const next = this.#lastBounds
      if (next === null || next === this.#sentBounds)
        return
      this.#boundsInFlight = true
      this.#sentBounds = next
      const lease = this.#lease
      void ipc.invoke('update_browser_guest', {
        lease,
        x: next.x,
        y: next.y,
        width: next.width,
        height: next.height,
        visible: next.visible,
      }).catch((error: unknown) => {
        // IPC 失败时回滚乐观记录（且仅当没有更新的 bounds 已覆盖它时），
        // 否则同坐标重试会被脏检查永远挡掉、原生子视图停在旧矩形。
        if (this.#sentBounds === next)
          this.#sentBounds = null
        if (this.#lastBounds === next)
          this.#lastBounds = null
        console.error('Desktop browser bounds failed', error)
      }).finally(() => {
        this.#boundsInFlight = false
        // 在途期间又变了（或上一条失败回滚）就补发最新目标。
        if (this.#lastBounds !== null && this.#lastBounds !== this.#sentBounds)
          this.#drainBounds()
      })
    }

    #emit(name: string, detail: Record<string, unknown>): void {
      this.dispatchEvent(Object.assign(new Event(name), detail))
    }

    #apply(state: GuestState): void {
      const previous = this.#state
      this.#state = state
      if (state.loading && !previous.loading)
        this.#emit('did-start-loading', {})
      if (state.url !== previous.url) {
        this.#emit('did-start-navigation', { url: state.url, isMainFrame: true })
        this.#emit('did-navigate', { url: state.url, isMainFrame: true })
        this.#emit('did-navigate-in-page', { url: state.url, isMainFrame: true })
      }
      if (state.title !== previous.title)
        this.#emit('page-title-updated', { title: state.title })
      const failure = state.error
      if (failure && failure.code !== previous.error?.code) {
        this.#emit('did-fail-load', {
          isMainFrame: true,
          errorCode: failure.code,
          errorDescription: failure.description,
        })
      }
      if (!state.loading && previous.loading)
        this.#emit('did-stop-loading', {})
    }
  }

  try {
    // 'webview' 不是合法自定义元素名；用 'dsh-webview' 注册，再改写 createElement
    customElements.define('dsh-webview', NativeBrowserGuest)
    // nosemgrep -- re-point document.createElement('webview') to the custom element; no HTML is parsed
    const documentBridge = document as unknown as {
      createElement: (name: string, options?: ElementCreationOptions) => HTMLElement
    }
    const createElement = documentBridge.createElement.bind(document)
    documentBridge.createElement = (name: string, options?: ElementCreationOptions): HTMLElement => {
      const tag = typeof name === 'string' && name.toLowerCase() === 'webview' ? 'dsh-webview' : name
      return createElement(tag, options)
    }
  }
  catch (error) {
    console.error('[dsh-browser] guest element failed to install', error)
  }
}
