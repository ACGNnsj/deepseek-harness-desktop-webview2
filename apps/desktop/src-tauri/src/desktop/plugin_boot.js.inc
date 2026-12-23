(() => {
  const ipc = window.__TAURI_INTERNALS__
  const shell = globalThis.__DSH_SHELL__
  if (!ipc || !shell || !shell.window || !shell.guest) return

  const TITLE = 'Failed to load plugins'
  // 上报失败时有界重试：失败卡片还在页面上，壳层却收不到事件就永远不会切错误页。
  const REPORT_ATTEMPTS = 3
  let stopped = false
  let sawBoot = false
  let reporting = false
  let attempts = 0
  let observer
  let timer
  let evaluateTimer
  let bootTimeout
  let lastEvaluateAt = 0

  function stop() {
    if (stopped) return
    stopped = true
    observer?.disconnect()
    clearInterval(timer)
    clearTimeout(evaluateTimer)
    clearTimeout(bootTimeout)
    window.removeEventListener('pagehide', stop)
  }

  // 逐叶子取文本并按行拼接：官方失败卡片是「标题 + 逐项状态行」的多行结构，
  // 壳层与 Rust 侧的插件定位都依赖这些行边界（压成单行会丢掉包名上下文）。
  function lines(node, out) {
    if (node.children.length === 0) {
      const text = (node.textContent ?? '').trim()
      if (text !== '') out.push(text)
      return
    }
    for (const child of node.children) lines(child, out)
    return out
  }

  function failureDetail(boot) {
    const rows = lines(boot, [])
    const at = rows.indexOf(TITLE)
    return at < 0 ? null : rows.slice(at).join('\n')
  }

  function report(detail) {
    // 上报在飞时不再发第二个请求：观察器与轮询会重复命中同一张失败卡片。
    if (reporting) return
    reporting = true
    attempts += 1
    ipc.invoke('plugin:event|emit_to', {
      target: { kind: 'Window', label: shell.window },
      event: 'dsh://plugin-boot:failed',
      payload: { label: shell.guest, detail },
    }).then(
      () => stop(),
      (error) => {
        console.warn('[boot] failed to report the plugin failure page', error)
        reporting = false
        if (attempts >= REPORT_ATTEMPTS) stop()
      },
    )
  }

  function evaluate() {
    if (stopped) return
    lastEvaluateAt = Date.now()
    const boot = document.querySelector('[data-dsh-boot]')
    if (boot === null) {
      if (sawBoot) stop()
      return
    }
    sawBoot = true
    const detail = failureDetail(boot)
    if (detail !== null) report(detail)
  }

  // 观察回调 150ms 节流合批：流式输出的文本变化不值得每次都全树查询；
  // 文档级不监听 characterData（失败行文本补齐靠 childList 变化与 1s 轮询兜底）。
  function scheduleEvaluate() {
    if (stopped) return
    const wait = 150 - (Date.now() - lastEvaluateAt)
    if (wait <= 0) {
      evaluate()
      return
    }
    if (evaluateTimer !== undefined) return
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
  timer = setInterval(evaluate, 1000)
  // 兜底停止：若页面快到根本没渲染过 boot 元素，15s 后停止空转观察与轮询，
  // 否则整个会话都会被拖着（流式输出、文件树展开全触发 evaluate）。
  bootTimeout = setTimeout(() => { if (!sawBoot) stop() }, 15000)
  window.addEventListener('pagehide', stop)
  evaluate()
})()
