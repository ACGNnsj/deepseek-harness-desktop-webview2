import { Button, Input } from '@heroui/react'
import { useMutation } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useStore } from 'valtio-define'
import { store } from '@/store'
import { toast } from '@/utils/toast'

/** 「软件更新代理站」：用户配置的 GitHub 代理站前缀，逗号或换行分隔 */
export function ConfigUpdateMirror() {
  const { t } = useTranslation()
  const { update_mirror: savedMirror } = useStore(store.setting)
  const [input, setInput] = useState<string>()
  const saved = typeof savedMirror === 'string' ? savedMirror : ''
  const value = input ?? saved

  const { mutate: save, isPending } = useMutation({
    mutationFn: (next: string) => store.setting.update({ updateMirror: next.trim() }),
    onSuccess: () => {
      setInput(undefined)
      toast(t('messages.update_mirror_saved'))
    },
    onError: (error: unknown) => {
      console.error('[ConfigUpdateMirror] update failed:', error)
      toast(t('messages.update_mirror_failed'), { variant: 'danger' })
    },
  })

  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-ink">{t('ui.update_mirror')}</span>
        <div className="flex items-center gap-1.5">
          <Input
            variant="secondary"
            value={value}
            onChange={e => setInput(e.target.value)}
            className="w-52 h-8"
            aria-label={t('ui.update_mirror')}
            placeholder={t('ui.update_mirror_placeholder')}
            data-testid="dsh-update-mirror"
          />
          <Button
            size="sm"
            variant="primary"
            className="h-8"
            onPress={() => save(value)}
            isDisabled={isPending || value.trim() === saved}
            data-testid="dsh-update-mirror-save"
          >
            {t('buttons.save')}
          </Button>
        </div>
      </div>
      <p className="text-[10px] text-muted/70">{t('ui.update_mirror_hint')}</p>
    </div>
  )
}
