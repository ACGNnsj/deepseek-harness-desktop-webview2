import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { readHostKeyRecords } from './known-hosts.utils'

const dirs: string[] = []

function makeTempDir(): string {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-known-hosts-'))
  dirs.push(dir)
  return dir
}

afterEach(() => {
  while (dirs.length > 0)
    rmSync(dirs.pop()!, { recursive: true, force: true })
})

describe('readHostKeyRecords', () => {
  it('returns an empty list when the file does not exist', async () => {
    const dir = makeTempDir()
    await expect(readHostKeyRecords(join(dir, 'missing.json'))).resolves.toEqual([])
  })

  it('fails closed when known-hosts.json contains corrupted JSON', async () => {
    const dir = makeTempDir()
    const file = join(dir, 'known-hosts.json')
    writeFileSync(file, '{corrupted json', 'utf8')
    await expect(readHostKeyRecords(file)).rejects.toThrow('known-hosts file is corrupted')
  })

  it('fails closed when known-hosts.json is not a JSON array', async () => {
    const dir = makeTempDir()
    const file = join(dir, 'known-hosts.json')
    writeFileSync(file, JSON.stringify({ host: 'example.com' }), 'utf8')
    await expect(readHostKeyRecords(file)).rejects.toThrow('known-hosts file has invalid format')
  })

  it('fails closed when known-hosts.json contains malformed records', async () => {
    const dir = makeTempDir()
    const file = join(dir, 'known-hosts.json')
    writeFileSync(file, JSON.stringify([{ machineId: '', fingerprint: 'SHA256:abc' }]), 'utf8')
    await expect(readHostKeyRecords(file)).rejects.toThrow('known-hosts file contains malformed record')
  })
})
