import { Blob, File } from 'node:buffer'
import { readFileSync } from 'node:fs'
import { setImmediate } from 'node:timers/promises'
import { runInNewContext } from 'node:vm'
import { expect, it } from 'vitest'

const script = readFileSync(new URL('../apps/desktop/src-tauri/src/desktop/browser.js.inc', import.meta.url), 'utf8')

function harness(feedbackError, image = { width: 100, height: 100, blobSize: 0 }) {
  const outputs = []
  const pending = []
  const notices = []
  const handlers = new Map()
  const registrations = new Map()
  class Element {
    dispatchEvent(event) {
      handlers.get(event.type)?.(event)
      outputs.push(event)
    }
  }
  class DataTransferItem {
    constructor(file) {
      this.kind = 'file'
      this.file = file
    }

    getAsFile() { return this.file && this.file.__entry ? null : this.file }
    webkitGetAsEntry() { return this.file && this.file.__entry ? this.file.__entry : null }
  }
  class DataTransfer {
    constructor() {
      this.items = []
      this.items.add = file => this.items.push(new DataTransferItem(file))
      this.data = new Map()
    }

    get files() { return this.items.map(item => item.getAsFile()) }

    get types() { return ['Files', ...this.data.keys()] }
    setData(key, value) { this.data.set(key, value) }
    getData(key) { return this.data.get(key) || '' }
  }
  class ClipboardEvent {
    constructor(type, options) {
      this.type = type
      Object.assign(this, options)
    }
  }
  const body = new Element()
  const document = {
    body,
    documentElement: { style: {} },
    addEventListener(type, listener) {
      registrations.set(type, (registrations.get(type) || 0) + 1)
      handlers.set(type, listener)
    },
    dispatchEvent(event) { outputs.push(event) },
  }
  const callbacks = new Map()
  const listens = []
  const windowHandlers = new Map()
  let nextCallback = 1
  const window = {
    DataTransferItem,
    addEventListener(type, listener) { windowHandlers.set(type, listener) },
    __TAURI_INTERNALS__: {
      metadata: { currentWebview: { label: 'main' } },
      transformCallback(callback) {
        const id = nextCallback++
        callbacks.set(id, callback)
        return id
      },
      unregisterCallback(id) {
        callbacks.delete(id)
      },
      invoke(command, args) {
        if (command === 'plugin:event|listen') {
          return new Promise((resolve) => {
            listens.push({ event: args.event, target: args.target, handler: args.handler, resolve })
          })
        }
        if (command === 'show_drop_error') {
          notices.push(args)
          if (feedbackError)
            throw feedbackError
          return Promise.resolve()
        }
        return new Promise((resolve, reject) => pending.push({ command, args, resolve, reject }))
      },
    },
  }
  window.self = window
  window.top = window
  const createImageBitmap = async () => ({ width: image.width, height: image.height, close() {} })
  document.createElement = () => ({
    width: 0,
    height: 0,
    getContext: () => ({ fillRect() {}, drawImage() {} }),
    toBlob: resolve => resolve(new Blob([new Uint8Array(image.blobSize)])),
  })
  const context = { window, document, DataTransfer, DataTransferItem, File, Element, ClipboardEvent, DragEvent: ClipboardEvent, console: { warn() {}, info() {}, error() {} }, atob, Uint8Array, navigator: { userAgent: 'test' }, createImageBitmap }
  runInNewContext(script, context)
  function paste(files, plain = '', html = '') {
    const source = new DataTransfer()
    for (const file of files)
      source.items.add(file)
    source.setData('text/plain', plain)
    source.setData('text/html', html)
    const event = {
      clipboardData: source,
      target: body,
      preventDefault() { this.prevented = true },
      stopPropagation() {},
    }
    handlers.get('paste')(event)
    return { source, event }
  }
  return {
    window,
    outputs,
    pending,
    notices,
    callbacks,
    listens,
    paste,
    trigger(type, event = {}) { (handlers.get(type) ?? windowHandlers.get(type))?.(event) },
    reinject() { runInNewContext(script, context) },
    registrations,
  }
}

