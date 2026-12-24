import type { RemoteCoreTarget } from './remote-core.rows'
import { ArrowRotateRight, ArrowsRotateRight, ArrowUpRightFromSquare, Copy, Power } from '@gravity-ui/icons'
import { Button, Chip, Description, Input, Spinner } from '@heroui/react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { invoke } from '@tauri-apps/api/core'
import { useTranslation } from 'react-i18next'
import { If } from 'react-if-lite'
import { getCoreCurrent, postMachinesDisconnect, postMachinesRestart } from '@/apis/remote'
import { Info } from '@/components/info'
import { Panel } from '@/components/panel'
import { queryKeys } from '@/config/query-keys'
import { loadRemoteMachines } from '@/hooks/use-remote'
import { commands, unwrapIpc } from '@/ipc'
import { writeClipboardText } from '@/utils/clipboard'
import { nextRemoteNavigationSeq } from '@/utils/remote-navigation'
import { toast } from '@/utils/toast'
import { ApplicationPreferences } from './application-preferences'

const STATE_COLOR: Record<string, 'success' | 'warning' | 'danger' | 'default'> = {
  'connected': 'success',
  'connecting': 'warning',
  'reconnecting': 'warning',
  'testing': 'warning',
  'given-up': 'danger',
  'disconnected': 'default',
}

