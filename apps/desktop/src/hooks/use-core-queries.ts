import { useQuery, useQueryClient } from '@tanstack/react-query'
import { queryKeys } from '@/config/query-keys'
import { useInvalidateOnSettingUpdated } from '@/hooks/use-invalidate-on-setting-updated'
import { commands, unwrapIpc } from '@/ipc'

/** 核心配置页的只读查询、事件失效与派生只读状态。 */
export function useCoreQueries() {
  const queryClient = useQueryClient()

  const { data: coreList, isLoading, error: coreError, refetch } = useQuery({
    queryKey: queryKeys.cores,
    queryFn: () => commands.getCores(null),
  })
  const { data: coreAsar, isPending: asarLoading } = useQuery({
    queryKey: queryKeys.coreAsar,
    queryFn: () => commands.getCoreAsar(),
  })
  const { data: depsRoot } = useQuery({
    queryKey: queryKeys.dependenciesRoot,
    queryFn: () => unwrapIpc(commands.getDependenciesRootStatus()),
  })
  const {
    data: cleanupPreview,
    isFetching: cleanupPreviewFetching,
    error: cleanupPreviewError,
    refetch: refetchCleanupPreview,
  } = useQuery({
    queryKey: queryKeys.cleanupPreview,
    queryFn: () => unwrapIpc(commands.getCleanupPreview()),
    // 全盘体积统计很贵：缓存 5 分钟且不在窗口聚焦时重拉（执行清理后由 onCleanup 失效重拉）。
    staleTime: 5 * 60_000,
    refetchOnWindowFocus: false,
  })

  useInvalidateOnSettingUpdated(queryKeys.cores)
  useInvalidateOnSettingUpdated(queryKeys.coreAsar)
  useInvalidateOnSettingUpdated(queryKeys.dependenciesRoot)
  // 核心切换/格式切换会改变「哪些槽位算旧」，预览须跟随失效，避免确认框显示过期范围
  useInvalidateOnSettingUpdated(queryKeys.cleanupPreview)

  function invalidate() {
    queryClient.invalidateQueries({ queryKey: queryKeys.cores }).catch((error: unknown) => {
      console.error('[ConfigCore] failed to invalidate cores query:', error)
    })
    queryClient.invalidateQueries({ queryKey: queryKeys.cleanupPreview }).catch((error: unknown) => {
      console.error('[ConfigCore] failed to invalidate cleanup preview query:', error)
    })
  }

  const cores = coreList ?? []
  const loading = isLoading
  const error = coreError ? String(coreError) : ''
  const localCore = cores.find(c => c.source === 'local')
  /** 随包内核随安装包分发、无法重下：这类构建不允许切换核心格式 */
  const bundledBuild = cores.some(core => core.bundled)
  const localCoreActive = cores.some(core => core.active && core.source === 'local')
  /** 依赖根：查询未落地时不渲染该行，避免闪一个空路径 */
  const depsRootPath = depsRoot?.root ?? ''
  const depsRootMovable = depsRoot?.movable ?? false

  return {
    queryClient,
    cores,
    coreAsar,
    asarLoading,
    loading,
    error,
    refetch,
    localCore,
    bundledBuild,
    localCoreActive,
    depsRoot,
    depsRootPath,
    depsRootMovable,
    cleanupPreview,
    cleanupPreviewFetching,
    cleanupPreviewError,
    refetchCleanupPreview,
    invalidate,
  }
}
