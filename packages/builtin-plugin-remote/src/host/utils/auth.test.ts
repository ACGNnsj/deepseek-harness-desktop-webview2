import { createHmac } from 'node:crypto'
import { describe, expect, it } from 'vitest'
import {
  DEVICE_SESSION_TTL_MS,
  isSessionOrDeviceTokenPrefix,
  rateLimitAfterFailure,
  rateLimitBlockedMs,
  SESSION_TTL_MS,
  signDeviceSession,
  signSession,
  tokenMatches,
  verifyDeviceSession,
  verifySession,
} from './auth'

describe('remote session and device tokens', () => {
  const secret = 'test-session-secret-0123456789abcdef'
  const now = 1_700_000_000_000

  it('signs device sessions with bounded 90-day TTL and domain-separated d1 prefix', () => {
    const ticket = signDeviceSession(secret, now)
    expect(ticket.issuedAt).toBe(now)
    expect(ticket.expiresAt).toBe(now + DEVICE_SESSION_TTL_MS)
    expect(ticket.value.startsWith(`d1.${now}.${now + DEVICE_SESSION_TTL_MS}.`)).toBe(true)
    expect(verifyDeviceSession(ticket.value, secret, now)).toBe(true)
    expect(verifyDeviceSession(ticket.value, secret, ticket.expiresAt - 1)).toBe(true)
  })

  it('rejects expired device sessions and rotated secrets', () => {
    const ticket = signDeviceSession(secret, now, 60_000)
    expect(verifyDeviceSession(ticket.value, secret, now + 59_999)).toBe(true)
    expect(verifyDeviceSession(ticket.value, secret, now + 60_000)).toBe(false)
    expect(verifyDeviceSession(ticket.value, 'rotated-secret', now)).toBe(false)
  })

  it('rejects legacy never-expiring v1.*.0.* and d1.*.0.* device tokens', () => {
    const legacyV1Mac = createHmac('sha256', secret).update(`v1.${now}.0`).digest('hex')
    const legacyD1Mac = createHmac('sha256', secret).update(`d1.${now}.0`).digest('hex')
    expect(verifyDeviceSession(`v1.${now}.0.${legacyV1Mac}`, secret, now)).toBe(false)
    expect(verifyDeviceSession(`d1.${now}.0.${legacyD1Mac}`, secret, now)).toBe(false)
  })

  it('enforces domain separation between browser sessions (v1) and device sessions (d1)', () => {
    const session = signSession(secret, now)
    const device = signDeviceSession(secret, now)
    expect(session.expiresAt).toBe(now + SESSION_TTL_MS)
    expect(verifySession(session.value, secret, now)).toBe(true)
    expect(verifyDeviceSession(session.value, secret, now)).toBe(false)
    expect(verifySession(device.value, secret, now)).toBe(false)
  })

  it('recognizes both v1 and d1 prefixes for gateway redirect handling', () => {
    expect(isSessionOrDeviceTokenPrefix('d1.1.2.abc')).toBe(true)
    expect(isSessionOrDeviceTokenPrefix('v1.1.2.abc')).toBe(true)
    expect(isSessionOrDeviceTokenPrefix('AB23CD45')).toBe(false)
    expect(isSessionOrDeviceTokenPrefix(undefined)).toBe(false)
  })

  it('matches link tokens case-insensitively and enforces rate limiting', () => {
    expect(tokenMatches('ab23cd45', 'AB23CD45')).toBe(true)
    expect(tokenMatches('wrong', 'AB23CD45')).toBe(false)

    let record = rateLimitAfterFailure(undefined, now, 2, 5_000)
    expect(rateLimitBlockedMs(record, now)).toBe(0)
    record = rateLimitAfterFailure(record, now + 100, 2, 5_000)
    expect(rateLimitBlockedMs(record, now + 100)).toBe(5_000)
    expect(rateLimitBlockedMs(record, now + 5_100)).toBe(0)
  })
})
