import { CopyArrowRight, Plus } from '@gravity-ui/icons'
import { AlertDialog, Button, Checkbox, Chip, Description, Input, Label, ListBox, Select, Switch } from '@heroui/react'
import { useOverlay } from '@overlastic/react'
import { useToggle, useWatch } from '@reause/core'
import { useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'

import { Ellipsis } from '@/components/ellipsis'
import { Item } from '@/components/item'
import { Panel } from '@/components/panel'
import { queryKeys } from '@/config/query-keys'
import { useProfileConfig } from '@/hooks/use-profile-config'
import { loadRemoteMachines } from '@/hooks/use-remote'
import { ConfigBackup } from '@/ui/config/backup'
import { LazyProfileMigrateDialog } from '@/ui/dialog/lazy'

type ProfileView = 'list' | { profile: string }

/** 档案作用域：本机，或某台远端机器 */
const LOCAL_TARGET_ID = 'local'
/**
 * 远端机器在选择器里的前缀。
 *
 * 远端机器的 id 来自 SSH 配置里的 Host 名，用户完全可以把一台机器叫 `local`。
 * 选择值里带上前缀，本机与远端就落在两个命名空间里；查询时再把前缀去掉，
 * 还原成机器自身的 id。
 */
const REMOTE_TARGET_PREFIX = 'remote:'

export function ConfigProfile() {
  const { t } = useTranslation()
  const {
    profiles,
    loading,
    error,
    activeProfile,
    busy,
    migrateBlocked,
    profileNameHint,
    commitCreate,
    commitClone,
    onActivate,
    onRemove,
    onReset,
    openProfileWindow,
  } = useProfileConfig()

  const [creating, toggleCreating] = useToggle()
  const [advanced, toggleAdvanced] = useToggle()
  const [name, setName] = useState('')
  const [activeView, setActiveView] = useState<ProfileView>('list')

  // —— 档案作用域 ——
  // 档案页一次只展示一个作用域：本机（桌面壳提供完整功能），或某台远端机器（只读视图）。
  const [targetId, setTargetId] = useState(LOCAL_TARGET_ID)
  const remoteMachinesQuery = useQuery({ queryKey: queryKeys.remoteMachines, queryFn: loadRemoteMachines })
  const remoteMachines = remoteMachinesQuery.data?.machines
  /** 选择值里的远端前缀只用于界面区分，查询时还原成机器自身的 id */
  const selectedMachineId = targetId.startsWith(REMOTE_TARGET_PREFIX) ? targetId.slice(REMOTE_TARGET_PREFIX.length) : undefined
  const isLocalTarget = selectedMachineId === undefined

  // 选中的远端机器消失（被移除或远端功能关闭）时回到本机作用域，避免停在空视图上。
  useWatch([remoteMachines, targetId], () => {
    if (selectedMachineId !== undefined && !remoteMachines?.some(machine => machine.id === selectedMachineId))
      setTargetId(LOCAL_TARGET_ID)
  })

  // 克隆档案：命名对话框状态
  const [cloning, setCloning] = useState<{ sourceId: string, sourceName: string } | null>(null)
  const [cloneName, setCloneName] = useState('')

  // 迁移档案数据：来源档案在对话框内选择，目标恒为当前使用中的档案
  const openMigrateDialog = useOverlay(LazyProfileMigrateDialog)

  const createNameHint = profileNameHint(name)
  const cloneNameHint = profileNameHint(cloneName)

  /** 推导下一个未占用的自动递增名称（仅作为建议，后端才是权威） */
  function suggestCloneName(base: string): string {
    const taken = new Set(profiles.map(p => p.id))
    for (let n = 1; n <= 1000; n++) {
      const candidate = `${base}-${n}`
      if (!taken.has(candidate))
        return candidate
    }
    return `${base}-1`
  }

  function openCloneDialog(profile: { id: string, name: string }) {
    setCloning({ sourceId: profile.id, sourceName: profile.name })
    setCloneName(suggestCloneName(profile.id))
  }

  async function handleCommitClone() {
    if (!cloning)
      return
    if (await commitClone(cloning.sourceId, cloneName, cloneNameHint)) {
      setCloning(null)
      setCloneName('')
    }
  }

  function startCreate() {
    toggleCreating(true)
    setName('')
  }

  function cancelCreate() {
    toggleCreating(false)
    setName('')
  }

  async function handleCommitCreate() {
    if (await commitCreate(name, createNameHint)) {
      toggleCreating(false)
      setName('')
    }
  }

  // 备份子视图：点击档案的「备份」芯片后进入
  if (activeView !== 'list') {
    return (
      <ConfigBackup profileId={activeView.profile} active={activeView.profile === activeProfile?.id} onBack={() => setActiveView('list')} />
    )
  }

  return (
    <div className="space-y-3">
      <Panel.Header
        title={t('profiles.title')}
        description={isLocalTarget ? t('profiles.tooltip') : t('profiles.remote_tooltip')}
        testId="dsh-config-panel-title"
        action={(
          <div className="flex shrink-0 items-center gap-3">
            <If cond={isLocalTarget}>
              <Switch
                size="sm"
                isSelected={advanced}
                onChange={() => toggleAdvanced()}
                aria-label={t('profiles.advanced_options')}
              >
                <Switch.Content className="gap-2">
                  <Switch.Control>
                    <Switch.Thumb />
                  </Switch.Control>
                  <span className="text-xs font-medium text-muted">{t('profiles.advanced_options')}</span>
                </Switch.Content>
              </Switch>
            </If>
            <Select
              variant="secondary"
              className="w-44"
              selectedKey={targetId}
              onSelectionChange={key => setTargetId(String(key))}
              aria-label={t('core.scope')}
            >
              <Select.Trigger data-testid="dsh-config-profile-target">
                <Select.Value />
                <Select.Indicator />
              </Select.Trigger>
              <Select.Popover>
                <ListBox>
                  <ListBox.Item id={LOCAL_TARGET_ID} textValue={t('core.local')}>
                    {t('core.local')}
                  </ListBox.Item>
                  {remoteMachines?.map(machine => (
                    <ListBox.Item id={`${REMOTE_TARGET_PREFIX}${machine.id}`} key={machine.id} textValue={machine.name}>
                      {machine.name}
                    </ListBox.Item>
                  ))}
                </ListBox>
              </Select.Popover>
            </Select>
            <If cond={isLocalTarget}>
              <Button
                data-testid="dsh-profile-migrate-open"
                size="sm"
                variant="primary"
                isDisabled={migrateBlocked}
                onPress={() => void openMigrateDialog()}
              >
                <CopyArrowRight className="size-3.5" />
                {t('profiles.migrate')}
              </Button>
            </If>
          </div>
        )}
      />

      {/* 本机作用域：桌面壳提供完整功能（新建、克隆、切换、删除、迁移） */}
      <If cond={isLocalTarget}>
        {/* 加载 / 失败 / 列表 */}
        <Panel.Loadable loading={loading} error={error}>
          <div className="flex flex-col gap-4">
            {profiles.map(profile => (
              <Item
                key={profile.id}
                onClick={() => onActivate(profile.id)}
                left={(
                  <div className="flex min-w-0 items-center gap-1">
                    <Label className="min-w-0 truncate text-sm font-medium leading-5 text-ink">
                      {profile.name}
                    </Label>
                    <If cond={profile.builtin}>
                      <Description className="min-w-0 text-xs leading-5 text-muted">
                        <Ellipsis className="leading-5">{t('profiles.default_desc')}</Ellipsis>
                      </Description>
                    </If>
                  </div>
                )}
                right={(
                  <>
                    <Checkbox
                      isSelected={profile.active}
                      isDisabled={busy}
                      onChange={() => onActivate(profile.id)}
                      aria-label={profile.name}
                      className="shrink-0"
                    >
                      <Checkbox.Content>
                        <Checkbox.Control>
                          <Checkbox.Indicator />
                        </Checkbox.Control>
                      </Checkbox.Content>
                    </Checkbox>
                    {/* 单独包一层拦冒泡：行本体是「切换档案」，按钮点击不该顺带切档案 */}
                    <span onClick={event => event.stopPropagation()}>
                      <Button
                        size="sm"
                        variant="tertiary"
                        className="h-7"
                        isDisabled={busy}
                        onPress={() => openProfileWindow(profile)}
                      >
                        {t('profiles.open_window')}
                      </Button>
                    </span>
                    <If cond={advanced}>
                      <Chip
                        size="sm"
                        onClick={(event) => {
                          event.stopPropagation()
                          setActiveView({ profile: profile.id })
                        }}
                      >
                        {t('backup.manage')}
                      </Chip>
                      <Chip
                        className={busy ? 'cursor-not-allowed opacity-50' : 'cursor-pointer'}
                        color="accent"
                        size="sm"
                        onClick={(event) => {
                          event.stopPropagation()
                          if (!busy)
                            openCloneDialog(profile)
                        }}
                      >
                        {t('profiles.clone')}
                      </Chip>
                    </If>
                    <Chip
                      className={busy ? 'cursor-not-allowed opacity-50' : 'cursor-pointer'}
                      variant="primary"
                      color="danger"
                      size="sm"
                      onClick={(event) => {
                        event.stopPropagation()
                        if (busy)
                          return
                        if (profile.builtin) {
                          onReset(profile.id)
                          return
                        }
                        onRemove(profile.id)
                      }}
                    >
                      {profile.builtin ? t('profiles.reset') : t('profiles.remove')}
                    </Chip>
                  </>
                )}
              />
            ))}
            {/* 新建档案：内联输入 or 触发入口 */}
            <If
              cond={!creating}
              else={(
                <div className="flex flex-col gap-1">
                  <div className="flex items-center gap-2 px-1">
                    <Input
                      autoFocus
                      variant="secondary"
                      className="h-8 flex-1"
                      placeholder={t('profiles.name_placeholder')}
                      value={name}
                      onChange={e => setName(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter')
                          void handleCommitCreate()
                      }}
                    />
                    <Button size="sm" variant="tertiary" className="h-8" onPress={cancelCreate}>
                      {t('profiles.create_cancel')}
                    </Button>
                    <Button
                      size="sm"
                      variant="primary"
                      className="h-8"
                      isDisabled={!name.trim() || createNameHint !== null || busy}
                      onPress={handleCommitCreate}
                    >
                      {t('profiles.create_confirm')}
                    </Button>
                  </div>
                  <If
                    cond={createNameHint !== null}
                    then={(
                      <p className="px-1 text-xs text-muted">{createNameHint}</p>
                    )}
                  />
                </div>
              )}
            >
              <Button
                onClick={startCreate}
                variant="tertiary"
                className="flex w-full"
                isDisabled={busy}
              >
                <Plus className="size-3.5" />
                <span>{t('profiles.new_profile')}</span>
              </Button>
            </If>
          </div>
        </Panel.Loadable>
      </If>

      {/* 克隆档案：命名对话框（创建型，accent；可编辑建议名称） */}
      <AlertDialog
        isOpen={cloning !== null}
        onOpenChange={(open) => {
          if (!open)
            setCloning(null)
        }}
      >
        <AlertDialog.Backdrop>
          <AlertDialog.Container>
            <AlertDialog.Dialog className="sm:max-w-[400px]">
              <AlertDialog.CloseTrigger />
              <AlertDialog.Header>
                <AlertDialog.Icon status="accent" />
                <AlertDialog.Heading>{t('profiles.clone_dialog_title')}</AlertDialog.Heading>
              </AlertDialog.Header>
              <AlertDialog.Body>
                <p className="text-xs text-muted">
                  {cloning && t('profiles.clone_dialog_desc', { name: cloning.sourceName })}
                </p>
                <Input
                  autoFocus
                  variant="secondary"
                  className="h-8 w-full my-2"
                  placeholder={t('profiles.clone_name_placeholder')}
                  value={cloneName}
                  onChange={e => setCloneName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter')
                      void handleCommitClone()
                  }}
                />
                <If
                  cond={cloneNameHint !== null}
                  then={(
                    <p className="mb-1 text-xs text-muted">{cloneNameHint}</p>
                  )}
                />
                {cloning && (
                  <p className="text-xs text-muted">
                    {t('profiles.clone_default_hint', { name: suggestCloneName(cloning.sourceId) })}
                  </p>
                )}
              </AlertDialog.Body>
              <AlertDialog.Footer>
                <Button variant="tertiary" onPress={() => setCloning(null)}>
                  {t('profiles.clone_cancel')}
                </Button>
                <Button
                  variant="primary"
                  isDisabled={!cloneName.trim() || cloneNameHint !== null || busy}
                  onPress={handleCommitClone}
                >
                  {busy ? t('profiles.clone_cloning') : t('profiles.clone_confirm')}
                </Button>
              </AlertDialog.Footer>
            </AlertDialog.Dialog>
          </AlertDialog.Container>
        </AlertDialog.Backdrop>
      </AlertDialog>
    </div>
  )
}
