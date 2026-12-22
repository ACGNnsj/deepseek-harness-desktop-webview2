'use strict'

const fs = require('node:fs')
const { URL } = require('node:url')

const target = process.env.DSH_LOG_RELAY_PATH
const maxBytes = Number(process.env.DSH_LOG_RELAY_MAX_BYTES)
const backups = Number(process.env.DSH_LOG_RELAY_BACKUPS)
if (!target || !Number.isSafeInteger(maxBytes) || maxBytes <= 0
  || !Number.isInteger(backups) || backups < 0) {
  process.exit(2)
}

const expectedPort = (() => {
  const value = Number(process.env.DSH_LOG_RELAY_PORT)
  return Number.isInteger(value) && value > 0 && value <= 65535 ? value : null
})()
const ownerPidValue = process.env.DSH_LOG_RELAY_HARNESS_PID
const ownerStart = process.env.DSH_LOG_RELAY_HARNESS_START
const ownerPid = Number(ownerPidValue)
const ownerTracked = ownerPidValue !== undefined || ownerStart !== undefined
if (ownerTracked && (!Number.isSafeInteger(ownerPid) || ownerPid <= 0
  || !/^\d+$/.test(ownerStart || ''))) {
  process.exit(2)
}
const controlLineLimit = Math.min(maxBytes, 64 * 1024)
const pendingLimit = maxBytes * 2 + controlLineLimit * 2
const DUPLICATE_MARKER = Buffer.from('duplicate loader entry')

function isLaunchUrlLine(line) {
  const text = line.toString('utf8').trim()
  const prefix = 'dsh web: '
  if (!text.startsWith(prefix))
    return false
  if (expectedPort === null)
    return true
  try {
    const url = new URL(text.slice(prefix.length).trim())
    if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1'
      || url.port !== String(expectedPort) || url.pathname !== '/'
      || url.username !== '' || url.password !== '' || url.hash !== '')
      return false
    const tokens = [...url.searchParams.entries()].filter(([key]) => key === 'token')
    return tokens.length === 1 && Boolean(tokens[0][1])
  }
  catch {
    return false
  }
}

let fd = -1
let size = 0
let pending = Buffer.alloc(0)
let pendingHeadPartial = false
let rotateRetryAt = 0
let retryTimer = null
let ownerTimer = null
let stopping = false
let backlogAfterFailure = false
let controlRecorded = false
const controlPath = `${target}.control`

try {
  fs.writeFileSync(controlPath, Buffer.alloc(0))
}
catch {
  // 控制旁路在首条控制行落盘时仍会重新截断写入。
}

function backupPath(index) {
  return `${target}.${index}`
}

function closeFd() {
  if (fd < 0)
    return
  try {
    fs.closeSync(fd)
  }
  catch {
    // 关闭失败不阻断后续重新打开与持续读取。
  }
  fd = -1
}

function reopen() {
  const next = fs.openSync(target, 'a')
  let nextSize = 0
  try {
    nextSize = fs.fstatSync(next).size
  }
  catch (error) {
    try {
      fs.closeSync(next)
    }
    catch {
      // 关闭失败不能覆盖 fstat 的原始错误。
    }
    throw error
  }
  fd = next
  size = nextSize
}

try {
  reopen()
}
catch {
  // 初始打开失败留待首个数据块重试，保持管道读端存活以避免 Harness 收到 EPIPE。
  fd = -1
  size = 0
}

function rotationDue(additionalBytes) {
  return size > 0 && size + additionalBytes > maxBytes && size >= rotateRetryAt
}

function rotate() {
  if (size === 0)
    return
  closeFd()
  try {
    if (backups > 0) {
      fs.rmSync(backupPath(backups), { force: true })
      for (let index = backups - 1; index >= 1; index -= 1) {
        const from = backupPath(index)
        const to = backupPath(index + 1)
        if (fs.existsSync(from)) {
          fs.rmSync(to, { force: true })
          fs.renameSync(from, to)
        }
      }
      fs.rmSync(backupPath(1), { force: true })
      fs.renameSync(target, backupPath(1))
    }
    else {
      fs.rmSync(target, { force: true })
    }
    rotateRetryAt = 0
  }
  catch {
    // 轮转失败后至少再增长一个上限才重试，避免逐行重跑破坏性备份移位。
    rotateRetryAt = size + maxBytes
  }
  try {
    reopen()
  }
  catch {
    // 重新打开失败时由下一次写入重试恢复，期间继续消费 stdin。
    fd = -1
    size = 0
  }
}

