/** 浏览器会话票据版本号（`v1.<issuedAt>.<expiresAt>.<hmac>`）。 */
export const SESSION_VERSION = 'v1'

/** 移动端设备会话票据版本号（`d1.<issuedAt>.<expiresAt>.<hmac>`）。 */
export const DEVICE_SESSION_VERSION = 'd1'

export type SignedTicketVersion = typeof SESSION_VERSION | typeof DEVICE_SESSION_VERSION

export interface ParsedSignedTicket {
  readonly version: SignedTicketVersion
  readonly issuedAt: number
  readonly expiresAt: number
  readonly mac: string
}

const SIGNED_TICKET_PATTERN = /^(v1|d1)\.(0|[1-9]\d{0,15})\.([1-9]\d{0,15})\.([a-f0-9]{64})$/u

/** 解析签名会话 / 设备会话票据的结构与时间窗不变量（不含 HMAC 验签）。 */
export function parseSignedTicket(value: string | undefined): ParsedSignedTicket | null {
  if (typeof value !== 'string')
    return null
  const match = SIGNED_TICKET_PATTERN.exec(value)
  if (!match || match[1] === undefined || match[2] === undefined || match[3] === undefined || match[4] === undefined)
    return null
  const issuedAt = Number(match[2])
  const expiresAt = Number(match[3])
  if (!Number.isSafeInteger(issuedAt) || !Number.isSafeInteger(expiresAt) || expiresAt <= issuedAt)
    return null
  return {
    version: match[1] as SignedTicketVersion,
    issuedAt,
    expiresAt,
    mac: match[4],
  }
}

/** 校验值是否为结构合法的移动端设备会话票据（`d1`）。 */
export function isDeviceSessionToken(value: unknown): value is string {
  const ticket = typeof value === 'string' ? parseSignedTicket(value) : null
  return ticket !== null && ticket.version === DEVICE_SESSION_VERSION
}

/** 快速判断字符串是否带有会话或设备会话票据前缀（`v1.` / `d1.`）。 */
export function isSessionOrDeviceTokenPrefix(value: string | undefined): boolean {
  return value !== undefined && (value.startsWith(`${DEVICE_SESSION_VERSION}.`) || value.startsWith(`${SESSION_VERSION}.`))
}

/** 轮次完成通知 tag 前缀与动作类型前缀。 */
export const NOTIFICATION_TAG_PREFIX = 'dsh-notification'

/** 挂起交互（审批 / 提问）通知 tag 前缀。 */
export const NOTIFICATION_PENDING_TAG_PREFIX = 'dsh-notification-pending'

/** WebView 与原生壳之间传递通知载荷的事件名。 */
export const NATIVE_NOTIFICATION_EVENT = 'dsh://native-notification'

/** 原生通知点击后回传给页面的事件名。 */
export const NOTIFICATION_CLICKED_EVENT = 'dsh://notification-clicked'

export type NotificationTagKind = 'turn' | 'pending'

export interface ParsedNotificationTag {
  readonly kind: NotificationTagKind
  readonly sessionId: string
  readonly sequence: number
}

/** 匹配轮次完成通知 tag（排除 `pending`）。 */
export const TURN_NOTIFICATION_TAG_PATTERN = /^dsh-notification-(?!pending-).+-\d+$/

/**
 * 解析通知 tag 的正则：
 * - `match[1]`: `'pending'` 或 `undefined`
 * - `match[2]`: `sessionId`
 * - `match[3]`: `sequence`
 */
export const NOTIFICATION_TAG_PARSE_PATTERN = /^dsh-notification-(?:(pending)-)?(.+)-(\d+)$/

/** 按跨端约定格式生成通知 tag：`dsh-notification[-pending]-<sessionId>-<sequence>`。 */
export function formatNotificationTag(sessionId: string, kind: NotificationTagKind, sequence: number): string {
  const prefix = kind === 'turn' ? NOTIFICATION_TAG_PREFIX : NOTIFICATION_PENDING_TAG_PREFIX
  return `${prefix}-${sessionId}-${sequence}`
}

/** 解析通知 tag，提取类型、会话 ID 与序号。 */
export function parseNotificationTag(tag: string | undefined): ParsedNotificationTag | null {
  if (!tag)
    return null
  const match = NOTIFICATION_TAG_PARSE_PATTERN.exec(tag)
  if (!match || match[2] === undefined || match[3] === undefined)
    return null
  const sequence = Number(match[3])
  if (!Number.isSafeInteger(sequence))
    return null
  return {
    kind: match[1] === 'pending' ? 'pending' : 'turn',
    sessionId: match[2],
    sequence,
  }
}

/** 将通知标识字符串映射为稳定的正 31 位整数（`1..0x7FFFFFFE`），供桌面与移动端去重/撤回复用。 */
export function notificationIdHash(input: string): number {
  let hash = 0
  for (let index = 0; index < input.length; index++)
    hash = (Math.imul(hash, 31) + input.charCodeAt(index)) | 0
  return (Math.abs(hash) % 0x7FFFFFFF) || 1
}
