import type { TauriInternals } from '../tauri-internals'
import { injectedWindow } from '../tauri-internals'

export function installNotificationBridge(ipc: TauriInternals): void {
  const injected = injectedWindow()
  const TauriNotification = injected.Notification as (new (...args: unknown[]) => unknown) | undefined
  if (typeof TauriNotification !== 'function' || typeof TauriNotification.prototype?.close === 'function')
    return

  // issue #1846：Tauri 只发不存 ID。各窗口随机起号，用负数避开内置会话通知的正数 ID。
  let nextId = crypto.getRandomValues(new Int32Array(1))[0]
  class DesktopNotification {
    #id = nextId++ | 0x80000000
    #plugin = injected.__DSH_NOTIFICATIONS_AVAILABLE__ === true ? 'notifications' : 'notification'
    #delivery: Promise<unknown> | undefined
    onerror?: ((event: Event) => void) | null
    onclose?: ((event: Event) => void) | null

    constructor(title: string, options?: NotificationOptions) {
      this.#delivery = ipc.invoke(`plugin:${this.#plugin}|notify`, {
        options: { ...options, title, id: this.#id },
      }).catch((error: unknown) => {
        console.warn('Desktop notification failed', error)
        this.onerror?.(new Event('error'))
        return false
      })
    }

    close(): void {
      const delivery = this.#delivery
      if (!delivery)
        return
      this.#delivery = undefined
      void delivery.then(async (sent) => {
        if (sent === false)
          return
        try {
          await ipc.invoke(`plugin:${this.#plugin}|remove_active`, { notifications: [{ id: this.#id }] })
        }
        catch (error: unknown) {
          this.#delivery = delivery
          console.warn('Desktop notification close failed', error)
          return
        }
        this.onclose?.(new Event('close'))
      })
    }
  }

  injected.Notification = Object.setPrototypeOf(DesktopNotification, TauriNotification)
}
