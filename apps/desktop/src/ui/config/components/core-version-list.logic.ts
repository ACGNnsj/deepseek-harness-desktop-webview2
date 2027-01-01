import type { HarnessCore } from '@/types'
import { isCoreUnsupported } from '@/utils/core-version'

/** 版本展示：优先版本号，缺失回落来源 id */
export function displayVersion(version: HarnessCore): string {
  return version.version || (version.source === 'local' ? 'local' : 'app')
}

export function isUnavailableApp(core: HarnessCore): boolean {
  return core.source === 'app' && (!!core.error || isUnsupportedCore(core))
}

export function isUnsupportedLocal(core: HarnessCore): boolean {
  return core.source === 'local' && core.present && isUnsupportedCore(core)
}

export function isUnsupportedCore(core: HarnessCore): boolean {
  if (core.source === 'local' && !core.present)
    return false
  return isCoreUnsupported(core.version || core.tag)
}
