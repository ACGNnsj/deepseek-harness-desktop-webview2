import { describe, expect, it } from 'vitest'
import { defineDshConfig } from './index'

describe('defineDshConfig client externals', () => {
  it('lets noExternal override the official package external rule', () => {
    const [, client] = defineDshConfig({
      client: { noExternal: ['@deepseek-ai/dsh-util-text-search'] },
    })
    const external = client.external as (id: string) => boolean

    expect(external('@deepseek-ai/dsh-util-text-search')).toBe(false)
    expect(external('@deepseek-ai/dsh-client-ui-primitives')).toBe(true)
  })
})
