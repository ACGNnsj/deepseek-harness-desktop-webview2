import type { Result } from './generated'

export { readClipboardPasteImage, readDroppedFileBytes } from './binary'
export { commands, events } from './generated'
export type * from './generated'

/**
 * 解包 tauri-specta 生成命令的 `Result<T, E>`：
 * `status: 'error'` 时抛出原始错误值（与裸 `invoke` 拒绝语义一致），
 * 调用方既有的 try/catch / `.catch` 处理无需改动。
 */
export async function unwrapIpc<T, E>(result: Promise<Result<T, E>>): Promise<T> {
  const resolved = await result
  if (resolved.status === 'error')
    throw resolved.error
  return resolved.data
}