function writeBytes(buffer) {
  let offset = 0
  try {
    while (offset < buffer.length) {
      if (fd < 0)
        reopen()
      const written = fs.writeSync(fd, buffer, offset, buffer.length - offset)
      if (written <= 0)
        throw new Error('log relay write made no progress')
      offset += written
      size += written
    }
  }
  catch (error) {
    if (error && typeof error === 'object')
      error.logRelayPartialBytes = offset
    throw error
  }
}

function recordControlLine(slice) {
  if (controlRecorded || slice.length > controlLineLimit || slice[slice.length - 1] !== 0x0a)
    return
  const control = expectedPort !== null
    ? isLaunchUrlLine(slice)
    : slice.indexOf(DUPLICATE_MARKER) >= 0
  if (!control)
    return
  // 先于主日志落盘：清空与追加竞态时，清空方仍能从旁路恢复这条控制行。
  try {
    fs.writeFileSync(controlPath, slice)
    controlRecorded = true
  }
  catch {
    // 旁路写入失败不得阻断主日志写入。
  }
}

function writePendingSlice(slice) {
  recordControlLine(slice)
  try {
    writeBytes(slice)
    pendingHeadPartial = false
  }
  catch (error) {
    const written = error && typeof error === 'object' && Number.isInteger(error.logRelayPartialBytes)
      ? error.logRelayPartialBytes
      : 0
    if (written > 0)
      pendingHeadPartial = pending[written - 1] !== 0x0a
    pending = pending.subarray(written)
    if (pending.length === 0)
      pendingHeadPartial = false
    throw error
  }
}

function pendingHeadRange(buffer) {
  const firstNewline = buffer.indexOf(0x0a)
  const headEnd = pendingHeadPartial ? firstNewline + 1 : 0
  const headActive = pendingHeadPartial && headEnd > 0
  const headStart = headActive ? Math.max(0, headEnd - maxBytes) : 0
  return { headActive, headEnd, headStart }
}

function collectPendingControls(buffer, headEnd, completeEnd) {
  const controls = []
  let used = 0
  let foundLaunchUrl = false
  let foundDuplicate = false
  for (let pos = headEnd; pos < completeEnd;) {
    const nl = buffer.indexOf(0x0a, pos) + 1
    const len = nl - pos
    let matched = false
    if (len <= controlLineLimit) {
      const line = buffer.subarray(pos, nl)
      if (!foundLaunchUrl && isLaunchUrlLine(line)) {
        foundLaunchUrl = true
        matched = true
      }
      if (!foundDuplicate && line.indexOf(DUPLICATE_MARKER) >= 0) {
        foundDuplicate = true
        matched = true
      }
    }
    if (matched) {
      controls.push([pos, nl])
      used += len
    }
    pos = nl
  }
  return { controls, used }
}

function collectPendingDiagnostics(buffer, headEnd, completeEnd, budget, controls) {
  const diagnostics = []
  let remaining = budget
  let scanEnd = completeEnd
  const controlStarts = new Set(controls.map(([rangeStart]) => rangeStart))
  while (scanEnd > headEnd && diagnostics.length < 1024 && remaining > 0) {
    const previousNewline = scanEnd >= 2 ? buffer.lastIndexOf(0x0a, scanEnd - 2) : -1
    const scanStart = previousNewline + 1
    if (scanStart < headEnd)
      break
    if (controlStarts.has(scanStart)) {
      scanEnd = scanStart
      continue
    }
    const len = scanEnd - scanStart
    if (len > remaining)
      break
    diagnostics.push([scanStart, scanEnd])
    remaining -= len
    scanEnd = scanStart
  }
  return diagnostics.reverse()
}

function appendPendingRanges(pieces, buffer, ranges) {
  for (const [rangeStart, rangeEnd] of ranges)
    pieces.push(buffer.subarray(rangeStart, rangeEnd))
}

