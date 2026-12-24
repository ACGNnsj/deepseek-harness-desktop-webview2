import { invoke } from '@tauri-apps/api/core'

/**
 * 二进制 IPC 命令的唯一手写入口：这组命令返回 `tauri::ipc::Response`，
 * 无法用 tauri-specta 生成类型（见 `bridge/clipboard.rs` 的
 * `read_clipboard_paste_image`、`bridge/drop.rs` 的 `read_dropped_file_bytes`）。
 */

/** 读取系统剪贴板中的图片原始字节（PNG）。 */
export function readClipboardPasteImage(): Promise<Uint8Array> {
  return invoke('read_clipboard_paste_image')
}

/** 读取拖放文件的原始字节。 */
export function readDroppedFileBytes(path: string): Promise<Uint8Array> {
  return invoke('read_dropped_file_bytes', { path })
}
