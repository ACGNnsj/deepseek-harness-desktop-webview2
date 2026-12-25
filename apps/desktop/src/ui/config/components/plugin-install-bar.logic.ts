import type { PluginSearchProblem } from '@/store/modules/plugins'

/** 兼容性检查的问题码 → i18n key：管理器把宿主返回的 problem 原样透传给调用方 */
export const searchProblemKeys: Record<PluginSearchProblem, string> = {
  'local-missing': 'plugins.search_local_missing',
  'not-found': 'plugins.search_not_found',
  'network': 'plugins.search_network',
  'unsupported': 'plugins.search_unsupported',
  'unknown': 'plugins.search_unknown',
}

/**
 * 安装框文本 → spec 列表：默认按逗号/空白拆分（可一次装多个），但目录选择器回填的那
 * 一条要整体保留——路径里的空格属于路径本身，拆开只会得到两条都不存在的 spec。
 */
export function splitRefs(value: string, picked: string | null): string[] {
  const trimmed = value.trim()
  if (trimmed === '')
    return []
  if (picked !== null && trimmed === picked)
    return [trimmed]
  return trimmed.split(/[\s,]+/).filter(Boolean)
}
