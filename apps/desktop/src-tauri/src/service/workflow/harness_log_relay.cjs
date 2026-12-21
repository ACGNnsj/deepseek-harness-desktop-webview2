'use strict'

const fs = require('node:fs')

const target = process.env.DSH_LOG_RELAY_PATH
const maxBytes = Number(process.env.DSH_LOG_RELAY_MAX_BYTES)
const backups = Number(process.env.DSH_LOG_RELAY_BACKUPS)
if (!target || !Number.isSafeInteger(maxBytes) || maxBytes <= 0
  || !Number.isInteger(backups) || backups < 0) {
  process.exit(2)
}

let fd = fs.openSync(target, 'a')
let size = fs.fstatSync(fd).size
let pending = Buffer.alloc(0)

function backupPath(index) {
  return `${target}.${index}`
}

function rotate() {
  if (size === 0)
    return
  fs.closeSync(fd)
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
  }
  catch (error) {
    try {
      fd = fs.openSync(target, 'a')
      size = fs.fstatSync(fd).size
    }
    catch {}
    throw error
  }
  fd = fs.openSync(target, 'a')
  size = 0
}

function writeBytes(buffer) {
  let offset = 0
  while (offset < buffer.length) {
    const written = fs.writeSync(fd, buffer, offset, buffer.length - offset)
    if (written <= 0)
      throw new Error('log relay write made no progress')
    offset += written
    size += written
  }
}

function flush(final) {
  while (true) {
    const newline = pending.indexOf(0x0a)
    if (newline < 0)
      break
    const line = pending.subarray(0, newline + 1)
    if (size > 0 && size + line.length > maxBytes)
      rotate()
    writeBytes(line)
    pending = pending.subarray(newline + 1)
  }
  if (pending.length > maxBytes || (final && pending.length > 0)) {
    if (size > 0 && size + pending.length > maxBytes)
      rotate()
    writeBytes(pending)
    pending = Buffer.alloc(0)
  }
}

function stop(code) {
  try {
    fs.closeSync(fd)
  }
  catch {}
  process.exit(code)
}

process.stdin.on('data', (chunk) => {
  try {
    pending = pending.length === 0 ? chunk : Buffer.concat([pending, chunk])
    flush(false)
  }
  catch {
    stop(1)
  }
})
process.stdin.on('end', () => {
  try {
    flush(true)
    stop(0)
  }
  catch {
    stop(1)
  }
})
process.stdin.on('error', () => {
  try {
    flush(true)
  }
  catch {}
  stop(0)
})
