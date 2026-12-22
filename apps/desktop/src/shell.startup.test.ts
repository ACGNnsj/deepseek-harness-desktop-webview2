// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest'
import { startShell } from './shell'

const boundary = vi.hoisted(() => ({ createRoot: vi.fn(), render: vi.fn() }))
vi.mock('react-dom/client', () => ({ createRoot: boundary.createRoot }))
vi.mock('@/layout', () => ({ App: () => null }))
vi.mock('@/config/client', () => ({ queryClient: {} }))
vi.mock('@/components/toast-provider', () => ({ ToastProvider: () => null }))
vi.mock('@/utils/logger', () => ({}))
vi.mock('@/hooks/use-theme-adaptive', () => ({ getInitialTheme: () => 'light' }))

afterEach(() => {
  vi.restoreAllMocks()
  vi.clearAllMocks()
  document.querySelector('[data-dsh-shell-host]')?.remove()
  document.querySelector('[data-dsh-shell-property-style]')?.remove()
  document.querySelectorAll('[data-dsh-shell-drag-neutralizer]').forEach(element => element.remove())
  delete document.documentElement.dataset.platform
  document.querySelectorAll('[data-bt-dialog-mask]').forEach((element) => {
    element.remove()
  })
  delete document.documentElement.dataset.windowsTitlebar
  delete (globalThis as { __DSH_SHELL_CSS__?: string }).__DSH_SHELL_CSS__
  delete (globalThis as { __DSH_SHELL_PROPERTY_CSS__?: string }).__DSH_SHELL_PROPERTY_CSS__
})

it('defers the real shell entry until the document root exists', () => {
  boundary.createRoot.mockReturnValue({ render: boundary.render })
  const root = document.documentElement
  document.removeChild(root)
  try {
    expect(() => startShell()).not.toThrow()
    expect(boundary.createRoot).not.toHaveBeenCalled()
  }
  finally {
    document.appendChild(root)
  }
  document.dispatchEvent(new Event('DOMContentLoaded'))
  expect(root.dataset.theme).toBe('light')
  expect(document.body.querySelector('[data-dsh-shell-host]')).not.toBeNull()
  expect(document.body.querySelector('[data-dsh-shell-host]')?.hasAttribute('data-react-aria-top-layer'), '宿主必须对 react-aria 的 ariaHideOutside 豁免，否则 Shadow 内浮层会被标成 inert').toBe(true)
  expect(document.querySelector('[data-dsh-shell-host]')?.shadowRoot?.getElementById('dsh-shell-root')).not.toBeNull()
  expect(boundary.createRoot).toHaveBeenCalledTimes(1)
  expect(boundary.render).toHaveBeenCalledTimes(1)
})

it('registers Tailwind properties in the light DOM while the shadow tree only gets the rest', () => {
  boundary.createRoot.mockReturnValue({ render: boundary.render })
  ;(globalThis as { __DSH_SHELL_CSS__?: string }).__DSH_SHELL_CSS__ = '.border-2{border-style:var(--tw-border-style);border-width:2px}'
  ;(globalThis as { __DSH_SHELL_PROPERTY_CSS__?: string }).__DSH_SHELL_PROPERTY_CSS__ = '@property --tw-border-style{syntax:"*";inherits:false;initial-value:solid}'
  startShell()
  const propertyStyle = document.head.querySelector('style[data-dsh-shell-property-style]')
  expect(propertyStyle?.textContent).toContain('@property --tw-border-style')
  expect(document.querySelector('[data-dsh-shell-host]')?.shadowRoot?.querySelector('style')?.textContent)
    .toBe('.border-2{border-style:var(--tw-border-style);border-width:2px}')
  startShell()
  expect(document.head.querySelectorAll('style[data-dsh-shell-property-style]')).toHaveLength(1)
})

it('reserves the macOS window control strip above the settings rail through the light DOM', () => {
  boundary.createRoot.mockReturnValue({ render: boundary.render })
  document.documentElement.dataset.platform = 'darwin'
  startShell()
  const style = [...document.querySelectorAll('style[data-dsh-shell-drag-neutralizer]')].map(element => element.textContent).join('')
  expect(style).toContain('html[data-platform="darwin"] [data-shortcut-modal="settings"][data-slot-sidebar="dsh-tauri-ui"]>div:first-child{padding-top:calc(var(--dsh-frame-top-clearance,48px) + 6px)}')
  const dialog = document.createElement('div')
  dialog.dataset.shortcutModal = 'settings'
  dialog.dataset.slotSidebar = 'dsh-tauri-ui'
  const rail = document.createElement('div')
  dialog.append(rail)
  document.body.append(dialog)
  try {
    expect(rail.matches('html[data-platform="darwin"] [data-shortcut-modal="settings"][data-slot-sidebar="dsh-tauri-ui"]>div:first-child')).toBe(true)
    delete document.documentElement.dataset.platform
    expect(rail.matches('html[data-platform="darwin"] [data-shortcut-modal="settings"][data-slot-sidebar="dsh-tauri-ui"]>div:first-child')).toBe(false)
  }
  finally {
    dialog.remove()
  }
})