it('subscribes to clipboard state pushes before the startup probe', async () => {
  const h = harness()
  expect(h.listens).toHaveLength(1)
  const listen = h.listens[0]
  expect(listen.event).toBe('clipboard-image-state')
  expect(listen.target).toEqual({ kind: 'Webview', label: 'main' })
  expect(h.callbacks.has(listen.handler)).toBe(true)
  // 监听注册完成前不探测；注册完成后才拉初始状态。
  expect(h.pending).toHaveLength(0)
  listen.resolve(listen.handler)
  await setImmediate()
  expect(h.pending).toHaveLength(1)
  expect(h.pending[0].command).toBe('read_clipboard_native_image_state')
  // 宿主推送比在途探测新：推送 True 后旧探测返回 False 不能覆盖。
  h.callbacks.get(listen.handler)({ payload: true })
  h.pending[0].resolve(false)
  await setImmediate()
  const keydown = {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    code: 'KeyV',
    preventDefault() { this.prevented = true },
  }
  h.trigger('keydown', keydown)
  expect(keydown.prevented).toBe(true)
})

it('dispatches Files pastes in arrival order when path IPC completes in reverse order', async () => {
  const h = harness()
  h.paste([new File(['first'], 'first.txt', { type: 'text/plain' })])
  h.paste([new File(['second'], 'second.txt', { type: 'text/plain' })])
  expect(h.pending).toHaveLength(2)
  h.pending[1].resolve([])
  await setImmediate()
  expect(h.outputs).toHaveLength(0)
  h.pending[0].resolve([])
  await setImmediate()
  expect(h.outputs.map(event => event.clipboardData.files[0].name)).toEqual(['first.txt', 'second.txt'])
})

it('skips clipboard path lookup when every pasted file is an image', async () => {
  const h = harness()
  const shot = new File(['png bytes'], 'image.png', { type: 'image/png' })
  const { event } = h.paste([shot], 'caption')
  expect(event.prevented).toBe(true)
  expect(h.pending).toHaveLength(0)
  await setImmediate()
  await setImmediate()
  expect(h.outputs).toHaveLength(1)
  const transfer = h.outputs[0].clipboardData
  expect(transfer.files[0]).toBe(shot)
  expect(await transfer.files[0].text()).toBe('png bytes')
  expect(h.window.__DSH_HOST_PATHS__.pathFor(transfer.files[0])).toBeFalsy()
  expect(transfer.getData('text/plain')).toBe('caption')
})

it('recovers rejected path IPC using captured File and text before dispatching later pastes', async () => {
  const h = harness()
  const first = new File(['original bytes'], 'first.txt', { type: 'text/plain', lastModified: 123 })
  const captured = h.paste([first], 'plain text', '<b>html text</b>')
  captured.source.items.length = 0
  captured.source.data.clear()
  h.paste([new File(['next'], 'next.txt')])
  h.pending[1].resolve([])
  h.pending[0].reject(new Error('clipboard denied'))
  await setImmediate()
  expect(h.outputs).toHaveLength(2)
  const transfer = h.outputs[0].clipboardData
  expect(transfer.files[0]).toBe(first)
  expect(await transfer.files[0].text()).toBe('original bytes')
  expect(transfer.getData('text/plain')).toBe('plain text')
  expect(transfer.getData('text/html')).toBe('<b>html text</b>')
  expect(h.outputs[1].clipboardData.files[0].name).toBe('next.txt')
})

