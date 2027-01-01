import { describe, expect, it } from 'vitest'
import {
  DEVICE_SESSION_VERSION,
  formatNotificationTag,
  isDeviceSessionToken,
  isSessionOrDeviceTokenPrefix,
  NATIVE_NOTIFICATION_EVENT,
  NOTIFICATION_CLICKED_EVENT,
  NOTIFICATION_PENDING_TAG_PREFIX,
  NOTIFICATION_TAG_PARSE_PATTERN,
  NOTIFICATION_TAG_PREFIX,
  notificationIdHash,
  parseNotificationTag,
  parseSignedTicket,
  SESSION_VERSION,
  TURN_NOTIFICATION_TAG_PATTERN,
} from './wire'

const VALID_MAC = 'a'.repeat(64)

describe('wire contract — signed tickets', () => {
  it('parses valid v1 and d1 tickets including issuedAt=0', () => {
    expect(parseSignedTicket(`${SESSION_VERSION}.0.1000.${VALID_MAC}`)).toEqual({
      version: 'v1',
      issuedAt: 0,
      expiresAt: 1000,
      mac: VALID_MAC,
    })
    expect(parseSignedTicket(`${DEVICE_SESSION_VERSION}.1700000000000.1707776000000.${VALID_MAC}`)).toEqual({
      version: 'd1',
      issuedAt: 1700000000000,
      expiresAt: 1707776000000,
      mac: VALID_MAC,
    })
  })

  it('rejects malformed or inverted-window tickets', () => {
    expect(parseSignedTicket(undefined)).toBeNull()
    expect(parseSignedTicket('')).toBeNull()
    expect(parseSignedTicket(`v2.100.200.${VALID_MAC}`)).toBeNull()
    expect(parseSignedTicket(`d1.200.200.${VALID_MAC}`)).toBeNull()
    expect(parseSignedTicket(`d1.300.200.${VALID_MAC}`)).toBeNull()
    expect(parseSignedTicket(`d1.01.200.${VALID_MAC}`)).toBeNull()
    expect(parseSignedTicket(`d1.100.200.${'A'.repeat(64)}`)).toBeNull()
    expect(parseSignedTicket(`d1.100.200.${'a'.repeat(63)}`)).toBeNull()
    expect(parseSignedTicket(`d1.100.9007199254740992.${VALID_MAC}`)).toBeNull()
  })

  it('validates device session tokens and version prefixes', () => {
    const deviceToken = `${DEVICE_SESSION_VERSION}.100.200.${VALID_MAC}`
    const sessionToken = `${SESSION_VERSION}.100.200.${VALID_MAC}`

    expect(isDeviceSessionToken(deviceToken)).toBe(true)
    expect(isDeviceSessionToken(sessionToken)).toBe(false)
    expect(isDeviceSessionToken(null)).toBe(false)
    expect(isDeviceSessionToken(123)).toBe(false)

    expect(isSessionOrDeviceTokenPrefix(deviceToken)).toBe(true)
    expect(isSessionOrDeviceTokenPrefix(sessionToken)).toBe(true)
    expect(isSessionOrDeviceTokenPrefix('x1.100.200')).toBe(false)
    expect(isSessionOrDeviceTokenPrefix(undefined)).toBe(false)
  })
})

describe('wire contract — notification tags, events & hash', () => {
  it('exposes canonical prefix and event constants', () => {
    expect(NOTIFICATION_TAG_PREFIX).toBe('dsh-notification')
    expect(NOTIFICATION_PENDING_TAG_PREFIX).toBe('dsh-notification-pending')
    expect(NATIVE_NOTIFICATION_EVENT).toBe('dsh://native-notification')
    expect(NOTIFICATION_CLICKED_EVENT).toBe('dsh://notification-clicked')
  })

  it('formats and parses turn and pending notification tags including hyphenated session IDs', () => {
    const turnTag = formatNotificationTag('session-abc-123', 'turn', 7)
    expect(turnTag).toBe('dsh-notification-session-abc-123-7')
    expect(TURN_NOTIFICATION_TAG_PATTERN.test(turnTag)).toBe(true)
    expect(parseNotificationTag(turnTag)).toEqual({
      kind: 'turn',
      sessionId: 'session-abc-123',
      sequence: 7,
    })

    const pendingTag = formatNotificationTag('session-abc-123', 'pending', 12)
    expect(pendingTag).toBe('dsh-notification-pending-session-abc-123-12')
    expect(TURN_NOTIFICATION_TAG_PATTERN.test(pendingTag)).toBe(false)
    expect(parseNotificationTag(pendingTag)).toEqual({
      kind: 'pending',
      sessionId: 'session-abc-123',
      sequence: 12,
    })

    const match = NOTIFICATION_TAG_PARSE_PATTERN.exec(pendingTag)
    expect(match?.[1]).toBe('pending')
    expect(match?.[2]).toBe('session-abc-123')
    expect(match?.[3]).toBe('12')
  })

  it('rejects non-matching notification tags', () => {
    expect(parseNotificationTag(undefined)).toBeNull()
    expect(parseNotificationTag('')).toBeNull()
    expect(parseNotificationTag('mobile-123-1')).toBeNull()
    expect(parseNotificationTag('dsh-notification-session-abc')).toBeNull()
  })

  it('computes stable 31-bit positive hash matching native & desktop expectations', () => {
    expect(notificationIdHash('dsh-notification-session-1')).toBe(1525991148)
    expect(notificationIdHash('')).toBe(1)
    for (const sample of ['a', 'https://localhost:3000:dsh-notification-s1-1', 'dsh-notification-pending-s2-99']) {
      const id = notificationIdHash(sample)
      expect(Number.isInteger(id)).toBe(true)
      expect(id).toBeGreaterThanOrEqual(1)
      expect(id).toBeLessThan(0x7FFFFFFF)
    }
  })
})
