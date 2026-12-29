import type { RemoteAuthFailureRecord, RemoteSessionTicket } from '../types/index'
import { Buffer } from 'node:buffer'
import { createHmac, randomBytes, randomInt, timingSafeEqual } from 'node:crypto'

export const SESSION_TTL_MS = 30 * 24 * 60 * 60 * 1000

export const DEVICE_SESSION_TTL_MS = 90 * 24 * 60 * 60 * 1000

const AUTH_FAILURE_LIMIT = 5

const AUTH_BAN_MS = 5 * 60 * 1000

const SECRET_BYTES = 32

const LINK_TOKEN_LENGTH = 8

const LINK_TOKEN_ALPHABET = '23456789ABCDEFGHJKLMNPQRSTUVWXYZ'

const SESSION_VERSION = 'v1'

const DEVICE_SESSION_VERSION = 'd1'

export function signSession(secret: string, now: number, ttlMs = SESSION_TTL_MS): RemoteSessionTicket {
  return signTicket(SESSION_VERSION, secret, now, now + ttlMs)
}

export function signDeviceSession(secret: string, now: number, ttlMs = DEVICE_SESSION_TTL_MS): RemoteSessionTicket {
  return signTicket(DEVICE_SESSION_VERSION, secret, now, now + ttlMs)
}

export function verifySession(value: string | undefined, secret: string, now: number): boolean {
  return verifyTicket(SESSION_VERSION, value, secret, now)
}

export function verifyDeviceSession(value: string | undefined, secret: string, now: number): boolean {
  return verifyTicket(DEVICE_SESSION_VERSION, value, secret, now)
}

export function isSessionOrDeviceTokenPrefix(value: string | undefined): boolean {
  return value !== undefined && (value.startsWith(`${DEVICE_SESSION_VERSION}.`) || value.startsWith(`${SESSION_VERSION}.`))
}

function signTicket(version: string, secret: string, issuedAt: number, expiresAt: number): RemoteSessionTicket {
  return { value: `${version}.${issuedAt}.${expiresAt}.${signatureOf(version, secret, issuedAt, expiresAt)}`, issuedAt, expiresAt }
}

function verifyTicket(expectedVersion: string, value: string | undefined, secret: string, now: number): boolean {
  if (value === undefined || secret === '')
    return false
  const segments = value.split('.')
  const version = segments[0]
  const issuedAt = Number(segments[1])
  const expiresAt = Number(segments[2])
  const mac = segments[3]
  if (segments.length !== 4 || version !== expectedVersion || mac === undefined
    || !Number.isSafeInteger(issuedAt) || issuedAt < 0 || !Number.isSafeInteger(expiresAt)
    || expiresAt <= now || expiresAt <= issuedAt) {
    return false
  }
  return matches(Buffer.from(signatureOf(expectedVersion, secret, issuedAt, expiresAt)), Buffer.from(mac))
}

export function createLinkToken(): string {
  return Array.from({ length: LINK_TOKEN_LENGTH }, () => LINK_TOKEN_ALPHABET[randomInt(LINK_TOKEN_ALPHABET.length)]).join('')
}

export function createSessionSecret(): string {
  return randomBytes(SECRET_BYTES).toString('base64url')
}

export function tokenMatches(provided: string | undefined, expected: string | null): boolean {
  if (provided === undefined || expected === null || expected === '')
    return false
  const candidate = /^[2-9A-HJ-NP-Z]{8}$/u.test(expected) && /^[2-9A-HJ-NP-Za-hj-np-z]{8}$/u.test(provided) ? provided.toUpperCase() : provided
  return matches(Buffer.from(candidate), Buffer.from(expected))
}

export function rateLimitAfterFailure(
  record: RemoteAuthFailureRecord | undefined,
  now: number,
  limit = AUTH_FAILURE_LIMIT,
  banMs = AUTH_BAN_MS,
): RemoteAuthFailureRecord {
  const base = record === undefined || (record.bannedUntil > 0 && record.bannedUntil <= now) ? 0 : record.failures
  const failures = base + 1
  return failures >= limit ? { failures: 0, bannedUntil: now + banMs } : { failures, bannedUntil: 0 }
}

export function rateLimitBlockedMs(record: RemoteAuthFailureRecord | undefined, now: number): number {
  return record === undefined ? 0 : Math.max(0, record.bannedUntil - now)
}

function signatureOf(version: string, secret: string, issuedAt: number, expiresAt: number): string {
  return createHmac('sha256', secret).update(`${version}.${issuedAt}.${expiresAt}`).digest('hex')
}

function matches(left: Buffer, right: Buffer): boolean {
  return left.length === right.length && timingSafeEqual(left, right)
}
