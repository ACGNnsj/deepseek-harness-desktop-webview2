import { invoke } from '@tauri-apps/api/core'

/**
 * 二进制 IPC 命令的唯一手写入口：这组命令返回 `tauri::ipc::Response`，
 * 无法用 tauri-specta 生成类型（见 `bridge/clipboard.rs` 的
 * `read_clipboard_paste_image`、`bridge/drop.rs` 的 `read_dropped_file_bytes`）。
 * 注入脚本走原始通道且保留各自入口，本模块供主源码调用方使用。
 */

/**
 * 与注入侧 `normalizeBytes`（`injected/tauri-internals.ts`）同形的归一化：
 * `ipc::Response` 经 invoke 回到 JS 的实际形态随通道而异
 * （ArrayBuffer / Uint8Array / number[]），先收敛成 Uint8Array 再对外承诺类型。
 */
function normalizeBytes(value: unknown): Uint8Array {
  if (value instanceof ArrayBuffer)
    return new Uint8Array(value)
  if (value instanceof Uint8Array)
    return value
  if (Array.isArray(value))
    return new Uint8Array(value)
  throw new Error('BINARY_IPC_RESPONSE_INVALID')
}

/** 读取系统剪贴板中的图片原始字节（PNG）。 */
export async function readClipboardPasteImage(): Promise<Uint8Array> {
  return normalizeBytes(await invoke('read_clipboard_paste_image'))
}

/** 读取拖放文件的原始字节。 */
export async function readDroppedFileBytes(path: string): Promise<Uint8Array> {
  return normalizeBytes(await invoke('read_dropped_file_bytes', { path }))
}
