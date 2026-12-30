import type { Driver } from 'unstorage'
import type { FSStorageOptions } from 'unstorage/drivers/fs'
import { isAbsolute, join, relative, resolve, sep } from 'node:path'
import fsDriver from 'unstorage/drivers/fs'
import { DSH_HOME } from '../config/constants'
import { writeAtomic } from './atomic'

export function fsAtomicDriver(options?: FSStorageOptions): Driver<FSStorageOptions, never> {
  const basic = options?.base || '.storage'
  const base = resolve(isAbsolute(basic) ? basic : join(DSH_HOME, basic))

  return {
    ...fsDriver({ ...options, base }),
    async setItem(key: string, value: string) {
      if (!key || key.includes('\0'))
        throw new Error(`invalid storage key: ${key}`)
      const target = resolve(base, key.replace(/:/g, '/'))
      const rel = relative(base, target)
      if (rel === '' || rel === '..' || rel.startsWith(`..${sep}`) || isAbsolute(rel))
        throw new Error(`storage key escapes base directory: ${key}`)
      await writeAtomic(target, value)
    },
  }
}
