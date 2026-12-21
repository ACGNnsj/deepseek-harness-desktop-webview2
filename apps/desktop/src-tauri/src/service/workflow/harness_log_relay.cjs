'use strict'

const fs = require('node:fs')

const target = process.env.DSH_LOG_RELAY_PATH
const maxBytes = Number(process.env.DSH_LOG_RELAY_MAX_BYTES)
const backups = Number(process.env.DSH_LOG_RELAY_BACKUPS)
if (!target || !Number.isSafeInteger(maxBytes) || maxBytes <= 0
  || !Number.isInteger(backups) || backups < 0) {
  process.exit(2)
}

let fd = -1
let size = 0
let pending = Buffer.alloc(0)
let rotateRetryAt = 0
let retryTimer = null
let stopping = false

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

function writePendingSlice(slice) {
  try {
    writeBytes(slice)
  }
  catch (error) {
    const written = error && typeof error === 'object' && Number.isInteger(error.logRelayPartialBytes)
      ? error.logRelayPartialBytes
      : 0
    pending = pending.subarray(written)
    throw error
  }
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

function scheduleRetry() {
  if (retryTimer !== null)
    return
  retryTimer = setTimeout(() => {
    retryTimer = null
    try {
      flush(stopping)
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
      scheduleRetry()
    }
  }, 100)
}

function stop() {
  cancelRetry()
  closeFd()
  process.exit(0)
}

function finishInput() {
  stopping = true
  try {
    flush(true)
    stop()
  }
  catch {
    // 输入已结束但磁盘暂时不可写：保留剩余字节按周期重试，不打断当前批次。
    closeFd()
    scheduleRetry()
  }
}

process.stdin.on('data', (chunk) => {
  try {
    pending = pending.length === 0 ? chunk : Buffer.concat([pending, chunk])
    flush(false)
    cancelRetry()
  }
  catch {
    // 日志写入失败时保留未写字节并按周期重试，同时继续消费 stdin 避免 Harness 收到 EPIPE。
    closeFd()
    scheduleRetry()
  }
})
process.stdin.on('end', finishInput)
process.stdin.on('error', finishInput)
