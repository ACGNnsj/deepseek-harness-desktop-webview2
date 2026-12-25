import { tv } from 'tailwind-variants'

/** 操作 chip 的样式变体：busy 时禁止点击并降低透明度，否则可点击。 */
export const actionChip = tv({
  variants: {
    busy: {
      true: 'cursor-not-allowed opacity-50',
      false: 'cursor-pointer',
    },
  },
  defaultVariants: {
    busy: false,
  },
})

export function validExternalUrl(value: string): string | null {
  const url = value.trim()
  if (url === '')
    return null
  try {
    const parsed = new URL(url)
    return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? parsed.href : null
  }
  catch {
    return null
  }
}

export function npmPackageUrl(id: string): string | null {
  const name = id.trim()
  if (!/^(?:@[a-z0-9][a-z0-9._~-]*\/)?[a-z0-9][a-z0-9._~-]*$/.test(name))
    return null
  return `https://www.npmjs.com/package/${name}`
}
