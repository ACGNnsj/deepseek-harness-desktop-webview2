// @vitest-environment jsdom
import type { ComponentProps, ReactNode } from 'react'
import type { ModelsOperations } from './operations.ts'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { createElement } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ModelListEditor } from './ModelListEditor.tsx'

vi.mock('@deepseek-ai/dsh-client-ui-primitives', async () => {
  const { createElement: h } = await import('react')
  const Button = ({ children, ...props }: ComponentProps<'button'>) => h('button', props, children)
  const Modal = ({ open, children }: { open?: boolean, children?: ReactNode }) => open ? h('div', null, children) : null
  return { Button, Modal, rankByName: undefined }
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe('modelListEditor model discovery search', () => {
  it('filters candidates by display name without rankByName', async () => {
    const operations: ModelsOperations = {
      describeCredential: vi.fn(),
      storeCredential: vi.fn(),
      removeCredential: vi.fn(),
      writeSettings: vi.fn(),
      discoverModels: vi.fn(async () => ({
        kind: 'found' as const,
        models: [
          { id: 'deepseek-flash', name: 'Fast Chat' },
          { id: 'deepseek-reasoner', name: 'Deep Reasoning' },
        ],
      })),
    }

    render(createElement(ModelListEditor, {
      models: [],
      probe: { settingsNs: 'providers.test', provider: 'openai' },
      operations,
      t: key => key,
      disabled: false,
      onChange: vi.fn(),
      onBusyChange: vi.fn(),
    }))

    fireEvent.click(screen.getByRole('button', { name: 'fetchModels' }))
    const search = await screen.findByRole('searchbox')
    fireEvent.change(search, { target: { value: 'Fast Chat' } })

    expect(await screen.findByText('deepseek-flash')).toBeTruthy()
    expect(screen.queryByText('deepseek-reasoner')).toBeNull()
  })
})
