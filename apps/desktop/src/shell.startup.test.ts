
it('installs the self-drawn frame rules into the light DOM before mounting the shell', () => {
  boundary.createRoot.mockReturnValue({ render: boundary.render })
  startShell()
  const style = document.head.querySelector('style[data-dsh-frame-style]')
  expect(style).not.toBeNull()
  expect(style?.textContent).toContain('html[data-dsh-frame="border"] #root')
  expect(style?.textContent).toContain('clip-path')
  expect(style?.textContent).not.toContain(':host')
  startShell()
  expect(document.head.querySelectorAll('style[data-dsh-frame-style]')).toHaveLength(1)
})

it('keeps the navbar below global DS Bot masks through exit and restores it after the last mask closes', () => {
  boundary.createRoot.mockReturnValue({ render: boundary.render })
  document.documentElement.dataset.windowsTitlebar = ''
  startShell()
  const host = document.querySelector('[data-dsh-shell-host]')!
  const settings = document.createElement('div')
  settings.dataset.btDialogMask = ''
  settings.dataset.variant = 'console'
  settings.style.zIndex = '60'
  document.body.append(settings)
  expect(Number(getComputedStyle(host).zIndex)).toBeLessThan(60)
  expect(Number(getComputedStyle(host).zIndex)).toBeGreaterThan(50)
  const modal = document.createElement('div')
  modal.dataset.btDialogMask = ''
  modal.style.zIndex = '75'
  document.body.append(modal)
  settings.remove()
  modal.dataset.leaving = ''
  expect(Number(getComputedStyle(host).zIndex)).toBeLessThan(75)
  modal.remove()
  expect(getComputedStyle(host).zIndex).toBe('999')
})

it('keeps the shell layer unchanged for a local DS Bot palette or a native titlebar', () => {
  boundary.createRoot.mockReturnValue({ render: boundary.render })
  startShell()
  const host = document.querySelector('[data-dsh-shell-host]')!
  const palette = document.createElement('div')
  palette.dataset.btDialogMask = ''
  palette.dataset.variant = 'palette'
  document.body.append(palette)
  expect(getComputedStyle(host).zIndex).toBe('999')
  palette.dataset.local = ''
  document.documentElement.dataset.windowsTitlebar = ''
  expect(getComputedStyle(host).zIndex).toBe('999')
})
