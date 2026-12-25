import type { IncompatibleVersion, PolicyBlockedVersion } from '../preinstall/types'
import type { BlockedRefusal, Plugin, PluginRef } from './types'
import type { DshPlugin } from '@/types'

export interface NormalizedRef {
  spec: string
  name: string
  version?: string
}

export const INCOMPATIBLE_CODE = 'PLUGIN_VERSION_INCOMPATIBLE'
export const POLICY_BLOCKED_CODE = 'PLUGIN_POLICY_BLOCKED'
export const UPDATE_HOLD_CODE = 'PLUGIN_UPDATE_NO_CHANGE'
export const UPDATE_FAILED_CODE = 'PLUGIN_UPDATE_FAILED'
const INCOMPATIBLE_MESSAGE = /PLUGIN_VERSION_INCOMPATIBLE:|is incompatible with dsh/i

/** 提取 IPC 错误码：结构化 `IpcCommandError` 直读 `code`，旧字符串错误回落前缀。 */
export function errorCode(error: unknown): string | undefined {
  if (typeof error === 'object' && error !== null
    && typeof (error as { code?: unknown }).code === 'string') {
    return (error as { code: string }).code
  }
  const message = (error instanceof Error ? error.message : String(error))
    .replace(/^(?:INTERNAL_PLUGIN_INSTALL_FAILED: )+/, '')
  return /^([A-Z][A-Z0-9_]+)(?::|$)/.exec(message)?.[1]
}

function isCodeMap(detail: unknown): boolean {
  if (typeof detail !== 'object' || detail === null || Array.isArray(detail))
    return false
  const keys = Object.keys(detail)
  return keys.length > 0 && keys.every(key => /^[A-Z][A-Z0-9_]+$/.test(key))
}

function payloadOf(error: unknown, code: string): unknown | undefined {
  if (typeof error === 'object' && error !== null) {
    const record = error as { code?: unknown, detail?: unknown }
    if (record.detail !== undefined && record.detail !== null) {
      if (typeof record.detail === 'object' && !Array.isArray(record.detail)) {
        const found = Object.entries(record.detail as Record<string, unknown>)
          .find(([key]) => key === code)
        if (found)
          return found[1]
      }
      // 多码详情映射（{ CODE: payload, ... }）缺目标键时不能整张返回，继续按原文行回退。
      if (record.code === code && !isCodeMap(record.detail))
        return record.detail
    }
  }
  // 兼容仍以字符串拒绝的旧调用点与非结构化命令。
  const message = (error instanceof Error ? error.message : String(error))
    .replace(/^(?:INTERNAL_PLUGIN_INSTALL_FAILED: )+/, '')
  const prefix = `${code}:`
  const line = message.split('\n').find(item => item.startsWith(prefix))
  if (line === undefined)
    return undefined
  return JSON.parse(line.slice(prefix.length)) as unknown
}

export function parseVersions<T>(error: unknown, code: string): T[] | null {
  let payload: unknown
  try {
    payload = payloadOf(error, code)
  }
  catch (err) {
    console.error(`[PluginsManager] failed to parse ${code} payload:`, err)
    return null
  }
  if (!Array.isArray(payload) || payload.length === 0)
    return null
  return payload as T[]
}

interface UpdateHoldEntry {
  name?: unknown
  latest?: unknown
  retryable?: unknown
}

/**
 * 升级没生效的载荷：宿主逐项核验整批插件后合成的结果。
 * 单个 id 时是一份对象，多个 id 时是同样结构的数组 —— 两者都要能解析，否则整批会退化成
 * 「升级插件 X 失败」，把「授权一下就能装上的新版本」说成失败。
 */
export function parseUpdateHold(error: unknown): BlockedRefusal | null {
  let parsed: unknown
  try {
    parsed = payloadOf(error, UPDATE_HOLD_CODE)
  }
  catch (err) {
    console.error(`[PluginsManager] failed to parse ${UPDATE_HOLD_CODE} payload:`, err)
    return null
  }
  if (parsed === undefined)
    return null
  try {
    const entries: unknown[] = Array.isArray(parsed) ? parsed : [parsed]
    const versions: PolicyBlockedVersion[] = []
    const retryableNames: string[] = []
    const heldNames: string[] = []
    entries.forEach((entry) => {
      const item = (entry ?? {}) as UpdateHoldEntry
      if (typeof item.name !== 'string')
        return
      const latest = typeof item.latest === 'string' && item.latest !== '' ? item.latest : null
      if (latest === null) {
        heldNames.push(item.name)
        return
      }
      versions.push({ name: item.name, version: latest })
      if (item.retryable === true)
        retryableNames.push(item.name)
    })
    if (versions.length === 0 && heldNames.length === 0)
      return null
    return {
      kind: 'update-hold',
      versions,
      retryable: retryableNames.length > 0,
      retryableNames,
      heldNames,
    }
  }
  catch (err) {
    console.error(`[PluginsManager] failed to parse ${UPDATE_HOLD_CODE} payload:`, err)
    return null
  }
}

