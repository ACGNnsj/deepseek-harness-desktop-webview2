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

const NPM_SEGMENT = /^[a-z0-9][a-z0-9._~-]*$/

export function npmPackageUrl(id: string): string | null {
  const name = id.trim()
  const parts = name.split('/')
  if (parts.length === 1 && NPM_SEGMENT.test(parts[0] ?? ''))
    return `https://www.npmjs.com/package/${name}`
  if (parts.length === 2 && (parts[0] ?? '').startsWith('@')
    && NPM_SEGMENT.test((parts[0] ?? '').slice(1)) && NPM_SEGMENT.test(parts[1] ?? '')) {
    return `https://www.npmjs.com/package/${name}`
  }
  return null
}
