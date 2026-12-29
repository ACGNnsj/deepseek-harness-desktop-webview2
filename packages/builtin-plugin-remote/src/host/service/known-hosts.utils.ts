import type { Buffer } from 'node:buffer'
import type { HostKeyRecord } from './known-hosts.types'
import { createHash, randomBytes } from 'node:crypto'
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { dirname } from 'pathe'

const SHA256_FINGERPRINT_PATTERN = /^SHA256:[A-Za-z0-9+/]{43}$/u

export function fingerprintHostKey(key: Buffer): string {
  return `SHA256:${createHash('sha256').update(key).digest('base64').replace(/=+$/u, '')}`
}

export function isValidHostKeyFingerprint(value: unknown): value is string {
  return typeof value === 'string' && SHA256_FINGERPRINT_PATTERN.test(value)
}

export async function readHostKeyRecords(file: string): Promise<HostKeyRecord[]> {
  let raw: string
  try {
    raw = await readFile(file, 'utf8')
  }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT')
      return []
    throw error
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  }
  catch (error) {
    throw new Error(`known-hosts file is corrupted (${file}): ${error instanceof Error ? error.message : String(error)}`)
  }
  if (!Array.isArray(parsed))
    throw new Error(`known-hosts file has invalid format (${file}): expected array`)
  for (const record of parsed) {
    const entry = record as Partial<HostKeyRecord> | null
    if (
      typeof entry !== 'object'
      || entry === null
      || typeof entry.machineId !== 'string'
      || entry.machineId === ''
      || !isValidHostKeyFingerprint(entry.fingerprint)
      || (entry.firstSeenAt !== undefined && (!Number.isSafeInteger(entry.firstSeenAt) || entry.firstSeenAt < 0))
    ) {
      throw new Error(`known-hosts file contains malformed record (${file})`)
    }
  }
  return parsed as HostKeyRecord[]
}

export async function writeHostKeyRecords(file: string, records: HostKeyRecord[]): Promise<void> {
  await mkdir(dirname(file), { recursive: true, mode: 0o700 })
  const temp = `${file}.${randomBytes(6).toString('hex')}.tmp`
  try {
    await writeFile(temp, JSON.stringify(records, null, 2), { mode: 0o600, flag: 'wx' })
    await rename(temp, file)
  }
  catch (error) {
    await rm(temp, { force: true }).catch(() => undefined)
    throw error
  }
}
