export interface BridgeableTransferItem extends DataTransferItem {
  __dshEntryBridge?: boolean
}

export interface ClipboardPathEntry {
  name: string
  path: string
  is_dir?: boolean
}

export interface PasteSnap {
  file: File | null
  name: string
  isDir: boolean
}

export interface PlannedPaste {
  file: File | null
  match: ClipboardPathEntry | null
  isDir: boolean
}

export interface RowFlight {
  source: Element
  startX: number
  startY: number
  lastX: number
  lastY: number
  transfer: DataTransfer | null
}

export const ROW_KEY_ATTR = 'data-row-key'
export const POINTER_DRAG_PX = 6
const IMAGE_PASTE_MAX_EDGE = 2560
const IMAGE_PASTE_QUALITY = 0.88

export const dropPathByFile = new WeakMap<File, string>()
export const dropDirByFile = new WeakMap<File, boolean>()

let firingSyntheticPaste = false

export function isFiringSyntheticPaste(): boolean {
  return firingSyntheticPaste
}

export function mimeOf(name: string): string {
  const ext = name.includes('.') ? name.slice(name.lastIndexOf('.') + 1).toLowerCase() : ''
  if (ext === 'png')
    return 'image/png'
  if (ext === 'jpg' || ext === 'jpeg')
    return 'image/jpeg'
  if (ext === 'gif')
    return 'image/gif'
  if (ext === 'webp')
    return 'image/webp'
  if (ext === 'svg')
    return 'image/svg+xml'
  if (ext === 'bmp')
    return 'image/bmp'
  if (ext === 'ico')
    return 'image/x-icon'
  if (ext === 'avif')
    return 'image/avif'
  return ''
}

export function bridgeEntries(): void {
  try {
    const transferItemCtor = (window as unknown as { DataTransferItem?: typeof DataTransferItem }).DataTransferItem
    const proto = transferItemCtor ? transferItemCtor.prototype as BridgeableTransferItem : null
    const original = proto
      ? Reflect.get(proto, 'webkitGetAsEntry') as ((this: DataTransferItem) => FileSystemEntry | null) | undefined
      : undefined
    if (proto && typeof original === 'function' && !proto.__dshEntryBridge) {
      proto.__dshEntryBridge = true
      proto.webkitGetAsEntry = function (this: DataTransferItem): FileSystemEntry | null {
        const file = typeof this.getAsFile === 'function' ? this.getAsFile() : null
        if (file && dropDirByFile.has(file))
          return { isDirectory: true } as unknown as FileSystemEntry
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
  }
  catch {
    console.warn('[dsh-host-paths] entry bridge failed')
  }
}

export function registerNativeFilePaths(transfer: DataTransfer): void {
  try {
    for (const item of transfer.items) {
      if (item.kind !== 'file')
        continue
      const file = typeof item.getAsFile === 'function' ? item.getAsFile() : null
      if (!file || dropPathByFile.has(file))
        continue
      const entry = typeof item.webkitGetAsEntry === 'function' ? item.webkitGetAsEntry() : null
      const fullPath = entry && typeof entry.fullPath === 'string' ? entry.fullPath : ''
      if (fullPath)
        dropPathByFile.set(file, fullPath)
    }
  }
  catch {}
}

export function isClipboardPathEntry(value: unknown): value is ClipboardPathEntry {
  if (typeof value !== 'object' || value === null)
    return false
  const entry = value as Record<string, unknown>
  return typeof entry.path === 'string' && typeof entry.name === 'string'
}

export function readTransferData(source: DataTransfer, type: string): string {
  try {
    return source.getData(type)
  }
  catch {
    return ''
  }
}

export function setTransferData(transfer: DataTransfer, type: string, value: string): void {
  if (value !== '')
    transfer.setData(type, value)
}

export function dispatchSyntheticPaste(target: Element, transfer: DataTransfer): void {
  const resumed = new ClipboardEvent('paste', { bubbles: true, cancelable: true, composed: true })
  Object.defineProperty(resumed, 'clipboardData', { value: transfer, configurable: true })
  firingSyntheticPaste = true
  try {
    target.dispatchEvent(resumed)
  }
  finally {
    firingSyntheticPaste = false
  }
}

export async function compactPastedImage(file: File): Promise<File | null> {
  if (typeof createImageBitmap !== 'function')
    return null
  if (!file.type.startsWith('image/'))
    return null
  // 不按体积跳过解码：纯色/高压缩截图可几百 KB 却有 4000+ 边长，边长上限必须以解码尺寸为准。
  let bitmap: ImageBitmap | null = null
  try {
    bitmap = await createImageBitmap(file)
  }
  catch {
    return null
  }
  const edge = Math.max(bitmap.width, bitmap.height)
  const closeBitmap = (): void => {
    bitmap.close()
  }
  if (edge <= IMAGE_PASTE_MAX_EDGE) {
    closeBitmap()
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
    closeBitmap()
    return null
  }
  context.fillStyle = '#ffffff'
  context.fillRect(0, 0, width, height)
  context.drawImage(bitmap, 0, 0, width, height)
  closeBitmap()
  const blob = await new Promise<Blob | null>((resolve) => {
    canvas.toBlob(resolve, 'image/jpeg', IMAGE_PASTE_QUALITY)
  })
  if (blob === null || blob.size >= file.size)
    return null
  return new File([blob], `${file.name.replace(/\.[^.]+$/, '')}.jpg`, { type: 'image/jpeg' })
}

