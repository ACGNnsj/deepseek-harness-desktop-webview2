import type { HostContext, PiAiRequestHeaderContext } from '../types'

export const OPENCODE_SESSION_HEADER = 'x-deepseek-harness-session-id'

/** 会话 ID 只允许有界 URL-safe 字符，编码后与原文一致，杜绝控制字符/换行进入 HTTP 请求头。 */
const SAFE_SESSION_ID = /^[\w.~-]{1,512}$/u

export function isOpenCodeRoute(provider?: unknown, baseURL?: unknown): boolean {
  if (typeof provider === 'string' && provider.toLowerCase().startsWith('opencode'))
    return true
  if (typeof baseURL !== 'string')
    return false
  try {
    const host = new URL(baseURL).hostname.toLowerCase()
    return host === 'opencode.ai' || host.endsWith('.opencode.ai')
  }
  catch {
    return false
  }
}

function encodedOpenCodeSessionId(request: PiAiRequestHeaderContext): string | undefined {
  const { sessionId } = request
  if (typeof sessionId !== 'string' || !SAFE_SESSION_ID.test(sessionId))
    return undefined
  return encodeURIComponent(sessionId)
}

export function applyOpenCodeSessionHeader(request: PiAiRequestHeaderContext, headers: Headers): void {
  if (!isOpenCodeRoute(request.provider, request.baseURL))
    return
  const encoded = encodedOpenCodeSessionId(request)
  if (encoded !== undefined)
    headers.set(OPENCODE_SESSION_HEADER, encoded)
}

export function registerOpenCodeSessionHeader(ctx: Pick<HostContext, 'on'>): () => void {
  return ctx.on('llm-pi-ai/request-headers', (request, headers, next) => {
    applyOpenCodeSessionHeader(request, headers)
    return next()
  })
}
