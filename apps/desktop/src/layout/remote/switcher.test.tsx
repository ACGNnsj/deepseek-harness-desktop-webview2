  it.each(['Enter', ' '])('设备行新窗口按钮可聚焦并由 %s 激活，不触发行切换', async (key) => {
    account = 'one'
    activeDeviceId = 'lab'
    renderSwitcher()
    const menu = await openMenu()
    const studio = await within(menu).findByRole('menuitem', { name: 'Studio' })
    const button = within(studio).getByRole('button', { name: 'remote.open_new_window' })
    expect(button.tagName).toBe('BUTTON')
    expect(button.tabIndex).toBe(0)
    button.focus()
    expect(document.activeElement).toBe(button)
    fireEvent.keyDown(button, { key })
    fireEvent.keyUp(button, { key })
    await waitFor(() => expect(openDeviceWindow).toHaveBeenCalledOnce())
    expect(invokeSpy).toHaveBeenCalledWith('open_remote_device_window', { scope: 'one', deviceId: 'studio' })
    expect(switchDevice).not.toHaveBeenCalled()
    expect(reloadWebview).not.toHaveBeenCalled()
    expect(menu.isConnected).toBe(true)
  })

  it.each(['Enter', ' '])('机器行新窗口按钮可聚焦并由 %s 激活，不触发行切换', async (key) => {
    engineMachines = [machineOf({ id: 'm1', name: 'alpha', state: 'connected', tunnelBaseUrl: 'http://127.0.0.1:4001' })]
    renderSwitcher()
    const menu = await openMenu()
    const alpha = await within(menu).findByRole('menuitem', { name: 'alpha' })
    const button = within(alpha).getByRole('button', { name: 'remote.open_new_window' })
    expect(button.tagName).toBe('BUTTON')
    expect(button.tabIndex).toBe(0)
    button.focus()
    expect(document.activeElement).toBe(button)
    fireEvent.keyDown(button, { key })
    fireEvent.keyUp(button, { key })
    await waitFor(() => expect(invokeSpy).toHaveBeenCalledWith('remote_open_window', { machineId: 'm1' }))
    expect(changeSpy).not.toHaveBeenCalledWith('http://127.0.0.1:4001', null)
    expect(requests('POST /api/tauri/remote/machines/connect')).toHaveLength(0)
    expect(menu.isConnected).toBe(true)
  })

  it.each([
    { activeId: 'lab', current: 'Lab', target: 'Studio', deviceId: 'studio' },
    { activeId: 'studio', current: 'Studio', target: 'Lab', deviceId: 'lab' },
  ])('点击 Remote 设备 $target 的图标只请求新建窗口，原窗口保留 $current', async ({ activeId, current, target, deviceId }) => {
    account = 'two'
    activeDeviceId = activeId
    engineMachines = [machineOf({ id: deviceId, name: 'alpha' })]
    const opening = Promise.withResolvers<void>()
    openDeviceWindow.mockReturnValueOnce(opening.promise)
    renderSwitcher()
    const trigger = await screen.findByRole('button', { name: 'remote.switcher' })
    await waitFor(() => expect(trigger.textContent).toBe(current))
    const menu = await openMenu(trigger)
    const device = within(menu).getByRole('menuitem', { name: target })
    const button = within(device).getByRole('button', { name: 'remote.open_new_window' })
    fireEvent.pointerDown(button)
    fireEvent.pointerUp(button)
    fireEvent.click(button)
    await waitFor(() => expect(button.getAttribute('aria-busy')).toBe('true'))
    fireEvent.click(button)
    opening.resolve()
    await waitFor(() => expect(button.getAttribute('aria-busy')).toBe('false'))
    expect(openDeviceWindow).toHaveBeenCalledOnce()
    expect(invokeSpy).toHaveBeenCalledWith('open_remote_device_window', { scope: 'two', deviceId })
    expect(switchDevice).not.toHaveBeenCalled()
    expect(reloadWebview).not.toHaveBeenCalled()
    expect(invokeSpy).not.toHaveBeenCalledWith('navigate_remote_harness', expect.anything())
    expect(invokeSpy).not.toHaveBeenCalledWith('remote_open_window', expect.anything())
    expect(requests('POST /api/tauri/remote/machines/connect')).toHaveLength(0)
    expect(trigger.textContent).toBe(current)
    expect(toastSpy).not.toHaveBeenCalled()
  })

  it('当前 Remote 设备也能另开窗口，创建失败只提示一次且可重试', async () => {
    account = 'one'
    activeDeviceId = 'studio'
    openDeviceWindow.mockRejectedValueOnce(new Error('window creation failed'))
    renderSwitcher()
    const menu = await openMenu()
    const studio = await within(menu).findByRole('menuitem', { name: /^Studio\b/, description: 'remote.current' })
    const button = within(studio).getByRole('button', { name: 'remote.open_new_window' })
    fireEvent.click(button)
    await waitFor(() => expect(toastSpy).toHaveBeenCalledExactlyOnceWith('remote.open_window_failed', { variant: 'danger' }))
    fireEvent.click(button)
    await waitFor(() => expect(openDeviceWindow).toHaveBeenCalledTimes(2))
    expect(switchDevice).not.toHaveBeenCalled()
    expect(reloadWebview).not.toHaveBeenCalled()
    expect(within(menu).getByRole('menuitem', { description: 'remote.current' })).toBe(studio)
  })

  it('新窗口按钮常驻所有机器行：点击只发 remote_open_window，不触发切换', async () => {
    engineMachines = [
      machineOf({ id: 'm1', name: 'alpha', state: 'connected', tunnelBaseUrl: 'http://127.0.0.1:4001' }),
      machineOf({ id: 'm2', name: 'beta', state: 'disconnected' }),
    ]
    renderSwitcher()
    const menu = await openMenu()
    const buttons = within(menu).getAllByRole('button', { name: 'remote.open_new_window' })
    expect(buttons).toHaveLength(2)
    fireEvent.click(buttons[0]!)
    await waitFor(() => expect(invokeSpy).toHaveBeenCalledWith('remote_open_window', { machineId: 'm1' }))
    expect(within(menu).queryByText('remote.disconnect_active')).toBeNull()
    fireEvent.keyDown(menu, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())
    expect(changeSpy).toHaveBeenLastCalledWith('', null)
    expect(screen.getByRole('button', { name: 'remote.switcher' }).textContent).toContain('remote.local')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(requests('POST /api/tauri/remote/machines/connect')).toHaveLength(0)
  })

  it('未连接机器的新窗口按钮：先等连接成功再开新窗口', async () => {
    engineMachines = [machineOf({ id: 'm2', name: 'beta', state: 'disconnected' })]
    renderSwitcher()
    const menu = await openMenu()
    fireEvent.click(within(menu).getByRole('button', { name: 'remote.open_new_window' }))
    await waitFor(() => expect(requests('POST /api/tauri/remote/machines/connect')).toHaveLength(1))
    await waitFor(() => expect(invokeSpy).toHaveBeenCalledWith('remote_open_window', { machineId: 'm2' }))
    fireEvent.keyDown(menu, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull())
    expect(changeSpy).toHaveBeenLastCalledWith('', null)
    expect(screen.getByRole('button', { name: 'remote.switcher' }).textContent).toContain('remote.local')
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('机器行把 user@host:port 收进 hover 才显示的 title', async () => {
    engineMachines = [machineOf({ id: 'm1', name: 'alpha', host: '10.1.1.1', port: 22, user: 'root', state: 'disconnected' })]
    renderSwitcher()
    const menu = await openMenu()
    expect(within(menu).queryByText('root@10.1.1.1:22')).toBeNull()
    expect(within(menu).getByText('alpha').closest('[title]')?.getAttribute('title')).toBe('root@10.1.1.1:22')
  })
})
