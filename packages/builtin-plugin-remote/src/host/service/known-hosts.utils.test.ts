import { Buffer } from 'node:buffer'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { fingerprintHostKey, isValidHostKeyFingerprint, readHostKeyRecords } from './known-hosts.utils'

const dirs: string[] = []
const validFingerprint = fingerprintHostKey(Buffer.from('ssh-ed25519-test-host-key'))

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

  it('reads valid host key records with or without firstSeenAt', async () => {
    const dir = makeTempDir()
    const file = join(dir, 'known-hosts.json')
    const records = [
      { machineId: 'm-1', fingerprint: validFingerprint },
      { machineId: 'm-2', fingerprint: validFingerprint, firstSeenAt: 1_700_000_000_000 },
    ]
    writeFileSync(file, JSON.stringify(records), 'utf8')
    await expect(readHostKeyRecords(file)).resolves.toEqual(records)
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

  it('fails closed when known-hosts.json contains malformed records or invalid fingerprints', async () => {
    const dir = makeTempDir()
    const file = join(dir, 'known-hosts.json')
    writeFileSync(file, JSON.stringify([{ machineId: '', fingerprint: validFingerprint }]), 'utf8')
    await expect(readHostKeyRecords(file)).rejects.toThrow('known-hosts file contains malformed record')

    writeFileSync(file, JSON.stringify([{ machineId: 'm-1', fingerprint: 'SHA256:short' }]), 'utf8')
    await expect(readHostKeyRecords(file)).rejects.toThrow('known-hosts file contains malformed record')

    writeFileSync(file, JSON.stringify([{ machineId: 'm-1', fingerprint: validFingerprint, firstSeenAt: -1 }]), 'utf8')
    await expect(readHostKeyRecords(file)).rejects.toThrow('known-hosts file contains malformed record')
  })

  it('validates canonical SHA256 host key fingerprints', () => {
    expect(isValidHostKeyFingerprint(validFingerprint)).toBe(true)
    expect(isValidHostKeyFingerprint('SHA256:not-a-full-digest')).toBe(false)
    expect(isValidHostKeyFingerprint('MD5:00:11:22')).toBe(false)
  })
})
