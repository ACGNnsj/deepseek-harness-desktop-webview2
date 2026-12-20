import type { PathValueProps as SharedPathValueProps } from '../../../../packages/builtin-plugin-ui/src/client/components/path-value'
import { writeClipboardText } from '@/utils/clipboard'
import { PathValue as SharedPathValue } from '../../../../packages/builtin-plugin-ui/src/client/components/path-value'

export type PathValueProps = Omit<SharedPathValueProps, 'onCopy'>

/** 可点击复制完整路径的路径展示按钮（桌面端走 Tauri 剪贴板） */
export function PathValue({ path, ...props }: PathValueProps) {
  return <SharedPathValue path={path} {...props} onCopy={() => writeClipboardText(path)} />
}
