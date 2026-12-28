import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import process from 'node:process'
import { join } from 'pathe'
import { afterAll, describe, expect, it } from 'vitest'
import { mcp, needsShellLaunch, shellCommandLine } from './mcp'

const dir = mkdtempSync(join(tmpdir(), 'dsh-mcp-check-'))
writeFileSync(join(dir, 'vectorcraft-cli.exe'), '')
afterAll(() => rmSync(dir, { recursive: true, force: true }))

function stdioRow(command: string, args: string[] = ['mcp'], serverName = 'vectorcraft') {
  return { id: `mcp-${serverName}`, serverName, transport: 'stdio' as const, disabled: false, command, args }
}

describe('mcp.check 的 stdio 命令解析', () => {
  it('windows 上省略 .exe 的路径命令不会被误报未找到', async () => {
    const command = join(dir, 'vectorcraft-cli')
    const result = await mcp.check(stdioRow(command, ['mcp'], 'broken'), { pathEnv: '', platform: 'win32', timeoutMs: 200 })
    expect(result.ok).toBe(false)
    expect(result.detail).not.toContain('not found on PATH')
    expect(result.detail).toContain('broken')
  })

  it('文件确实不存在时报告未找到', async () => {
    const command = join(dir, 'missing-cli')
    expect(await mcp.check(stdioRow(command), { pathEnv: '', platform: 'win32' }))
      .toEqual({ ok: false, detail: `${command} not found on PATH` })
  })
})

describe('mcp.check 的 stdio 启动探测', () => {
  it('启动后立即失败时把 stderr 原因写进 detail', async () => {
    const row = stdioRow(process.execPath, ['-e', 'console.error("missing --automation-read-root");process.exit(2)'], 'anicraft')
    const result = await mcp.check(row, { timeoutMs: 2000 })
    expect(result.ok).toBe(false)
    expect(result.detail).toContain('anicraft')
    expect(result.detail).toContain('missing --automation-read-root')
  })

  it('命令能常驻时判定可用', async () => {
    const row = stdioRow(process.execPath, ['-e', 'setTimeout(() => {}, 10000)'], 'vectorcraft')
    expect(await mcp.check(row, { timeoutMs: 300 })).toEqual({ ok: true, detail: process.execPath })
  })

  it('批处理扩展名判定只在 Windows 生效', () => {
    expect(needsShellLaunch('C:/a/shim.cmd', 'win32')).toBe(true)
    expect(needsShellLaunch('C:/a/shim.bat', 'win32')).toBe(true)
    expect(needsShellLaunch('C:/a/cli.exe', 'win32')).toBe(false)
    expect(needsShellLaunch('C:/a/shim.cmd', 'linux')).toBe(false)
  })

  it.runIf(process.platform === 'win32')('批处理命令经 shell 启动并回显 stderr', async () => {
    const script = join(dir, 'shim-cli.cmd')
    writeFileSync(script, '@echo off\r\necho missing --control-token 1>&2\r\nexit /b 3\r\n')
    const result = await mcp.check(stdioRow(script, [], 'photocraft'), { pathEnv: '', timeoutMs: 4000 })
    expect(result.ok).toBe(false)
    expect(result.detail).toContain('missing --control-token')
  })
})

describe('shellCommandLine', () => {
  it('escapes quotes and env expansion tokens and rejects newlines', () => {
    expect(shellCommandLine('C:/a/shim.cmd', ['--flag', 'a b & calc', '%TEMP%'])).toBe('C:/a/shim.cmd --flag "a b & calc" ""^%"TEMP"^%""')
    expect(() => shellCommandLine('C:/a/shim.cmd', ['a "b" & calc'])).toThrow(/disallowed/)
    expect(() => shellCommandLine('C:/a/shim.cmd', ['bad\ncmd'])).toThrow(/disallowed/)
  })
})
