import type { Profile } from '@/types'
import { useOverlay } from '@overlastic/react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useTranslation } from 'react-i18next'
import { Modal } from '@/components/modal'
import { queryKeys } from '@/config/query-keys'
import { useInvalidateOnSettingUpdated } from '@/hooks/use-invalidate-on-setting-updated'
import { commands, unwrapIpc } from '@/ipc'
import { store } from '@/store'
import { waitForHarnessStopped } from '@/store/modules/harness'
import { normalizeProfileId } from '@/utils/profile-id'
import { silence } from '@/utils/silence'
import { toast } from '@/utils/toast'

/** 宿主档案错误的 `CODE` → 提示 key（错误串是 `CODE: 详情`，详见 `service::profile`） */
const PROFILE_ERROR_KEYS: Record<string, string> = {
  PROFILE_EMPTY_NAME: 'profiles.error_empty_name',
  PROFILE_NAME_TOO_LONG: 'profiles.error_name_too_long',
  PROFILE_RESERVED: 'profiles.error_reserved',
  PROFILE_NOT_FOUND: 'profiles.error_not_found',
}

/**
 * 档案页的查询、写操作、重入守卫与提示。
 *
 * 切换档案会写桌面端 store（触发 `setting-updated`），监听该事件一并失效重拉，
 * 保证面板列表与后端设置始终一致。
 */