function trimPending() {
  if (pending.length <= pendingLimit)
    return
  const completeEnd = pending.lastIndexOf(0x0a) + 1
  const { headActive, headEnd, headStart } = pendingHeadRange(pending)
  const { controls, used: controlBytes } = collectPendingControls(pending, headEnd, completeEnd)
  const tailStart = completeEnd < pending.length
    ? Math.max(completeEnd, pending.length - maxBytes)
    : pending.length
  const used = (headActive ? headEnd - headStart : 0) + controlBytes + pending.length - tailStart
  const diagnostics = collectPendingDiagnostics(
    pending,
    headEnd,
    completeEnd,
    pendingLimit - used,
    controls,
  )
  const pieces = []
  if (headActive)
    pieces.push(pending.subarray(headStart, headEnd))
  appendPendingRanges(pieces, pending, diagnostics)
  appendPendingRanges(pieces, pending, controls)
  if (tailStart < pending.length)
    pieces.push(pending.subarray(tailStart))
  pending = Buffer.concat(pieces)
  pendingHeadPartial = headActive || (pendingHeadPartial && completeEnd === 0)
}

function flush(final) {
  while (true) {
    const newline = pending.indexOf(0x0a)
    if (newline < 0)
      break
    const line = pending.subarray(0, newline + 1)
    if (rotationDue(line.length))
      rotate()
    writePendingSlice(line)
    pending = pending.subarray(newline + 1)
  }
  if (pending.length > maxBytes || (final && pending.length > 0)) {
    if (rotationDue(pending.length))
      rotate()
    writePendingSlice(pending)
    pending = Buffer.alloc(0)
  }
}

function cancelRetry() {
  if (retryTimer !== null) {
    clearTimeout(retryTimer)
    retryTimer = null
  }
}

function ownerAlive() {
  if (!ownerTracked)
    return true
  try {
    const stat = fs.readFileSync(`/proc/${ownerPid}/stat`, 'utf8')
    const fields = stat.slice(stat.lastIndexOf(')') + 1).trim().split(/\s+/)
    return fields[19] === ownerStart && fields[0] !== 'Z' && fields[0] !== 'X'
  }
  catch {
    return false
  }
}

function releaseAfterOwnerExit() {
  if (backlogAfterFailure) {
    // 所属 Harness 已退出：写盘失败留下的积压不再重试，避免停服后回写旧日志。
    stop()
    return
  }
  stopping = true
  cancelRetry()
  try {
    flush(true)
  }
  catch {
    closeFd()
  }
  stop()
}

function watchOwner() {
  if (!ownerTracked || ownerTimer !== null)
    return
  ownerTimer = setInterval(() => {
    if (!ownerAlive())
      releaseAfterOwnerExit()
  }, 100)
}

function scheduleRetry() {
  if (retryTimer !== null)
    return
  retryTimer = setTimeout(() => {
    retryTimer = null
    if (!ownerAlive()) {
      // 所属 Harness 代已退出：不再重试写盘，避免停服后泄漏或污染下一代日志。
      stop()
      return
    }
    try {
      flush(stopping)
      if (pending.length === 0)
        backlogAfterFailure = false
      if (pending.length === 0) {
        if (stopping)
          stop()
      }
      else if (stopping) {
        scheduleRetry()
      }
    }
    catch {
      // 周期重试仍失败时保留未写数据，等待下一个重试窗口。
      closeFd()
      trimPending()
      scheduleRetry()
    }
  }, 100)
}

function stop() {
  cancelRetry()
  if (ownerTimer !== null) {
    clearInterval(ownerTimer)
    ownerTimer = null
  }
  closeFd()
  process.exit(0)
}

function finishInput() {
  if (backlogAfterFailure && !ownerAlive()) {
    stop()
    return
  }
  stopping = true
  try {
    flush(true)
    backlogAfterFailure = pending.length > 0
    stop()
  }
  catch {
    // 输入已结束但磁盘暂时不可写：保留剩余字节按周期重试，不打断当前批次。
    backlogAfterFailure = true
    closeFd()
    trimPending()
    scheduleRetry()
  }
}

process.stdin.on('data', (chunk) => {
  if (backlogAfterFailure && !ownerAlive()) {
    stop()
    return
  }
  try {
    if (pending.length === 0)
      pendingHeadPartial = false
    pending = pending.length === 0 ? chunk : Buffer.concat([pending, chunk])
    flush(false)
    if (pending.length === 0) {
      backlogAfterFailure = false
      cancelRetry()
    }
  }
  catch {
    // 日志写入失败时保留未写字节并按周期重试，同时继续消费 stdin 避免 Harness 收到 EPIPE。
    backlogAfterFailure = true
    closeFd()
    trimPending()
    scheduleRetry()
  }
})
process.stdin.on('end', finishInput)
process.stdin.on('error', finishInput)
watchOwner()
