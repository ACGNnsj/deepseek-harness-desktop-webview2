import { describe, expect, it } from 'vitest'
import { isHttpEndpoint, sameEndpointOrigin } from './endpoint-models.utils'

describe('endpoint-models origin & scheme guards', () => {
  it('only accepts http and https endpoints', () => {
    expect(isHttpEndpoint('https://api.example.com/v1')).toBe(true)
    expect(isHttpEndpoint('http://127.0.0.1:11434/v1')).toBe(true)
    expect(isHttpEndpoint('file:///etc/passwd')).toBe(false)
    expect(isHttpEndpoint('not-a-url')).toBe(false)
  })

  it('compares endpoint origins strictly before reusing saved credentials', () => {
    expect(sameEndpointOrigin('https://api.example.com/v1', 'https://api.example.com/v2')).toBe(true)
    expect(sameEndpointOrigin('https://evil.example/v1', 'https://api.example.com/v1')).toBe(false)
    expect(sameEndpointOrigin('https://api.example.com:8443/v1', 'https://api.example.com/v1')).toBe(false)
    expect(sameEndpointOrigin('https://api.example.com/v1', undefined)).toBe(false)
  })
})
