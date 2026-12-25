import type { EventCallback, Options, UnlistenFn } from '@tauri-apps/api/event'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useEffect, useRef } from 'react'

/** `events.*` 生成对象的 listen 签名子集。 */
interface TypedEvent<T> {
  listen: (cb: EventCallback<T>, options?: Options) => Promise<UnlistenFn>
}

/**
 * 强类型后端事件订阅：`typedEvent` 来自 `ipc/generated.ts` 的 `events.*`，
 * 复用 `handlerRef` 保持回调最新且卸载自动注销。`tauri://*` 与前端注入的
 * `dsh://*` 事件仍使用 `useListen`。
 *
 * `events.*` 每次访问都返回新的 Proxy，因此不把 `typedEvent` 放进依赖数组，
 * 避免每次渲染反复退订/重订阅。
 */
export function useTypedListen<T>(typedEvent: TypedEvent<T>, handler: EventCallback<T>, options?: Options): void {
  const handlerRef = useRef(handler)
  handlerRef.current = handler

  useEffect(() => {
    let unlisten: UnlistenFn | undefined
    let disposed = false

    void typedEvent.listen(payload => handlerRef.current(payload), options)
      .then((fn) => {
        if (disposed)
          fn()
        else
          unlisten = fn
      })
      .catch((err) => {
        console.error('[useTypedListen] failed to listen:', err)
      })

    return () => {
      disposed = true
      unlisten?.()
    }
    // eslint-disable-next-line react/exhaustive-deps
  }, [])
}

export function useListen<T>(event: string, handler: EventCallback<T>, options?: Options): void {
  const handlerRef = useRef(handler)
  const optionsRef = useRef(options)
  handlerRef.current = handler
  optionsRef.current = options

  useEffect(() => {
    let unlisten: UnlistenFn | undefined
    let disposed = false

    const options = optionsRef.current
    void listen<T>(event, payload => handlerRef.current(payload), event.startsWith('dsh://') && options?.target === undefined
      ? { ...options, target: { kind: 'Window', label: getCurrentWindow().label } }
      : options)
      .then((fn) => {
        if (disposed)
          fn()
        else
          unlisten = fn
      })
      .catch(err => console.error(`[useListen] failed to listen ${event}:`, err))

    return () => {
      disposed = true
      unlisten?.()
    }
  }, [event])
}
