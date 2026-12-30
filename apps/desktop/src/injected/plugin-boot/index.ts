import { getTauriInternals } from '../tauri-internals'

interface BootShell {
  window?: string
  guest?: string
}

interface BootNode {
  children: ArrayLike<BootNode>
  textContent: string | null
}

const FAILURE_TITLE = 'Failed to load plugins'
// 上报失败时有界重试：失败卡片还在页面上，壳层却收不到事件就永远不会切错误页。
const REPORT_ATTEMPTS = 3
const OBSERVE_THROTTLE_MS = 150
const POLL_INTERVAL_MS = 1000
const NO_BOOT_TIMEOUT_MS = 15000
const MAX_WATCH_TIMEOUT_MS = 120000

function installPluginBootWatcher(): void {
  const ipc = getTauriInternals()
  const shell = (globalThis as { __DSH_SHELL__?: BootShell }).__DSH_SHELL__
  if (!ipc || !shell?.window || !shell.guest)
    return
  const tauri = ipc
  const shellWindow = shell.window
  const shellGuest = shell.guest

  let stopped = false
  let sawBoot = false
  let reporting = false
  let attempts = 0
  let observer: MutationObserver | undefined
  let timer: ReturnType<typeof setInterval> | undefined
  let evaluateTimer: ReturnType<typeof setTimeout> | undefined
  let bootTimeout: ReturnType<typeof setTimeout> | undefined
  let maxWatchTimeout: ReturnType<typeof setTimeout> | undefined
  let lastEvaluateAt = 0

  function stop(): void {
    if (stopped)
      return
    stopped = true
    observer?.disconnect()
    if (timer !== undefined)
      clearInterval(timer)
    if (evaluateTimer !== undefined)
      clearTimeout(evaluateTimer)
    if (bootTimeout !== undefined)
      clearTimeout(bootTimeout)
    if (maxWatchTimeout !== undefined)
      clearTimeout(maxWatchTimeout)
    window.removeEventListener('pagehide', stop)
  }

  // 逐叶子取文本并按行拼接：官方失败卡片是「标题 + 逐项状态行」的多行结构，
  // 壳层与 Rust 侧的插件定位都依赖这些行边界（压成单行会丢掉包名上下文）。
  function lines(node: BootNode, out: string[]): string[] {
    if (node.children.length === 0) {
      const text = (node.textContent ?? '').trim()
      if (text !== '')
        out.push(text)
      return out
    }
    for (const child of Array.from(node.children)) {
      lines(child, out)
    }
    return out
  }

  function failureDetail(boot: BootNode): string | null {
    const rows = lines(boot, [])
    const at = rows.findIndex(row => row.includes(FAILURE_TITLE))
    return at < 0 ? null : rows.slice(at).join('\n')
  }

  function report(detail: string): void {
    // 上报在飞时不再发第二个请求：观察器与轮询会重复命中同一张失败卡片。
    if (reporting)
      return
    reporting = true
    attempts += 1
    tauri.invoke('plugin:event|emit_to', {
      target: { kind: 'Window', label: shellWindow },
      event: 'dsh://plugin-boot:failed',
      payload: { label: shellGuest, detail },
    }).then(
      () => {
        stop()
      },
      (error: unknown) => {
        console.warn('[boot] failed to report the plugin failure page', error)
        reporting = false
        if (attempts >= REPORT_ATTEMPTS)
          stop()
      },
    )
  }

  function evaluate(): void {
    if (stopped)
      return
    lastEvaluateAt = Date.now()
    const boot = document.querySelector('[data-dsh-boot]') as unknown as BootNode | null
    if (boot === null) {
      if (sawBoot)
        stop()
      return
    }
    sawBoot = true
    const detail = failureDetail(boot)
    if (detail !== null)
      report(detail)
  }

  // 观察回调 150ms 节流合批：流式输出的文本变化不值得每次都全树查询；
  // 文档级不监听 characterData（失败行文本补齐靠 childList 变化与 1s 轮询兜底）。
  function scheduleEvaluate(): void {
    if (stopped)
      return
    const wait = OBSERVE_THROTTLE_MS - (Date.now() - lastEvaluateAt)
    if (wait <= 0) {
      evaluate()
      return
    }
    if (evaluateTimer !== undefined)
      return
    evaluateTimer = setTimeout(() => {
      evaluateTimer = undefined
      evaluate()
    }, wait)
  }

  observer = new MutationObserver(scheduleEvaluate)
  try {
    observer.observe(document, { childList: true, subtree: true })
  }
  catch (error) {
    console.warn('[boot] cannot observe the document', error)
  }
  timer = setInterval(evaluate, POLL_INTERVAL_MS)
  // 兜底停止：若页面快到根本没渲染过 boot 元素，15s 后停止空转观察与轮询，
  // 否则整个会话都会被拖着（流式输出、文件树展开全触发 evaluate）。
  bootTimeout = setTimeout(() => {
    if (!sawBoot)
      stop()
  }, NO_BOOT_TIMEOUT_MS)
  maxWatchTimeout = setTimeout(stop, MAX_WATCH_TIMEOUT_MS)
  window.addEventListener('pagehide', stop)
  evaluate()
}

installPluginBootWatcher()