it('preserves image File bytes and directory/non-image paths without synthetic paste recursion or duplicate injection', async () => {
  const h = harness()
  h.reinject()
  // #79 pathFor 捕获登记与既有 paste 处理各一条，重注射仍应恒 2 条不叠加。
  expect(h.registrations.get('paste')).toBe(2)
  const image = new File(['image bytes'], 'photo.png', { type: 'image/png', lastModified: 456 })
  const text = new File(['document bytes'], 'readme.txt', { type: 'text/plain' })
  const folder = new File([], 'folder')
  folder.__entry = { isDirectory: true, name: 'folder' }
  const { event } = h.paste([image, text, folder], 'plain', '<i>html</i>')
  expect(event.prevented).toBe(true)
  expect(h.pending).toHaveLength(1)
  h.pending[0].resolve([
    { name: 'photo.png', path: '/fixture/photo.png', is_dir: false },
    { name: 'readme.txt', path: '/fixture/readme.txt', is_dir: false },
    { name: 'folder', path: '/fixture/folder', is_dir: true },
  ])
  await setImmediate()
  expect(h.outputs).toHaveLength(1)
  expect(h.pending).toHaveLength(1)
  const transfer = h.outputs[0].clipboardData
  expect(transfer.files[0]).toBe(image)
  expect(await transfer.files[0].text()).toBe('image bytes')
  expect(transfer.files[0].lastModified).toBe(456)
  expect(transfer.files[1]).toBe(text)
  expect(h.window.__DSH_HOST_PATHS__.pathFor(transfer.files[1])).toBe('/fixture/readme.txt')
  expect(h.window.__DSH_HOST_PATHS__.pathFor(transfer.files[2])).toBe('/fixture/folder')
  expect(transfer.items[2].webkitGetAsEntry().isDirectory).toBe(true)
  expect(transfer.getData('text/plain')).toBe('plain')
  expect(transfer.getData('text/html')).toBe('<i>html</i>')
})

it('reports a failed single image drop with its filename', async () => {
  const h = harness()
  const drop = h.window.__dshShellDropAnnounce([{ path: '/fixture/broken.png', isDir: false }])
  h.pending[0].reject(new Error('DROP_BYTES_TOO_LARGE'))
  await drop
  expect(h.notices).toHaveLength(1)
  expect(h.notices[0].message).toContain('broken.png')
  expect(h.outputs).toHaveLength(0)
})

it('dispatches successful drop files when the feedback IPC throws', async () => {
  const h = harness(new Error('feedback unavailable'))
  const drop = h.window.__dshShellDropAnnounce([
    { path: '/fixture/broken.png', isDir: false },
    { path: '/fixture/readme.txt', isDir: false },
  ])
  h.pending[0].reject(new Error('DROP_BYTES_READ'))
  await drop
  expect(h.outputs).toHaveLength(1)
  expect(h.outputs[0].dataTransfer.files.map(file => file.name)).toEqual(['readme.txt'])
})

it('reports failed images while dispatching successful mixed-drop files', async () => {
  const h = harness()
  const drop = h.window.__dshShellDropAnnounce([
    { path: '/fixture/broken.png', isDir: false },
    { path: '/fixture/good.png', isDir: false },
    { path: '/fixture/readme.txt', isDir: false },
    { path: '/fixture/folder', isDir: true },
  ])
  h.pending[0].reject(new Error('DROP_BYTES_READ'))
  await setImmediate()
  h.pending[1].resolve(new TextEncoder().encode('good image bytes'))
  await drop
  expect(h.notices).toHaveLength(1)
  expect(h.notices[0].message).toContain('broken.png')
  expect(h.outputs).toHaveLength(1)
  const transfer = h.outputs[0].dataTransfer
  expect(transfer.files.map(file => file.name)).toEqual(['good.png', 'readme.txt', 'folder'])
  expect(await transfer.files[0].text()).toBe('good image bytes')
  expect(h.window.__DSH_HOST_PATHS__.pathFor(transfer.files[1])).toBe('/fixture/readme.txt')
  expect(transfer.items[2].webkitGetAsEntry().isDirectory).toBe(true)
})

it('compacts oversized clipboard images before the page receives them', async () => {
  const h = harness(undefined, { width: 4000, height: 3000, blobSize: 500_000 })
  h.paste([new File([new Uint8Array(2_000_000)], 'image.png', { type: 'image/png' })])
  expect(h.pending).toHaveLength(0)
  await setImmediate()
  await setImmediate()
  const file = h.outputs[0].clipboardData.files[0]
  expect(file.name).toBe('image.jpg')
  expect(file.type).toBe('image/jpeg')
  expect(file.size).toBe(500_000)
})

