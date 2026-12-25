import type { EventCallback, Options, UnlistenFn } from '@tauri-apps/api/event'
import type { Result } from './generated'
import { listen } from '@tauri-apps/api/event'
import { events as generatedEvents } from './generated'

export { readClipboardPasteImage, readDroppedFileBytes } from './binary'
export { commands } from './generated'
export type * from './generated'

type GeneratedEvents = typeof generatedEvents
type WithListenOptions = {
  [K in keyof GeneratedEvents]: GeneratedEvents[K] extends { listen: (cb: infer C) => infer R }
    ? Omit<GeneratedEvents[K], 'listen'> & { eventName: string, listen: (cb: C, options?: Options) => R }
    : GeneratedEvents[K]
}

/**
 * 生成的 `events.*` 由 tauri-specta 导出，`listen` 仅接受回调；
 * 这一层保持事件名与载荷类型单源于 `generated.ts`，额外放行 Tauri 原生
 * `Options`（如 `{ target: { kind: 'Window', label } }` 定向窗口投递）。
 * 事件名由 lowerCamelCase 键按 tauri-specta 的 kebab-case 规则还原。
 */
function eventNameFromKey(key: string): string {
  return key.replace(/[A-Z]/g, ch => `-${ch.toLowerCase()}`)
}

export const events = new Proxy(generatedEvents, {
  get(target, prop, receiver) {
    const value: unknown = Reflect.get(target, prop, receiver)
    if (typeof prop !== 'string' || !value || typeof (value as { listen?: unknown }).listen !== 'function')
      return value
    return new Proxy(value as Record<string, unknown>, {
      get(obj, key) {
        if (key === 'eventName')
          return eventNameFromKey(prop)
        if (key === 'listen') {
          const name = eventNameFromKey(prop)
          return <T>(cb: EventCallback<T>, options?: Options): Promise<UnlistenFn> =>
            options === undefined ? listen(name, cb) : listen(name, cb, options)
        }
        return Reflect.get(obj, key)
      },
    })
  },
}) as unknown as WithListenOptions

/** 结构化 IPC 命令错误：前端不再靠正则切 `CODE:` 前缀后 `JSON.parse`。 */
export class IpcCommandError extends Error {
  readonly code: string
  readonly detail?: unknown

  constructor(code: string, message: string, detail?: unknown) {
    super(message)
    this.name = 'IpcCommandError'
    this.code = code
    this.detail = detail
  }

  /** 保留原始 `CODE: ...` 文案，兼容仍按字符串匹配的调用点。 */
  override toString(): string {
    return this.message
  }
}

function isStructuredIpcError(value: unknown): value is { code: string, message: string, detail?: unknown } {
  if (typeof value !== 'object' || value === null)
    return false
  const record = value as { code?: unknown, message?: unknown }
  return typeof record.code === 'string' && typeof record.message === 'string'
}

/**
 * 解包 tauri-specta 生成命令的 `Result<T, E>`：
 * 结构化错误（`bridge/error.rs::IpcError`）抛 `IpcCommandError`，
 * 其余命令仍返回 `string`，按原样抛出保持兼容。
 */
export async function unwrapIpc<T, E>(result: Promise<Result<T, E>>): Promise<T> {
  const resolved = await result
  if (resolved.status === 'error') {
    const error: unknown = resolved.error
    if (isStructuredIpcError(error))
      throw new IpcCommandError(error.code, error.message, error.detail)
    throw error
  }
  return resolved.data
}