export function useProfileConfig() {
  const { t } = useTranslation()
  const openDialog = useOverlay(Modal)
  const queryClient = useQueryClient()
  const { data: profileList, isLoading, error: profileError, refetch } = useQuery({
    queryKey: queryKeys.profiles,
    queryFn: () => unwrapIpc(commands.getProfiles()),
  })
  useInvalidateOnSettingUpdated(queryKeys.profiles)

  function invalidate() {
    void queryClient.invalidateQueries({ queryKey: queryKeys.profiles })
  }

  const create = useMutation({
    mutationFn: (name: string) => unwrapIpc(commands.createProfile(name)),
    onSuccess: invalidate,
  })
  const activate = useMutation({
    mutationFn: (id: string) => store.harness.switchProfile(id),
    onSuccess: invalidate,
  })
  const remove = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.removeProfile(id)),
    onSuccess: invalidate,
  })
  const reset = useMutation({
    mutationFn: (id: string) => unwrapIpc(commands.resetProfile(id)),
    onSuccess: invalidate,
  })
  const clone = useMutation({
    mutationFn: (params: { sourceId: string, name: string }) => unwrapIpc(commands.cloneProfile(params.sourceId, params.name)),
    onSuccess: invalidate,
  })

  /** 写操作封装：等待列表重拉完成再返回，调用方拿到的列表与后端一致 */
  async function createProfile(name: string): Promise<Profile> {
    const created = await create.mutateAsync(name)
    await refetch()
    return created
  }

  async function activateProfile(id: string): Promise<void> {
    await activate.mutateAsync(id)
    await refetch()
  }

  async function removeProfile(id: string) {
    await remove.mutateAsync(id)
    await refetch()
  }

  async function resetProfile(id: string) {
    await reset.mutateAsync(id)
    await refetch()
  }

  async function cloneProfile(sourceId: string, name: string): Promise<Profile> {
    const created = await clone.mutateAsync({ sourceId, name })
    await refetch()
    return created
  }

  const profiles = profileList ?? []
  const loading = isLoading
  const error = profileError ? String(profileError) : ''
  /** 当前使用中的档案，即迁移的目标（不可更改） */
  const activeProfile = profiles.find(profile => profile.active)
  /** 操作进行中标记（新建/切换/删除/重置/克隆任一） */
  const busy = create.isPending || activate.isPending || remove.isPending || reset.isPending || clone.isPending

  /** 迁移入口的禁用条件：操作进行中、没有当前档案、或没有第二个档案可作来源 */
  const migrateBlocked = busy || !activeProfile || profiles.length < 2

  /**
   * 档案名会直接当磁盘目录名与 CLI `--profile` 参数，只能用 ASCII 字母数字（`-`/`_`/空格
   * 分隔，其余字符被丢弃，与后端 `normalize_profile_id` 同一套规则）。
   */
  function profileNameHint(value: string): string | null {
    if (value.trim() === '' || normalizeProfileId(value) !== '')
      return null
    return t('profiles.name_invalid_hint')
  }

  /**
   * 宿主错误串换成用户能看懂的一句话；未知错误码照原样显示，免得把真实原因吞掉。
   *
   * 「名字不可用」直接用输入框那条提示文案，「已存在」复用已有的 `clone_exists`（带名字），
   * 其余按码查表——同一件事在两个地方各写一份文案就是新的漂移源。
   */
  function profileErrorText(error: unknown, name: string): string {
    const code = String(error).split(':')[0]?.trim() ?? ''
    if (code === 'PROFILE_INVALID_NAME')
      return t('profiles.name_invalid_hint')
    if (code === 'PROFILE_EXISTS')
      return t('profiles.clone_exists', { name })
    const key = Object.entries(PROFILE_ERROR_KEYS).find(([entry]) => entry === code)?.[1]
    return key ? t(key) : String(error)
  }

  async function commitCreate(name: string, nameHint: string | null): Promise<boolean> {
    const trimmed = name.trim()
    if (!trimmed || nameHint !== null)
      return false
    try {
      // 创建成功后列表已刷新出新档案，UI 本身就有变化，不再弹成功 toast
      await createProfile(trimmed)
      return true
    }
    catch (err) {
      console.error('[ConfigProfile] create failed:', err)
      toast(t('profiles.create_failed'), { description: profileErrorText(err, trimmed) })
      return false
    }
  }

  async function commitClone(sourceId: string, name: string, nameHint: string | null): Promise<boolean> {
    const trimmed = name.trim()
    if (!trimmed) {
      toast(t('profiles.clone_empty'), {})
      return false
    }
    if (nameHint !== null)
      return false
    try {
      await cloneProfile(sourceId, trimmed)
      toast(t('profiles.clone_success', { name: trimmed }), {
        variant: 'accent',
        description: t('profiles.clone_success_hint'),
        timeout: 10_000,
      })
      return true
    }
    catch (err) {
      console.error('[ConfigProfile] clone failed:', err)
      toast(t('profiles.clone_failed'), { description: profileErrorText(err, trimmed) })
      return false
    }
  }

  async function onActivate(id: string) {
    const target = profiles.find(p => p.id === id)
    if (!target || target.active || busy)
      return
    try {
      await openDialog({
        status: 'warning',
        title: t('profiles.activate_confirm_title'),
        description: t('profiles.activate_confirm_desc', { name: target.name }),
      })
    }
    catch (e) {
      silence(e, 'profile activate: dialog cancelled')
      return
    }
    try {
      await activateProfile(id)
    }
    catch (err) {
      console.error('[ConfigProfile] activate failed:', err)
      toast(t('profiles.activate_failed', { name: target.name }), {})
    }
  }

  /** 用该档案另开一个窗口：新窗口自己拉起该档案的服务，当前窗口不受影响 */
  async function openProfileWindow(profile: { id: string, name: string }) {
    try {
      await unwrapIpc(commands.createAppWindow(null, null, null, profile.id))
    }
    catch (err) {
      console.error('[ConfigProfile] open window failed:', err)
      toast(t('profiles.open_window_failed', { name: profile.name }), {})
    }
  }

  async function onRemove(id: string) {
    const target = profiles.find(p => p.id === id)
    if (!target || busy)
      return
    try {
      await openDialog({
        title: t('profiles.remove_confirm_title'),
        status: 'danger',
        description: t('profiles.remove_confirm_desc', { name: target.name }),
        confirmText: t('profiles.remove_confirm'),
      })
    }
    catch (e) {
      silence(e, 'profile remove: dialog cancelled')
      return
    }
    try {
      // 删除成功后列表已移除该档案，UI 本身就有变化，不再弹成功 toast
      await removeProfile(id)
    }
    catch (err) {
      console.error('[ConfigProfile] remove failed:', err)
      toast(t('profiles.remove_failed'), {})
    }
  }

  /**
   * 重置档案：清空档案数据（插件/补丁/设置）后按模板重新初始化。
   *
   * 会话存放在 `$DSH_HOME/sessions`（档案目录之外），重置不受影响。
   * 只有当前使用中的档案会被运行中的服务锁住目录，因此仅此时沿用备份还原的编排
   * （先停服务并确认已停止，再重置，最后重新拉起）；重置其余档案不打扰在跑的服务。
   */
  async function onReset(id: string) {
    const target = profiles.find(p => p.id === id)
    if (!target || busy)
      return
    try {
      await openDialog({
        status: 'danger',
        title: t('profiles.reset_confirm_title'),
        description: t('profiles.reset_confirm_desc', { name: target.name }),
        confirmText: t('profiles.reset_confirm'),
      })
    }
    catch (e) {
      silence(e, 'profile reset: dialog cancelled')
      return
    }
    if (target.active) {
      toast(t('profiles.reset_stopped_toast'), { variant: 'accent' })
      try {
        await unwrapIpc(commands.shutdownHarness())
      }
      catch (e) {
        console.warn('[ConfigProfile] shutdown_harness failed (may already be stopped):', e)
      }
      await waitForHarnessStopped()
    }
    try {
      await resetProfile(id)
      if (target.active) {
        unwrapIpc(commands.launchHarness()).catch((e) => {
          console.warn('[ConfigProfile] launch_harness failed:', e)
        })
      }
      const key = toast(t('profiles.reset_success', { name: target.name }), {
        variant: 'accent',
        description: t('profiles.reset_success_hint'),
        timeout: 10_000,
        actionProps: {
          children: t('app.restart'),
          onPress: () => {
            store.harness.restart()
            toast.close(key)
          },
        },
      })
    }
    catch (err) {
      console.error('[ConfigProfile] reset failed:', err)
      toast(t('profiles.reset_failed'), {})
    }
  }

  return {
    profiles,
    loading,
    error,
    activeProfile,
    busy,
    migrateBlocked,
    profileNameHint,
    commitCreate,
    commitClone,
    onActivate: (id: string) => { void onActivate(id) },
    onRemove: (id: string) => { void onRemove(id) },
    onReset: (id: string) => { void onReset(id) },
    openProfileWindow: (profile: { id: string, name: string }) => { void openProfileWindow(profile) },
  }
}

export type ProfileConfig = ReturnType<typeof useProfileConfig>