it('takes over ctrl+V when the clipboard holds a native bitmap and delivers the host-encoded image', async () => {
  const h = harness()
  h.trigger('focus')
  expect(h.pending).toHaveLength(1)
  expect(h.pending[0].command).toBe('read_clipboard_native_image_state')
  h.pending[0].resolve(true)
  await setImmediate()
  const keydown = {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    code: 'KeyV',
    preventDefault() { this.prevented = true },
  }
  h.trigger('keydown', keydown)
  expect(keydown.prevented).toBe(true)
  // 先图后文串行：文本读取要等图片字节返回后才发起。
  expect(h.pending).toHaveLength(2)
  expect(h.pending[1].command).toBe('read_clipboard_paste_image')
  h.pending[1].resolve(new TextEncoder().encode('jpeg-bytes'))
  await setImmediate()
  expect(h.pending).toHaveLength(3)
  expect(h.pending[2].command).toBe('read_clipboard_text')
  h.pending[2].resolve('')
  await setImmediate()
  expect(h.outputs).toHaveLength(1)
  const transfer = h.outputs[0].clipboardData
  expect(transfer.files[0].name).toBe('clipboard.jpg')
  expect(transfer.files[0].type).toBe('image/jpeg')
  expect(await transfer.files[0].text()).toBe('jpeg-bytes')
})

it('delivers raw PNG clipboard bytes without re-encoding', async () => {
  const h = harness()
  h.trigger('focus')
  h.pending[0].resolve(true)
  await setImmediate()
  h.trigger('keydown', {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    code: 'KeyV',
    preventDefault() { this.prevented = true },
  })
  const png = new Uint8Array([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3])
  expect(h.pending[1].command).toBe('read_clipboard_paste_image')
  h.pending[1].resolve(png)
  await setImmediate()
  expect(h.pending[2].command).toBe('read_clipboard_text')
  h.pending[2].resolve('caption')
  await setImmediate()
  const transfer = h.outputs[0].clipboardData
  expect(transfer.files[0].name).toBe('clipboard.png')
  expect(transfer.files[0].type).toBe('image/png')
  expect([...new Uint8Array(await transfer.files[0].arrayBuffer())]).toEqual([...png])
  expect(transfer.getData('text/plain')).toBe('caption')
})

it('refreshes native image state after copy even inside the throttle window', async () => {
  const h = harness()
  h.trigger('focus')
  expect(h.pending).toHaveLength(1)
  h.pending[0].resolve(false)
  await setImmediate()
  h.trigger('copy')
  await setImmediate()
  expect(h.pending).toHaveLength(2)
  expect(h.pending[1].command).toBe('read_clipboard_native_image_state')
  h.pending[1].resolve(true)
  await setImmediate()
  const keydown = {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    code: 'KeyV',
    preventDefault() { this.prevented = true },
  }
  h.trigger('keydown', keydown)
  expect(keydown.prevented).toBe(true)
})

it('leaves ctrl+V to the browser when the clipboard has no native bitmap', async () => {
  const h = harness()
  h.trigger('focus')
  h.pending[0].resolve(false)
  await setImmediate()
  const keydown = {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    code: 'KeyV',
    preventDefault() { this.prevented = true },
  }
  h.trigger('keydown', keydown)
  expect(keydown.prevented).toBeUndefined()
  expect(h.pending).toHaveLength(1)
})

it('exposes webUtils.getPathForFile with the same semantics as pathFor', async () => {
  const h = harness()
  const native = new File(['x'], 'native.txt', { type: 'text/plain' })
  Object.defineProperty(native, 'path', { value: '/fixture/native.txt' })
  expect(h.window.webUtils.getPathForFile(native)).toBe('/fixture/native.txt')
  expect(h.window.webUtils.getPathForFile(null)).toBe('')
  expect(h.window.webUtils.getPathForFile(undefined)).toBe('')
  const plain = new File(['y'], 'plain.txt', { type: 'text/plain' })
  expect(h.window.webUtils.getPathForFile(plain)).toBe('')
  h.paste([new File(['z'], 'readme.txt', { type: 'text/plain' })])
  h.pending[0].resolve([{ path: '/fixture/readme.txt', name: 'readme.txt', is_dir: false }])
  await setImmediate()
  const file = h.outputs[0].clipboardData.files[0]
  expect(h.window.webUtils.getPathForFile(file)).toBe('/fixture/readme.txt')
  expect(h.window.webUtils.getPathForFile(file)).toBe(h.window.__DSH_HOST_PATHS__.pathFor(file))
})
