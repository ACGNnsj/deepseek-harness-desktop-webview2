import type { FunctionComponent } from 'react'
import { lazy, Suspense } from 'react'

/**
 * 低频重型弹窗的按需加载包装。
 *
 * overlastic 的 `useOverlay` 会直接渲染传入组件且不自带 Suspense 边界，
 * 这里统一包一层：chunk 到位前先渲染空占位，避免把设置、任务管理、
 * 档案迁移这些只在点击后才用到的模块算进首屏主包。
 */
function lazyDialog<P extends object>(load: () => Promise<FunctionComponent<P>>): FunctionComponent<P> {
  const Loaded = lazy(async () => ({ default: await load() }))
  return function LazyDialog(props: P) {
    return (
      <Suspense fallback={null}>
        <Loaded {...props} />
      </Suspense>
    )
  }
}

export const LazyConfigDialog = lazyDialog(() => import('@/ui/dialog/config').then(module => module.ConfigDialog))
export const LazyTaskManagerDialog = lazyDialog(() => import('@/ui/dialog/task-manager').then(module => module.TaskManagerDialog))
export const LazyProfileMigrateDialog = lazyDialog(() => import('@/ui/dialog/profile-migrate').then(module => module.ProfileMigrateDialog))
export const LazyDesktopUpdateDialog = lazyDialog(() => import('@/ui/dialog/update').then(module => module.DesktopUpdateDialog))
export const LazyDesktopAboutDialog = lazyDialog(() => import('@/ui/dialog/about').then(module => module.DesktopAboutDialog))
