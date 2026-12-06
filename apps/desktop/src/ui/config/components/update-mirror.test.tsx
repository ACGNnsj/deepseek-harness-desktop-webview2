// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { defineStore } from 'valtio-define'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ConfigUpdateMirror } from './update-mirror'

const mocks = vi.hoisted(() => ({ setting: {} as any, toast: vi.fn() }))
vi.mock('@/store', () => ({
  store: {
    get setting() {
      return mocks.setting
    },
  },
}))
vi.mock('@/utils/toast', () => ({ toast: mocks.toast }))
vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string) => key }) }))

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
})

function setup(initial?: string, fail = false) {
  const update = vi.fn(async (value: { updateMirror?: string }) => {
    if (fail)
      throw new Error('disk write failed')
    mocks.setting.$patch({ update_mirror: value.updateMirror })
  })
  mocks.setting = defineStore({
    state: () => ({ update_mirror: initial } as { update_mirror?: string }),
    actions: { update },
  })
  const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } })
  render(<QueryClientProvider client={client}><ConfigUpdateMirror /></QueryClientProvider>)
  return update
}

function mirrorInput(): HTMLInputElement {
  return screen.getByRole('textbox', { name: 'ui.update_mirror' }) as HTMLInputElement
}

describe('update mirror setting', () => {
  it('reflects the persisted mirror prefix', () => {
    setup('https://gh-proxy.org/')

    expect(mirrorInput().value).toBe('https://gh-proxy.org/')
  })

  it('falls back to an empty mirror when the persisted field is missing', () => {
    setup(undefined)

    expect(mirrorInput().value).toBe('')
  })

  it('writes the trimmed mirror prefix through the backend command', async () => {
    const update = setup('')

    fireEvent.change(mirrorInput(), { target: { value: '  https://gh-proxy.org/  ' } })
    fireEvent.click(screen.getByRole('button', { name: 'buttons.save' }))

    await waitFor(() => expect(update).toHaveBeenLastCalledWith({ updateMirror: 'https://gh-proxy.org/' }))
    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('messages.update_mirror_saved'))
  })

  it('surfaces a failed write as a danger toast and keeps the persisted value', async () => {
    setup('https://gh-proxy.org/', true)

    fireEvent.change(mirrorInput(), { target: { value: 'https://mirror.example/' } })
    fireEvent.click(screen.getByRole('button', { name: 'buttons.save' }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('messages.update_mirror_failed', { variant: 'danger' }))
    expect(mocks.setting.update_mirror).toBe('https://gh-proxy.org/')
  })
})