export function RemoteApplication({ machineId }: { machineId: string }) {
  const { t } = useTranslation()
  const queryClient = useQueryClient()

  const machinesQuery = useQuery({ queryKey: queryKeys.remoteMachines, queryFn: loadRemoteMachines })
  const targetQuery = useQuery({
    queryKey: queryKeys.remoteCoreTarget(machineId),
    queryFn: async (): Promise<RemoteCoreTarget> => {
      const response = await getCoreCurrent({ machineId })
      if (response.item === undefined)
        throw new Error(response.error ?? t('core.remote_unavailable'))
      return response.item
    },
  })

  const machine = machinesQuery.data?.machines.find(item => item.id === machineId)
  const target = targetQuery.data
  const address = machine?.tunnelBaseUrl ?? ''
  const state = machine?.state ?? 'disconnected'
  const activeSlot = target?.availability === 'present'
    ? target.slots.find(slot => slot.kind === 'installed' && slot.active)
    : undefined
  const version = activeSlot?.kind === 'installed' ? activeSlot.version : undefined
  const machinesError = machinesQuery.error == null ? '' : String(machinesQuery.error)

  const copyAddress = useMutation({
    mutationFn: () => writeClipboardText(address, t('messages.copy_success')),
    onError: (err: unknown) => {
      console.error('[RemoteApplication] copy address failed:', err)
    },
  })

  const openInBrowser = useMutation({
    mutationFn: () => invoke('open_external_url', { url: address }),
    onError: (err: unknown) => {
      console.error('[RemoteApplication] open in browser failed:', err)
      toast(t('remote.application_open_failed'), { variant: 'danger' })
    },
  })

  const restart = useMutation({
    mutationFn: () => postMachinesRestart({ machineId }),
    onSuccess: () => {
      globalThis.location.reload()
    },
    onError: (err: unknown) => {
      console.error('[RemoteApplication] restart failed:', err)
      toast(t('remote.application_restart_failed'), { variant: 'danger', description: String(err) })
    },
  })

  const disconnect = useMutation({
    mutationFn: async () => {
      await unwrapIpc(commands.navigateRemoteHarness(null, nextRemoteNavigationSeq()))
      await postMachinesDisconnect({ machineId })
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: queryKeys.remoteMachines })
    },
    onError: (err: unknown) => {
      console.error('[RemoteApplication] disconnect failed:', err)
      toast(t('remote.application_disconnect_failed'), { variant: 'danger' })
    },
  })

  const busy = restart.isPending || disconnect.isPending

  return (
    <div className="space-y-3" data-testid="dsh-config-remote-application">
      <Panel.Header title={t('config.application')} testId="dsh-config-panel-title" />
      <div className="space-y-1.5">
        <div className="flex items-center justify-between">
          <span className="text-xs font-semibold uppercase tracking-wider text-muted">
            {t('ui.connection_status')}
          </span>
          <If
            cond={machinesQuery.isPending}
            else={(
              <If
                cond={machinesError !== ''}
                else={(
                  <Chip size="sm" variant="soft" color={STATE_COLOR[state] ?? 'default'} className="font-medium" data-testid="dsh-config-remote-state">
                    {t(`remote.state.${state}`)}
                  </Chip>
                )}
              >
                <Chip size="sm" variant="soft" color="danger" className="font-medium" data-testid="dsh-config-remote-state">
                  {t('remote.application_state_unknown')}
                </Chip>
              </If>
            )}
          >
            <Spinner size="sm" color="current" data-testid="dsh-config-remote-state-loading" />
          </If>
        </div>
        <div className="flex gap-1.5">
          <Input
            readOnly
            variant="secondary"
            value={address === '' ? '-' : address}
            aria-label={t('ui.service_url')}
            className="font-mono text-xs flex-1"
            data-testid="dsh-config-remote-address"
          />
          <Button
            size="sm"
            variant="ghost"
            isIconOnly
            isDisabled={address === '' || copyAddress.isPending}
            onPress={() => copyAddress.mutate()}
            aria-label={t('buttons.copy')}
            data-testid="dsh-config-remote-copy"
          >
            <Copy className="size-3.5" />
          </Button>
          <Button
            size="sm"
            variant="ghost"
            isIconOnly
            isDisabled={address === '' || openInBrowser.isPending}
            onPress={() => openInBrowser.mutate()}
            aria-label={t('app.open_browser')}
            data-testid="dsh-config-remote-open-browser"
          >
            <ArrowUpRightFromSquare className="size-3.5" />
          </Button>
          <Button
            size="sm"
            variant="ghost"
            isIconOnly
            onPress={() => globalThis.location.reload()}
            aria-label={t('app.reload_page')}
            data-testid="dsh-config-remote-reload"
          >
            <ArrowsRotateRight className="size-3.5" />
          </Button>
        </div>
        <p className="text-[10px] leading-4 text-muted/70">{t('remote.application_hint')}</p>
      </div>
      <div className="flex items-center gap-2">
        <Button
          size="sm"
          variant="tertiary"
          className="flex-1"
          isDisabled={busy || machine === undefined}
          onPress={() => restart.mutate()}
          data-testid="dsh-config-remote-restart"
        >
          <If cond={restart.isPending} then={<Spinner size="sm" color="current" />} else={<ArrowRotateRight className="size-3.5" />} />
          {t('app.restart')}
        </Button>
        <Button
          size="sm"
          variant="danger"
          className="flex-1"
          isDisabled={busy}
          onPress={() => disconnect.mutate()}
          data-testid="dsh-config-remote-disconnect"
        >
          <If cond={disconnect.isPending} then={<Spinner size="sm" color="current" />} else={<Power className="size-3.5" />} />
          {t('remote.disconnect_active')}
        </Button>
      </div>
      <p className="text-[10px] leading-4 text-muted/70">{t('remote.application_restart_hint')}</p>
      <div className="border-t border-line/30" />
      <div className="space-y-1">
        <Info term={t('ui.dsh_version')}>
          <span data-testid="dsh-config-remote-version">{version ?? '-'}</span>
        </Info>
        <If cond={target?.remoteProfile !== undefined}>
          <Info term={t('core.remote_profiles')}>
            <span data-testid="dsh-config-remote-profile">{target?.remoteProfile}</span>
          </Info>
        </If>
      </div>
      <If cond={targetQuery.error != null}>
        <Description className="break-all text-[10px] text-danger">{String(targetQuery.error)}</Description>
      </If>
      <If cond={machinesError !== ''}>
        <Description className="break-all text-[10px] text-danger">{machinesError}</Description>
      </If>
      <If cond={machine?.lastError !== undefined}>
        <Description className="break-all text-[10px] text-warning">{machine?.lastError}</Description>
      </If>
      <div className="border-t border-line/30" />
      <ApplicationPreferences />
    </div>
  )
}
