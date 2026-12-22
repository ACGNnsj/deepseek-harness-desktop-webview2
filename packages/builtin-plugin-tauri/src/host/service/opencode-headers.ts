import type { HostContext, PiAiRequestHeaderContext } from '../types'

export const OPENCODE_SESSION_HEADER = 'x-deepseek-harness-session-id'

/** 会话 ID 只允许有界可见 ASCII，保留 `: / + =` 等合法字符，并对保留字符做 URI 编码。 */
const SAFE_SESSION_ID = /^[\x21-\x7E]{1,512}$/u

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
