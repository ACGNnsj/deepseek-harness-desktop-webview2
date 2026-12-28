import type { EventSubscriber, TauriInternals } from '../tauri-internals'
import { normalizeBytes } from '../tauri-internals'
import { dispatchSyntheticPaste } from './drop'

const NATIVE_IMAGE_PASTE_REFRESH_MS = 400

export function installClipboardBridge(ipc: TauriInternals, subscriber: EventSubscriber): void {
  let nativeImageClipboard = false
  let nativeImageClipboardCheckedAt = 0
  let nativeImageClipboardRequest = 0

  // 系统剪贴板变更由宿主 Win32 监听主动推送（子 WebView/剪贴板工具里的复制同样触发），
  // 状态不再依赖 focus/copy 刷新而过期；推送缺席的平台仍走下面的探测刷新。
  const clipboardStateReady = subscriber.subscribe('clipboard-image-state', ({ payload }) => {
    // 推送即最新真相：递增请求号让在途探测的旧响应失效，不能覆盖推送状态。
    nativeImageClipboardRequest += 1
    nativeImageClipboard = payload === true
  }).catch((error: unknown) => {
    console.warn('[dsh-host-paths] clipboard state subscription failed', error)
  })

  function refreshNativeImageClipboard(force = false): void {
    const now = Date.now()
    if (!force && now - nativeImageClipboardCheckedAt < NATIVE_IMAGE_PASTE_REFRESH_MS)
      return
    nativeImageClipboardCheckedAt = now
    const request = ++nativeImageClipboardRequest
    ipc.invoke('read_clipboard_native_image_state')
      .then((state) => {
        if (request === nativeImageClipboardRequest)
          nativeImageClipboard = state === true
      })
      .catch(() => {
        if (request === nativeImageClipboardRequest)
          nativeImageClipboard = false
      })
  }

  // 订阅注册完成（或失败）后才发启动探测：冷启动窗口已聚焦、不会再触发 focus，
  // 这次探测同步初始状态并拉起宿主 Win32 监听线程（见 clipboard.rs）；先探测的话，
  // 「读取后、注册前」的剪贴板变更没有监听器会丢。订阅失败也照常探测并拉起监听。
  void clipboardStateReady.then(() => {
    refreshNativeImageClipboard(true)
  })

  function refreshNativeImageClipboardAfterCopy(): void {
    void Promise.resolve().then(() => {
      refreshNativeImageClipboard(true)
    })
  }

  async function deliverNativeImagePaste(): Promise<void> {
    // 串行先图后文：Windows 剪贴板是全局单锁，并发 OpenClipboard 互抢只会等待/失败；
    // 文本读取本身毫秒级，串行总时延不比并发差（并发时它也要等图读完锁）。
    let imageResult: unknown = null
    let imageError: unknown = null
    try {
      imageResult = await ipc.invoke('read_clipboard_paste_image')
    }
    catch (error) {
      imageError = error
    }
    let textResult: unknown = ''
    try {
      textResult = await ipc.invoke('read_clipboard_text') || ''
    }
    catch (error) {
      console.warn('[dsh-host-paths] native paste text unavailable', error)
    }
    if (imageError !== null) {
      console.warn('[dsh-host-paths] native paste image unavailable', imageError)
    }
    const bytes = imageError === null ? normalizeBytes(imageResult) : null
    const text = typeof textResult === 'string' ? textResult : ''
    if (!bytes || bytes.byteLength === 0) {
      if (text === '')
        return
      const textOnly = new DataTransfer()
      textOnly.setData('text/plain', text)
      const textTarget = document.activeElement instanceof Element ? document.activeElement : document.body
      dispatchSyntheticPaste(textTarget, textOnly)
      return
    }
    const header = bytes.byteLength >= 8 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4E && bytes[3] === 0x47 && bytes[4] === 0x0D && bytes[5] === 0x0A && bytes[6] === 0x1A && bytes[7] === 0x0A
    const transfer = new DataTransfer()
    transfer.items.add(header ? new File([bytes], 'clipboard.png', { type: 'image/png' }) : new File([bytes], 'clipboard.jpg', { type: 'image/jpeg' }))
    if (text !== '')
      transfer.setData('text/plain', text)
    const target = document.activeElement instanceof Element ? document.activeElement : document.body
    dispatchSyntheticPaste(target, transfer)
  }

  // keep:effect 剪贴板带图片时由宿主直读原始字节或解码位图，避免浏览器现场转码大图
  let nativePasteInFlight = false
  document.addEventListener('keydown', (event) => {
    if (!nativeImageClipboard)
      return
    if (!event.ctrlKey || event.altKey || event.shiftKey || event.metaKey)
      return
    if (event.code !== 'KeyV')
      return
    // 先压掉默认粘贴再谈跳过：repeat 与在途第二击若漏到浏览器原生 paste，
    // 会走 resolvePaste 的慢速转码路径并可能重复派发。
    event.preventDefault()
    if (event.repeat || nativePasteInFlight)
      return
    nativePasteInFlight = true
    void deliverNativeImagePaste().finally(() => {
      nativePasteInFlight = false
    })
  }, true)
  // 不再监听 keyup/pointerdown 高频轮询剪贴板状态：外部截图工具切回窗口必触发
  // focus，应用内复制必触发 copy，探测 IPC 只在这些节点点发生。
  document.addEventListener('copy', refreshNativeImageClipboardAfterCopy, true)
  document.addEventListener('cut', refreshNativeImageClipboardAfterCopy, true)
  document.addEventListener('visibilitychange', () => {
    refreshNativeImageClipboard()
  })
  window.addEventListener('focus', () => {
    refreshNativeImageClipboard()
  })
}