/** 升级结算里的一条真实失败：宿主把「哪个插件、什么错」逐条带出来（见 `PLUGIN_UPDATE_FAILED`）。 */
export interface UpdateFailureEntry {
  name: string
  message: string
}

/**
 * 升级里除「没有变化」「等待授权」之外的失败，逐条归因到插件。
 *
 * 没有这份归因时前端只能把整条错误盖到本次提交的每个目标上：同一批里已经被宿主核验装上的
 * 目标也会跟着报失败（见 #914）。返回空数组表示这条错误没有逐项证据，调用方应保持原来的
 * 整组归因。
 */
export function parseUpdateFailures(error: unknown): UpdateFailureEntry[] {
  let parsed: unknown
  try {
    parsed = payloadOf(error, UPDATE_FAILED_CODE)
  }
  catch (err) {
    console.error(`[PluginsManager] failed to parse ${UPDATE_FAILED_CODE} payload:`, err)
    return []
  }
  if (parsed === undefined)
    return []
  try {
    const entries: unknown[] = Array.isArray(parsed) ? parsed : [parsed]
    return entries.flatMap((entry) => {
      const item = (entry ?? {}) as { name?: unknown, message?: unknown }
      if (typeof item.name !== 'string' || typeof item.message !== 'string')
        return []
      return [{ name: item.name, message: item.message }]
    })
  }
  catch (err) {
    console.error(`[PluginsManager] failed to parse ${UPDATE_FAILED_CODE} payload:`, err)
    return []
  }
}

export function parseBlockedRefusal(error: unknown): BlockedRefusal | null {
  const code = errorCode(error)
  if (code === INCOMPATIBLE_CODE || code === undefined) {
    const incompatible = parseVersions<IncompatibleVersion>(error, INCOMPATIBLE_CODE)
    if (incompatible)
      return { kind: 'incompatible', versions: incompatible }
  }
  if (code === POLICY_BLOCKED_CODE || code === undefined) {
    const policy = parseVersions<PolicyBlockedVersion>(error, POLICY_BLOCKED_CODE)
    if (policy)
      return { kind: 'policy', versions: policy }
  }
  return parseUpdateHold(error)
}

export function refusalNames(refusal: BlockedRefusal): Set<string> {
  const names = new Set(refusal.versions.map(item => item.name))
  if (refusal.kind === 'update-hold')
    refusal.heldNames.forEach(name => names.add(name))
  return names
}

export function normalizeRef(ref: PluginRef): NormalizedRef {
  const raw = typeof ref === 'string' ? ref : ref?.spec
  if (typeof raw !== 'string' || raw.trim() === '') {
    throw new Error(`PLUGIN_REF_INVALID: ${JSON.stringify(ref)}`)
  }
  const spec = raw.trim()
  const explicit = typeof ref === 'string' ? undefined : ref.version
  const at = spec.lastIndexOf('@')
  const name = at > 0 ? spec.slice(0, at) : spec
  if (name === '')
    throw new Error(`PLUGIN_REF_INVALID: ${JSON.stringify(ref)}`)
  const declared = at > 0 ? spec.slice(at + 1) : undefined
  const version = explicit ?? declared
  if (version === undefined || version === '')
    return { spec: name, name }
  return { spec: `${name}@${version}`, name, version }
}

export function normalizeRefs(refs: PluginRef | PluginRef[]): NormalizedRef[] {
  const list = Array.isArray(refs) ? refs : [refs]
  if (list.length === 0)
    throw new Error('PLUGIN_REFS_EMPTY: no plugin refs provided')
  return list.map(item => normalizeRef(item))
}

export function enrichInstalled(list: DshPlugin[]): Plugin[] {
  return list.map((item) => {
    const error = item.error ?? null
    const incompatible = error !== null && INCOMPATIBLE_MESSAGE.test(error.message)
    return {
      id: item.id,
      name: item.name === '' ? item.id : item.name,
      version: item.version,
      description: item.description,
      repoUrl: item.repoUrl,
      path: item.path ?? '',
      bundled: item.bundled,
      disabled: item.disabled,
      recommended: item.recommended,
      fix: item.fix,
      internal: item.internal,
      hasSnapshot: item.hasSnapshot,
      error,
      latest: item.latestVersion ?? null,
      updateAvailable: item.updateAvailable,
      incompatible,
      latestIncompatible: item.updateAvailable && incompatible,
    }
  })
}
