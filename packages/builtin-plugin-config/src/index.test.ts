import { describe, expect, it } from 'vitest'
import { defineDshConfig } from './index'

describe('defineDshConfig client externals', () => {
  it('lets noExternal override the official package external rule', () => {
    const [, client] = defineDshConfig({
      client: { noExternal: ['@deepseek-ai/dsh-util-text-search'] },
    })
    const neverBundle = (client.deps as { neverBundle: (id: string) => boolean }).neverBundle

    expect(neverBundle('@deepseek-ai/dsh-util-text-search')).toBe(false)
    expect(neverBundle('@deepseek-ai/dsh-client-ui-primitives')).toBe(true)
  })
})
