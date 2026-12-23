import type { ShellDropAnnounceItem, TauriInternals } from '../tauri-internals'
import { injectedWindow, normalizeBytes } from '../tauri-internals'

interface BridgeableTransferItem extends DataTransferItem {
  __dshEntryBridge?: boolean
}

interface ClipboardPathEntry {
  name: string
  path: string
  is_dir?: boolean
}

interface PasteSnap {
  file: File | null
  name: string
  isDir: boolean
}

interface PlannedPaste {
  file: File | null
  match: ClipboardPathEntry | null
  isDir: boolean
}

interface RowFlight {
  source: Element
  startX: number
  startY: number
  lastX: number
  lastY: number
  transfer: DataTransfer | null
}

const ROW_KEY_ATTR = 'data-row-key'
const POINTER_DRAG_PX = 6
const IMAGE_PASTE_MAX_EDGE = 2560
const IMAGE_PASTE_QUALITY = 0.88

const dropPathByFile = new WeakMap<File, string>()
const dropDirByFile = new WeakMap<File, boolean>()

let firingSyntheticPaste = false

function mimeOf(name: string): string {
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

function bridgeEntries(): void {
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

function registerNativeFilePaths(transfer: DataTransfer): void {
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

function isClipboardPathEntry(value: unknown): value is ClipboardPathEntry {
  if (typeof value !== 'object' || value === null)
    return false
  const entry = value as Record<string, unknown>
  return typeof entry.path === 'string' && typeof entry.name === 'string'
}

function readTransferData(source: DataTransfer, type: string): string {
  try {
    const value: unknown = Reflect.apply(source.getData, source, [type])
    return typeof value === 'string' ? value : ''
  }
  catch {
    return ''
  }
}

function setTransferData(transfer: DataTransfer, type: string, value: string): void {
  if (value !== '')
    Reflect.apply(transfer.setData, transfer, [type, value])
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

async function compactPastedImage(file: File): Promise<File | null> {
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

export function installDropBridge(ipc: TauriInternals): void {
  function hostPathFor(file: File | null): string {
    const known = file ? dropPathByFile.get(file) : undefined
    if (known)
      return known
    const nativePath = file && typeof (file as File & { path?: unknown }).path === 'string'
      ? (file as File & { path: string }).path
      : ''
    return nativePath || ''
  }

  const injected = injectedWindow()
  injected.__dshShellDropAnnounce = async (items: Array<ShellDropAnnounceItem | null | undefined>): Promise<void> => {
    if (!Array.isArray(items) || items.length === 0)
      return
    console.warn(`[dsh-host-paths] shell drop: ${items.length}`)
    const transfer = new DataTransfer()
    // 图片字节并发读取（Promise.all 保序），目录与普通文件仍同步登记路径。
    const reads = items.map(async (item): Promise<File | null> => {
      if (!item || typeof item.path !== 'string')
        return null
      const name = item.path.split(/[/\\]/).pop() || item.path
      if (item.isDir) {
        const file = new File([], name, { type: '' })
        dropPathByFile.set(file, item.path)
        dropDirByFile.set(file, true)
        return file
      }
      const type = mimeOf(name)
      if (type.startsWith('image/')) {
        try {
          const internals = injected.__TAURI_INTERNALS__
          if (!internals || typeof internals.invoke !== 'function')
            throw new Error('invoke unavailable')
          const result = await internals.invoke('read_dropped_file_bytes', { path: item.path })
          const bytes = normalizeBytes(result)
          if (!bytes || bytes.byteLength === 0)
            throw new Error('empty bytes')
          return new File([bytes], name, { type })
        }
        catch (error) {
          console.warn(`[dsh-host-paths] image skipped: ${name} (${String(error)})`)
          void Promise.resolve().then(() => {
            return ipc.invoke('show_drop_error', { message: `${name}: ${String(error)}` })
          }).catch((error: unknown) => {
            console.error('[dsh-host-paths] drop feedback failed', error)
          })
          return null
        }
      }
      const file = new File([], name, { type })
      dropPathByFile.set(file, item.path)
      return file
    })
    for (const file of await Promise.all(reads)) {
      if (file !== null)
        transfer.items.add(file)
    }
    if (transfer.files.length === 0)
      return
    document.dispatchEvent(new DragEvent('drop', { dataTransfer: transfer, bubbles: true, cancelable: true }))
    console.warn(`[dsh-host-paths] synthetic drop: ${transfer.files.length}`)
  }

  bridgeEntries()

  injected.__DSH_HOST_PATHS__ = { pathFor: hostPathFor }
  injected.webUtils = { getPathForFile: hostPathFor }
  document.addEventListener('drop', (event) => {
    if (event.dataTransfer)
      registerNativeFilePaths(event.dataTransfer)
  }, true)
  document.addEventListener('paste', (event) => {
    if (event.clipboardData)
      registerNativeFilePaths(event.clipboardData)
  }, true)

  let rowFlight: RowFlight | null = null
  let rowDragFrame: number | undefined
  let suppressRowClick = false
  let firingSyntheticDrag = false

  function asDragRow(element: EventTarget | null): Element | null {
    const row = element instanceof Element ? element.closest(`[${ROW_KEY_ATTR}]`) : null
    if (row === null)
      return null
    const key = row.getAttribute(ROW_KEY_ATTR) ?? ''
    if (!key.startsWith('workspace:') && !key.startsWith('session:'))
      return null
    if (row.getAttribute('draggable') !== 'true')
      return null
    return row
  }

  function fireRowDrag(type: string, row: Element, clientX: number, clientY: number, transfer: DataTransfer): void {
    const event = new DragEvent(type, { bubbles: true, cancelable: true, clientX, clientY })
    Object.defineProperty(event, 'dataTransfer', { value: transfer, configurable: true })
    firingSyntheticDrag = true
    try {
      row.dispatchEvent(event)
    }
    finally {
      firingSyntheticDrag = false
    }
  }

  function endRowFlight(target: Element | null, suppress: boolean): void {
    if (rowDragFrame !== undefined)
      cancelAnimationFrame(rowDragFrame)
    rowDragFrame = undefined
    const flight = rowFlight
    rowFlight = null
    document.documentElement.style.userSelect = ''
    document.documentElement.style.cursor = ''
    if (flight === null || flight.transfer === null)
      return
    const transfer = flight.transfer
    if (suppress)
      suppressRowClick = true
    if (target !== null)
      fireRowDrag('drop', target, flight.lastX, flight.lastY, transfer)
    fireRowDrag('dragend', flight.source, flight.lastX, flight.lastY, transfer)
  }

  // keep:effect sidebar pointer-drag flight replaces the dead native loop with synthetic DnD
  document.addEventListener('pointerdown', (e) => {
    suppressRowClick = false
    if (e.button !== 0 || !e.isPrimary || e.pointerType !== 'mouse')
      return
    const target = e.target instanceof Element ? e.target : null
    if (target === null || target.closest('button, a, input, textarea, select, [role="menu"], [role="menuitem"], [contenteditable="true"]') !== null)
      return
    const row = asDragRow(target)
    if (row === null)
      return
    rowFlight = { source: row, startX: e.clientX, startY: e.clientY, lastX: e.clientX, lastY: e.clientY, transfer: null }
  })

  window.addEventListener('pointermove', (e) => {
    if (rowFlight === null || !e.isPrimary)
      return
    rowFlight.lastX = e.clientX
    rowFlight.lastY = e.clientY
    if (Math.hypot(e.clientX - rowFlight.startX, e.clientY - rowFlight.startY) <= POINTER_DRAG_PX)
      return
    // 高回报率鼠标下每事件都 elementFromPoint 会以回报率强制同步布局：
    // 这里只记坐标，命中测试与 dragover 合批到每帧一次。
    if (rowDragFrame !== undefined)
      return
    rowDragFrame = requestAnimationFrame(() => {
      rowDragFrame = undefined
      const flight = rowFlight
      if (flight === null)
        return
      let transfer = flight.transfer
      if (transfer === null) {
        transfer = new DataTransfer()
        flight.transfer = transfer
        document.documentElement.style.userSelect = 'none'
        document.documentElement.style.cursor = 'grabbing'
        fireRowDrag('dragstart', flight.source, flight.lastX, flight.lastY, transfer)
      }
      const row = asDragRow(document.elementFromPoint(flight.lastX, flight.lastY))
      if (row !== null)
        fireRowDrag('dragover', row, flight.lastX, flight.lastY, transfer)
    })
  })

  window.addEventListener('pointerup', (e) => {
    if (rowFlight === null || !e.isPrimary)
      return
    rowFlight.lastX = e.clientX
    rowFlight.lastY = e.clientY
    endRowFlight(asDragRow(document.elementFromPoint(e.clientX, e.clientY)), true)
  })

  window.addEventListener('pointercancel', () => {
    endRowFlight(null, false)
  })

  // 切窗（Alt+Tab / 原生拖拽触发）时收不到 pointerup：失焦即收尾，
  // 避免 rowFlight 与 grabbing 光标/userSelect 残留卡住直到按 Esc。
  window.addEventListener('blur', () => {
    endRowFlight(null, false)
  })

  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape')
      endRowFlight(null, false)
  })

  document.addEventListener('click', (e) => {
    if (!suppressRowClick)
      return
    suppressRowClick = false
    e.preventDefault()
    e.stopPropagation()
  }, true)

  document.addEventListener('dragstart', (e) => {
    if (firingSyntheticDrag || asDragRow(e.target) === null)
      return
    e.preventDefault()
    e.stopPropagation()
  }, true)

  let pasteQueue: Promise<void> = Promise.resolve()

  async function resolvePaste(event: ClipboardEvent): Promise<void> {
    if (firingSyntheticPaste)
      return
    const source = event.clipboardData
    if (!source)
      return
    const incoming = [...source.items].filter(item => item.kind === 'file')
    if (incoming.length === 0)
      return
    const snaps: PasteSnap[] = []
    for (const item of incoming) {
      let file: File | null = null
      try {
        file = item.getAsFile()
      }
      catch {
        file = null
      }
      let nativeEntry: FileSystemEntry | null = null
      try {
        nativeEntry = typeof item.webkitGetAsEntry === 'function' ? item.webkitGetAsEntry() : null
      }
      catch {
        nativeEntry = null
      }
      const isDir = nativeEntry !== null && nativeEntry.isDirectory === true
      const name = (file && file.name) || (nativeEntry && nativeEntry.name) || ''
      if (name === '')
        continue
      if (file === null && !isDir)
        continue
      snaps.push({ file, name, isDir })
    }
    const target = event.target instanceof Element ? event.target : document.body
    const plain = readTransferData(source, 'text/plain')
    const html = readTransferData(source, 'text/html')
    const resume = (transfer: DataTransfer): void => {
      dispatchSyntheticPaste(target, transfer)
    }
    event.preventDefault()
    event.stopPropagation()
    const types = Array.from(source.types)
    const allImages = snaps.length > 0 && snaps.every(snap => !snap.isDir && snap.file !== null && typeof snap.file.type === 'string' && snap.file.type.startsWith('image/'))
    let pendingPaths: Promise<unknown> = Promise.resolve([])
    if (!allImages && types.includes('Files')) {
      try {
        pendingPaths = ipc.invoke('read_clipboard_file_paths')
      }
      catch (error) {
        pendingPaths = Promise.reject(error instanceof Error ? error : new Error(String(error)))
      }
    }
    pendingPaths = pendingPaths.catch((error: unknown) => {
      console.warn(`[dsh-host-paths] clipboard paths unavailable: ${String(error)}`)
      return []
    })
    pasteQueue = pasteQueue.then(async () => {
      const listed = await pendingPaths
      const paths: ClipboardPathEntry[] = []
      if (Array.isArray(listed)) {
        for (const raw of listed) {
          if (isClipboardPathEntry(raw))
            paths.push(raw)
        }
      }
      // eslint-disable-next-line no-console -- preserve existing injected diagnostic level
      console.info(`[dsh-host-paths] paste snaps=${snaps.length} paths=${paths.length}`)
      const remaining = new Map<string, ClipboardPathEntry[]>()
      for (const entry of paths) {
        const list = remaining.get(entry.name) || []
        list.push(entry)
        remaining.set(entry.name, list)
      }
      const take = (name: string, isDir: boolean): ClipboardPathEntry | null => {
        const list = remaining.get(name)
        if (!list || list.length === 0)
          return null
        const at = list.findIndex(entry => (entry.is_dir === true) === isDir)
        if (at === -1)
          return null
        const found = list.splice(at, 1)[0]
        return found
      }
      const transfer = new DataTransfer()
      // 先同步规划（take 顺序敏感），再并行压缩多图，最后按原序组装。
      const planned: PlannedPaste[] = []
      for (const snap of snaps) {
        const match = take(snap.name, snap.isDir)
        if (match && match.is_dir === true) {
          planned.push({ file: null, match, isDir: true })
          continue
        }
        if (snap.file === null) {
          console.warn(`[dsh-host-paths] paste file unresolved: ${snap.name}`)
          continue
        }
        planned.push({ file: snap.file, match, isDir: false })
      }
      const compacted = await Promise.all(planned.map(async (entry): Promise<File | null> => {
        if (entry.isDir || entry.match !== null || entry.file === null)
          return null
        const compact = await compactPastedImage(entry.file)
        if (compact !== null) {
          // eslint-disable-next-line no-console -- preserve existing injected diagnostic level
          console.info(`[dsh-host-paths] paste image compacted ${entry.file.size} -> ${compact.size}`)
        }
        return compact
      }))
      planned.forEach((entry, index) => {
        if (entry.isDir) {
          const match = entry.match
          if (match === null)
            return
          const vessel = new File([], match.name, { type: '' })
          dropPathByFile.set(vessel, match.path)
          dropDirByFile.set(vessel, true)
          transfer.items.add(vessel)
          return
        }
        const compactedFile = compacted.at(index) ?? null
        const file = compactedFile !== null ? compactedFile : entry.file
        if (file === null)
          return
        if (entry.match)
          dropPathByFile.set(file, entry.match.path)
        transfer.items.add(file)
      })
      setTransferData(transfer, 'text/plain', plain)
      setTransferData(transfer, 'text/html', html)
      if (transfer.files.length === 0 && plain === '' && html === '') {
        return
      }
      resume(transfer)
    }).catch((error: unknown) => {
      console.error('[dsh-host-paths] paste failed', error)
    })
  }

  // keep:effect paste takes over file payloads to resolve shell paths before the editor reads them
  document.addEventListener('paste', (event) => {
    void resolvePaste(event)
  }, true)
}
