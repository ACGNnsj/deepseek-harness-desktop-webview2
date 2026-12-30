import type { ReactElement } from 'react'
import type { Translate } from '../locales/index.types'
import type { SkillEditorState } from './skills-tab'
import { Button, Checkbox, Field, Input, Modal, SegmentedControl, Text, Textarea } from 'dsh-tauri-ui/client'
import { MarkdownPreview } from '../components/markdown'

export interface SkillEditorModalProps {
  editor: SkillEditorState | null
  readOnly: boolean
  preview: boolean
  busy: boolean
  formError: string | null
  t: Translate
  onChange: (next: SkillEditorState | null) => void
  onPreviewChange: (next: boolean) => void
  onSave: () => void
}

export function SkillEditorModal({
  editor,
  readOnly,
  preview,
  busy,
  formError,
  t,
  onChange,
  onPreviewChange,
  onSave,
}: SkillEditorModalProps): ReactElement {
  return (
    <Modal open={editor !== null} onClose={() => onChange(null)} closeLabel={t('close')} title={editor?.mode === 'edit' ? t('editSkill') : t('viewSkill')} className="w-[min(760px,100%)]!" contentClassName="max-h-[calc(100vh-160px)]! overflow-y-auto">
      {editor && (
        <div className="flex flex-col gap-[10px]">
          <Field label={t('skillName')}>
            <Input value={editor.name} disabled />
          </Field>
          <Field label={t('skillDescription')}>
            <Input value={editor.description} disabled={readOnly} onChange={event => onChange({ ...editor, description: event.target.value })} />
          </Field>
          <Field label={t('skillWhenToUse')}>
            <Input value={editor.whenToUse} disabled={readOnly} onChange={event => onChange({ ...editor, whenToUse: event.target.value })} />
          </Field>
          <div className="flex items-center gap-[16px] flex-wrap">
            <Checkbox checked={editor.modelInvocable} disabled={readOnly} onChange={next => onChange({ ...editor, modelInvocable: next })}>
              {t('modelInvocable')}
            </Checkbox>
            <Checkbox checked={editor.userInvocable} disabled={readOnly} onChange={next => onChange({ ...editor, userInvocable: next })}>
              {t('userInvocable')}
            </Checkbox>
          </div>
          <div className="flex flex-col gap-[4px] text-[12px] leading-[18px] text-secondary [&>span:first-child]:text-tertiary">
            <div className="flex items-center gap-[6px] flex-wrap">
              <span>{t('skillContent')}</span>
              <span className="flex-1" />
              <SegmentedControl
                label={t('skillContent')}
                value={preview ? 'preview' : 'text'}
                options={[
                  { value: 'preview', label: t('skillPreview') },
                  { value: 'text', label: readOnly ? t('skillPlainText') : t('edit') },
                ]}
                onChange={next => onPreviewChange(next === 'preview')}
              />
            </div>
            {preview ? <div className="min-h-[320px] max-h-[60vh] overflow-y-auto border border-border-l2 rounded-[8px] px-[12px] py-[8px] bg-layer-1 text-[13px]"><MarkdownPreview text={editor.content} /></div> : <Textarea value={editor.content} readOnly={readOnly} onChange={event => onChange({ ...editor, content: event.target.value })} />}
          </div>
          {formError && <Text tone="error">{formError}</Text>}
          <div className="flex items-center gap-[6px] flex-wrap">
            <span className="flex-1" />
            <Button variant="ghost" onClick={() => { onChange(null) }}>{readOnly ? t('close') : t('cancel')}</Button>
            {!readOnly && <Button variant="primary" disabled={busy} onClick={() => { onSave() }}>{t('save')}</Button>}
          </div>
        </div>
      )}
    </Modal>
  )
}

export interface SkillDeleteModalProps {
  open: boolean
  title: string
  description: string | undefined
  body: string
  busy: boolean
  t: Translate
  onClose: () => void
  onConfirm: () => void
}

export function SkillDeleteModal({
  open,
  title,
  description,
  body,
  busy,
  t,
  onClose,
  onConfirm,
}: SkillDeleteModalProps): ReactElement {
  return (
    <Modal
      open={open}
      onClose={onClose}
      closeLabel={t('close')}
      title={title}
      description={description}
      footer={(
        <>
          <Button variant="ghost" disabled={busy} onClick={onClose}>{t('cancel')}</Button>
          <Button variant="danger" disabled={busy} onClick={onConfirm}>{t('delete')}</Button>
        </>
      )}
    >
      <p>{body}</p>
    </Modal>
  )
}

export interface SkillImportModalProps {
  open: boolean
  repositoryUrl: string
  busy: boolean
  formError: string | null
  t: Translate
  onClose: () => void
  onUrlChange: (value: string) => void
  onImport: () => void
}

export function SkillImportModal({
  open,
  repositoryUrl,
  busy,
  formError,
  t,
  onClose,
  onUrlChange,
  onImport,
}: SkillImportModalProps): ReactElement {
  return (
    <Modal open={open} onClose={onClose} closeLabel={t('close')} title={t('importRepositoryTitle')} className="w-[min(680px,100%)]!">
      <div className="flex flex-col gap-[10px]">
        <Text tone="tertiary">{t('importRepositoryHint')}</Text>
        <Field label={t('repository')}>
          <Input
            autoFocus
            placeholder={t('importRepositoryPlaceholder')}
            value={repositoryUrl}
            onChange={event => onUrlChange(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter')
                onImport()
            }}
          />
        </Field>
        {formError && <Text tone="error">{formError}</Text>}
        <div className="flex items-center gap-[6px] flex-wrap">
          <span className="flex-1" />
          <Button variant="ghost" disabled={busy} onClick={onClose}>{t('cancel')}</Button>
          <Button variant="primary" disabled={busy || repositoryUrl.trim() === ''} onClick={onImport}>{t('importRepository')}</Button>
        </div>
      </div>
    </Modal>
  )
}
