import type { DependenciesRootProgress } from '@/types'
import { If } from 'react-if-lite'
import { Panel } from '@/components/panel'

export function CoreDownloadPanel({ progress, percentage, logs }: {
  progress: DependenciesRootProgress | null
  percentage: number | undefined
  logs: string[]
}) {
  return (
    <If cond={progress !== null}>
      <div className="mt-2">
        <Panel.Progress percentage={percentage} logs={logs} />
      </div>
    </If>
  )
}
