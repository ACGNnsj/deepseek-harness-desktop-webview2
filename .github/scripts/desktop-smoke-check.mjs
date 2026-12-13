import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { mkdir, mkdtemp, readdir, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import process from 'node:process'

const binary = process.argv[2]
if (!binary || !existsSync(binary)) {
  console.error(`missing binary: ${binary ?? '(none)'}; argv[2] must point at the debug build`)
  process.exit(1)
}
const isWindows = process.platform === 'win32'
const logName = isWindows ? 'desktop.log' : path.join('dev', 'logs', 'desktop.log')
const timeoutMs = Number(process.env.DSH_SMOKE_TIMEOUT_MS ?? 120000)

async function findLog(home) {
  const roots = [
    path.join(home, 'app-data', logName),
    path.join(home, 'app-data', 'dev', 'logs', 'desktop.log'),
    path.join(home, 'app-data', 'logs', 'desktop.log'),
  ]
  for (const candidate of [...new Set(roots)]) {
    if (existsSync(candidate)) {
      return candidate
    }
  }
  const stack = [path.join(home, 'app-data')]
  while (stack.length) {
    const dir = stack.pop()
    let entries
    try {
      entries = await readdir(dir, { withFileTypes: true })
    }
    catch {
      continue
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name)
      if (entry.isDirectory()) {
        stack.push(full)
      }
      else if (entry.name === 'desktop.log') {
        return full
      }
    }
  }
  return null
}

async function waitForBoot(home, deadline) {
  while (Date.now() < deadline) {
    const logPath = await findLog(home)
    if (logPath) {
      const text = await readFile(logPath, 'utf8').catch(() => '')
      if (text.includes('STARTUP_BOOT') && (text.includes('logger_ready') || text.includes('context_ready'))) {
        return { logPath, text }
      }
    }
    await new Promise(resolve => setTimeout(resolve, 500))
  }
  return null
}

const home = await mkdtemp(path.join(tmpdir(), 'dsh-smoke-'))
let child
try {
  await mkdir(path.join(home, 'app-data'), { recursive: true })
  const env = { ...process.env, DSH_E2E_HOME: home, TAURI_WEBDRIVER_PORT: '31001' }
  if (!isWindows) {
    env.DISPLAY = env.DISPLAY ?? ':99'
  }
  child = spawn(binary, [], { cwd: process.cwd(), env, detached: !isWindows, stdio: ['ignore', 'pipe', 'pipe'] })
  let output = ''
  child.stdout.on('data', (chunk) => {
    output = (output + chunk).slice(-60000)
  })
  child.stderr.on('data', (chunk) => {
    output = (output + chunk).slice(-60000)
  })
  const boot = await waitForBoot(home, Date.now() + timeoutMs)
  if (!boot) {
    console.error('smoke failed: STARTUP_BOOT not seen before timeout')
    console.error('home:', home)
    console.error('child output tail:', output.slice(-4000))
    process.exitCode = 1
  }
  else if (child.exitCode !== null || child.signalCode !== null) {
    console.error(`smoke failed: process exited early code=${child.exitCode} signal=${child.signalCode}`)
    console.error('log:', boot.logPath)
    process.exitCode = 1
  }
  else {
    console.log(`smoke ok: STARTUP_BOOT seen in ${boot.logPath}`)
  }
}
finally {
  if (child?.pid) {
    if (isWindows) {
      const { execFile } = await import('node:child_process').catch(() => ({}))
      if (execFile) {
        await new Promise(resolve => execFile('taskkill', ['/pid', String(child.pid), '/T', '/F'], () => resolve()))
      }
    }
    else {
      try {
        process.kill(-child.pid, 'SIGKILL')
      }
      catch {
      }
    }
  }
  await rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }).catch(() => {})
}
