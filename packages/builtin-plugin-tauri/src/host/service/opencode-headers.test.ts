import type { HostContext, PiAiRequestHeaderContext, PiAiRequestHeadersListener } from '../types'
import { describe, expect, it } from 'vitest'
import { applyOpenCodeSessionHeader, isOpenCodeRoute, OPENCODE_SESSION_HEADER, registerOpenCodeSessionHeader } from './opencode-headers'

function registered() {
  let listener: PiAiRequestHeadersListener | undefined
  const ctx = {
    on(event: string, candidate: PiAiRequestHeadersListener) {
      expect(event).toBe('llm-pi-ai/request-headers')
      listener = candidate
      return () => {
        listener = undefined
      }
    },
  } as unknown as Pick<HostContext, 'on'>
  const dispose = registerOpenCodeSessionHeader(ctx)
  return {
    prepare(request: PiAiRequestHeaderContext, configured: Record<string, string>) {
      const headers = new Headers()
      for (const [name, value] of Object.entries(configured))
        headers.set(name, value)
      let nextCalls = 0
      if (!listener)
        throw new Error('request header listener not registered')
      const result = listener(Object.freeze({ ...request }), headers, () => {
        nextCalls += 1
        return headers
      })
      expect(nextCalls).toBe(1)
      return Object.fromEntries(result)
    },
    isRegistered: () => listener !== undefined,
    dispose,
  }
}

const openCodeGo: PiAiRequestHeaderContext = {
  provider: 'opencode-go',
  model: 'kimi-k2',
  baseURL: 'https://opencode.ai/zen/go/v1',
  sessionId: 'session-123',
}

describe('opencode 会话请求头适配', () => {
  it('仅将 provider 前缀或主机为 opencode.ai 的路由识别为 OpenCode', () => {
    expect(isOpenCodeRoute('opencode-go', 'https://example.com')).toBe(true)
    expect(isOpenCodeRoute('OpenCode')).toBe(true)
    expect(isOpenCodeRoute('custom', 'https://opencode.ai/zen/go/v1')).toBe(true)
    expect(isOpenCodeRoute('custom', 'https://api.opencode.ai/v1')).toBe(true)
    expect(isOpenCodeRoute('deepseek', 'https://api.deepseek.com')).toBe(false)
    expect(isOpenCodeRoute('custom', 'https://opencode.ai.evil.com/v1')).toBe(false)
    expect(isOpenCodeRoute('custom', 'not a url')).toBe(false)
    expect(isOpenCodeRoute()).toBe(false)
  })

  it('相同 OpenCode 配置下注入稳定的会话头并保留配置头', () => {
    const flow = registered()
    const configured = {
      'Authorization': 'Bearer test-key',
      'X-Organization': 'team-a',
      'x-deepseek-harness-session-id': 'stale-session',
    }
    const first = flow.prepare(openCodeGo, configured)
    const second = flow.prepare(openCodeGo, configured)

    expect(first).toEqual({
      'authorization': 'Bearer test-key',
      'x-organization': 'team-a',
      [OPENCODE_SESSION_HEADER]: 'session-123',
    })
    expect(second).toEqual(first)
  })

  it('不向非 OpenCode 路由或缺少会话的请求注入会话头', () => {
    const flow = registered()
    const customHeaders = { 'x-deepseek-harness-session-id': 'configured-by-user' }

    expect(flow.prepare({ ...openCodeGo, provider: 'deepseek', baseURL: 'https://api.deepseek.com' }, customHeaders)).toEqual({
      [OPENCODE_SESSION_HEADER]: 'configured-by-user',
    })
    expect(flow.prepare({ ...openCodeGo, sessionId: undefined }, { 'X-Organization': 'team-a' })).toEqual({
      'x-organization': 'team-a',
    })
  })

  it('编码可见 ASCII 会话 ID 中的保留字符而不丢弃请求头', () => {
    const flow = registered()
    const sessionId = 'session:abc/def+v=1@host?q'
    expect(flow.prepare({ ...openCodeGo, sessionId }, { 'X-Organization': 'team-a' })).toEqual({
      'x-organization': 'team-a',
      [OPENCODE_SESSION_HEADER]: 'session%3Aabc%2Fdef%2Bv%3D1%40host%3Fq',
    })
  })

  it('不写入含换行、空白、控制字符、非 ASCII 或超长的非法会话 ID', () => {
    const flow = registered()
    for (const sessionId of ['session-123\r\nX-Injected: yes', 'session-123\r\n', 'session id', 'session\t123', 'session\u007F123', '会话', '', 'x'.repeat(513)]) {
      expect(flow.prepare({ ...openCodeGo, sessionId }, { 'X-Organization': 'team-a' })).toEqual({
        'x-organization': 'team-a',
      })
    }
  })

  it('卸载插件时移除监听', () => {
    const flow = registered()
    expect(flow.isRegistered()).toBe(true)
    flow.dispose()
    expect(flow.isRegistered()).toBe(false)
  })

  it('直接调用适配函数只改写 OpenCode 请求的 Headers 副本', () => {
    const headers = new Headers({ 'X-Organization': 'team-a' })
    applyOpenCodeSessionHeader(openCodeGo, headers)
    expect(headers.get(OPENCODE_SESSION_HEADER)).toBe('session-123')

    const plain = new Headers({ 'X-Organization': 'team-a' })
    applyOpenCodeSessionHeader({ ...openCodeGo, baseURL: 'https://api.example.com', provider: 'example' }, plain)
    expect(plain.has(OPENCODE_SESSION_HEADER)).toBe(false)
  })
})
