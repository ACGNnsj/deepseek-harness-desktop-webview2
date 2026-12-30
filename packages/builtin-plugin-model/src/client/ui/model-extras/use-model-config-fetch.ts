import type { ModelDiscoveryChannel } from '../../service/model-config'
import type { ModelDraft, ModelProbeTarget } from './model-config-toolbar'
import type { Translate } from './types'
import { useEffect, useRef, useState } from 'react'
import { loadModelCapacities } from '../../service/model-config'
import { mergeModelCards, modelConfigNotice, withDetail } from '../../service/model-config.utils'
import { loadPresets } from '../../service/presets'
import { modelPresets } from '../../store/modules/model-presets'

export interface UseModelConfigFetchResult {
  busy: boolean
  failure?: string
  notice?: string
  run: (targets?: readonly string[]) => void
}

export interface UseModelConfigFetchOptions {
  t: Translate
  models: readonly ModelDraft[]
  probe: ModelProbeTarget
  operations?: ModelDiscoveryChannel
  onApply?: (models: ModelDraft[], applied: number, undisclosed: string[]) => void
}

function probeKey(probe: ModelProbeTarget): string {
  const headers = probe.headers
    ? Object.entries(probe.headers).sort(([a], [b]) => a.localeCompare(b))
    : null
  return JSON.stringify([
    probe.settingsNs,
    probe.profilePath,
    probe.provider ?? '',
    probe.baseURL ?? '',
    probe.api ?? '',
    probe.apiKey ?? '',
    headers,
  ])
}

export function useModelConfigFetch(options: UseModelConfigFetchOptions): UseModelConfigFetchResult {
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string>()
  const [notice, setNotice] = useState<string>()
  const optionsRef = useRef(options)
  optionsRef.current = options
  const requestIdRef = useRef(0)
  const mountedRef = useRef(true)

  // keep:effect 组件卸载时失效在途异步请求，避免卸载后回写状态。
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const run = (targets?: readonly string[]): void => {
    const requestId = ++requestIdRef.current
    const snapshot = optionsRef.current
    const startProbeKey = probeKey(snapshot.probe)
    void (async () => {
      setBusy(true)
      setFailure(undefined)
      setNotice(undefined)
      const [found, presets] = await Promise.all([
        loadModelCapacities({
          settingsNs: snapshot.probe.settingsNs,
          profilePath: snapshot.probe.profilePath,
          ...snapshot.probe.provider === undefined ? {} : { provider: snapshot.probe.provider },
          ...snapshot.probe.baseURL === undefined ? {} : { baseURL: snapshot.probe.baseURL },
          ...snapshot.probe.api === undefined ? {} : { api: snapshot.probe.api },
          ...snapshot.probe.apiKey === undefined ? {} : { apiKey: snapshot.probe.apiKey },
          ...snapshot.probe.headers === undefined ? {} : { headers: snapshot.probe.headers },
        }, snapshot.operations),
        loadPresets(),
      ])
      if (!mountedRef.current || requestId !== requestIdRef.current)
        return
      const latest = optionsRef.current
      setBusy(false)
      if (probeKey(latest.probe) !== startProbeKey)
        return
      if (!found.ok && !presets.ok) {
        setFailure(withDetail(latest.t('configUnreachable'), found.error))
        return
      }
      const merged = mergeModelCards(latest.models, found.ok ? found.models : [], {
        ...targets === undefined ? {} : { targets },
        overwrite: targets === undefined,
        presets: presets.ok ? modelPresets.table : {},
      })
      if (merged.applied > 0)
        latest.onApply?.(merged.models, merged.applied, merged.undisclosed)
      // issue #1363：能力表读不到时不能谎称「端点与能力表都没有可用配置」
      if (presets.ok || merged.applied > 0 || merged.undisclosed.length > 0) {
        setNotice(modelConfigNotice(merged, {
          applied: latest.t('configApplied'),
          none: latest.t('configNoneApplied'),
          undisclosed: latest.t('configUndisclosed'),
        }))
      }
      if (!found.ok)
        setFailure(withDetail(latest.t('configUnreachable'), found.error))
      else if (!presets.ok)
        setFailure(withDetail(latest.t('configPresetsUnavailable'), presets.error))
    })()
  }

  return { busy, failure, notice, run }
}
