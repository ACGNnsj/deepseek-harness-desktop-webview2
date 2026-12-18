
  it('未下载的 npm 版本行点「切换」先安装再激活', async () => {
    cores = [{ ...managedFixture, id: `app-${nextPatch}`, version: nextPatch, tag: '', present: false, active: false, removable: false }]
    renderCore()

    fireEvent.click(await screen.findByRole('button', { name: 'Switch' }))
    const dialog = await findDialog()
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm' }))

    await waitFor(() => expect(mocks.coreStart).toHaveBeenCalledWith('', nextPatch, true))
    await waitFor(() => expect(mocks.coreActivate).toHaveBeenCalledWith(nextPatch))
    expect(mocks.invoke).not.toHaveBeenCalledWith('set_active_core', expect.anything())
  })

  it('npm 安装返回失败时不再调用激活并提示切换失败', async () => {
    cores = [{ ...managedFixture, id: `app-${nextPatch}`, version: nextPatch, tag: '', present: false, active: false, removable: false }]
    mocks.coreStart.mockResolvedValueOnce(false)
    renderCore()

    fireEvent.click(await screen.findByRole('button', { name: 'Switch' }))
    const dialog = await findDialog()
    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm' }))

    await waitFor(() => expect(mocks.coreStart).toHaveBeenCalledWith('', nextPatch, true))
    expect(mocks.coreActivate).not.toHaveBeenCalled()
    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith(enUS['core.switch_failed'], {}))
  })
})

describe('本地核心更新档案安全', () => {
  it('manages one target at a time: the local machine or a remote machine', async () => {
    mocks.loadRemoteMachines.mockResolvedValue({
      enabled: true,
      machines: [{ id: 'build', name: 'Build box', state: 'connected' }],
    })
    mocks.getCoreCurrent.mockResolvedValue({
      item: {
        id: 'remote:build:remote',
        scope: 'remote',
        machineId: 'build',
        remoteProfile: 'remote',
        capabilities: ['listVersions', 'installVersion'],
        platforms: ['linux-x64'],
        availability: 'present',
        slots: [{
          kind: 'installed',
          slotKey: 'dsh',
          version: '0.2.4',
          dir: '/home/remote/.dsh-desktop/dependencies/dsh',
          active: true,
          removable: false,
          preview: false,
        }],
      },
    })
    renderCore()

    expect(await screen.findByText('0.2.2-rc.1')).toBeTruthy()
    expect(screen.queryByTestId('dsh-core-remote-list')).toBeNull()

    const select = screen.getByTestId('dsh-config-core-target').closest('[data-slot="select"]')!.querySelector('select')!
    fireEvent.change(select, { target: { value: 'remote:build' } })

    expect(await screen.findByTestId('dsh-core-remote-list')).toBeTruthy()
    expect(await screen.findByText('0.2.4')).toBeTruthy()
    expect(screen.queryByText('0.2.2-rc.1')).toBeNull()
  })

  it('keeps a remote machine named local apart from the local core scope', async () => {
    mocks.loadRemoteMachines.mockResolvedValue({
      enabled: true,
      machines: [{ id: 'local', name: 'Local box', state: 'connected' }],
    })
    mocks.getCoreCurrent.mockResolvedValue({
      item: {
        id: 'remote:local:remote',
        scope: 'remote',
        machineId: 'local',
        remoteProfile: 'remote',
        capabilities: ['listVersions', 'installVersion', 'activate'],
        platforms: ['linux-x64'],
        availability: 'present',
        slots: [{
          kind: 'installed',
          slotKey: 'dsh',
          version: '0.2.4',
          dir: '/home/remote/.dsh-desktop/dependencies/dsh',
          active: true,
          removable: false,
          preview: false,
        }],
      },
    })
    renderCore()

    expect(await screen.findByText('0.2.2-rc.1')).toBeTruthy()
    const select = screen.getByTestId('dsh-config-core-target').closest('[data-slot="select"]')!.querySelector('select')!
    fireEvent.change(select, { target: { value: 'remote:local' } })

    expect(await screen.findByTestId('dsh-core-remote-list')).toBeTruthy()
    expect(await screen.findByText('0.2.4')).toBeTruthy()
    expect(mocks.getCoreCurrent).toHaveBeenCalledWith({ machineId: 'local' })
    expect(screen.queryByText('0.2.2-rc.1')).toBeNull()
  })

  it('falls back to the local core scope when the selected remote machine disappears', async () => {
    mocks.loadRemoteMachines.mockResolvedValue({
      enabled: true,
      machines: [{ id: 'build', name: 'Build box', state: 'connected' }],
    })
    mocks.getCoreCurrent.mockResolvedValue({
      item: {
        id: 'remote:build:remote',
        scope: 'remote',
        machineId: 'build',
        remoteProfile: 'remote',
        capabilities: ['listVersions', 'installVersion', 'activate'],
        platforms: ['linux-x64'],
        availability: 'present',
        slots: [],
      },
    })
    const { client } = renderCore()
    await waitFor(() => {
      const option = screen.getByTestId('dsh-config-core-target').closest('[data-slot="select"]')?.querySelector('option[value="remote:build"]')
      expect(option).not.toBeNull()
    })
    const select = screen.getByTestId('dsh-config-core-target').closest('[data-slot="select"]')!.querySelector('select')!
    fireEvent.change(select, { target: { value: 'remote:build' } })
    await screen.findByTestId('dsh-core-remote-list')

    mocks.loadRemoteMachines.mockResolvedValue({ enabled: true, machines: [] })
    await client.invalidateQueries({ queryKey: queryKeys.remoteMachines })

    expect(await screen.findByText('0.2.2-rc.1')).toBeTruthy()
    expect(screen.queryByTestId('dsh-core-remote-list')).toBeNull()
  })

  it('在用本地核心不可原地更新，提示先切受管核心且不发送更新命令', async () => {
    cores[0].active = true
    cores[1].active = false
    renderCore()

    fireEvent.click(await screen.findByRole('button', { name: 'Update Local Core' }))

    await waitFor(expectManagedWarning)
    expect(mocks.invoke).not.toHaveBeenCalledWith('update_local_core')
    expectNoCoreOrProfileSwitch()
  })

  it('未在用的本地核心可更新至包管理器实际版本，保持受管核心并提示手动切回', async () => {
    renderCore()

    fireEvent.click(await screen.findByRole('button', { name: 'Update Local Core' }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('Local core updated: 0.3.0-rc.1', {
      variant: 'success',
      description: 'The desktop will keep using the current managed core. Switch back to the local core manually.',
      timeout: 10_000,
    }))
    expect(mocks.invoke).toHaveBeenCalledWith('update_local_core')
    expect((screen.getByRole('checkbox', { name: '0.2.2-rc.2' }) as HTMLInputElement).checked).toBe(true)
    expectNoCoreOrProfileSwitch()
  })

  it('旧本地核心已回退受管核心时仍可更新，不把低于下限误当在用', async () => {
    cores[0].version = '0.1.6'
    renderCore()
    fireEvent.click(await screen.findByRole('button', { name: 'Incompatible versions (1)' }))

    fireEvent.click(screen.getByRole('button', { name: 'Update Local Core' }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('Local core updated: 0.3.0-rc.1', {
      variant: 'success',
      description: 'The desktop will keep using the current managed core. Switch back to the local core manually.',
      timeout: 10_000,
    }))
    expect(mocks.invoke).toHaveBeenCalledWith('update_local_core')
    expectNoCoreOrProfileSwitch()
  })

  it.each([
    'CORE_LOCAL_UPDATE_REQUIRES_APP',
    new Error('CORE_LOCAL_UPDATE_REQUIRES_APP'),
    'CORE_LOCAL_UPDATE_REQUIRES_APP: switch to a supported managed core before updating the local core',
    new Error('CORE_LOCAL_UPDATE_REQUIRES_APP: switch to a supported managed core before updating the local core'),
    'CORE_LOCAL_UPDATE_REQUIRES_APP: a supported managed core must be installed before updating the local core',
    new Error('CORE_LOCAL_UPDATE_REQUIRES_APP: a supported managed core must be installed before updating the local core'),
  ])('列表过期但 Native 拒绝在用本地更新时映射可操作警告，不改档案或重启（%s）', async (error) => {
    updateError = error
    renderCore()

    fireEvent.click(await screen.findByRole('button', { name: 'Update Local Core' }))

    await waitFor(expectManagedWarning)
    expect(mocks.invoke).toHaveBeenCalledWith('update_local_core')
    expect(mocks.toast).toHaveBeenCalledTimes(1)
    expectNoCoreOrProfileSwitch()
    expect((screen.getByRole('button', { name: 'Update Local Core' }) as HTMLButtonElement).disabled).toBe(false)
  })

  it.each([
    'npm exited with code 1',
    new Error('npm exited with code 1'),
    'CORE_LOCAL_UPDATE_REQUIRES_APPENDED: unrelated failure',
    new Error('CORE_LOCAL_UPDATE_REQUIRES_APPENDED: unrelated failure'),
    'npm failed: CORE_LOCAL_UPDATE_REQUIRES_APP',
    new Error('npm failed: CORE_LOCAL_UPDATE_REQUIRES_APP'),
  ])('非契约错误保持原核心及档案，保留通用失败提示和重试状态（%s）', async (error) => {
    updateError = error
    const errorLog = vi.spyOn(console, 'error').mockImplementation(() => {})
    renderCore()

    fireEvent.click(await screen.findByRole('button', { name: 'Update Local Core' }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('Failed to update the local core', {}))
    expect(errorLog).toHaveBeenCalledWith('[ConfigCore] update local core failed:', error)
    expectNoCoreOrProfileSwitch()
    expect((screen.getByRole('checkbox', { name: '0.2.2-rc.1' }) as HTMLInputElement).checked).toBe(false)
    expect((screen.getByRole('button', { name: 'Update Local Core' }) as HTMLButtonElement).disabled).toBe(false)
  })

  it('更新为受支持的本地版本后手动切回只显示普通确认，取消不切核心', async () => {
    updateVersion = '0.2.2'
    renderCore()
    fireEvent.click(await screen.findByRole('button', { name: 'Update Local Core' }))
    const updatedLocal = await screen.findByRole('checkbox', { name: '0.2.2' })
    fireEvent.click(updatedLocal)

    const dialog = await findDialog()
    expect(within(dialog).queryByRole('textbox')).toBeNull()
    expect(within(dialog).getByRole('heading').textContent).toBe('Switch version')
    expectNoCoreOrProfileSwitch()

    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expectNoCoreOrProfileSwitch()
  })
})

describe('核心格式（ASAR）开关', () => {
  async function openAdvanced() {
    renderCore()
    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))
    const toggle = await screen.findByRole('switch', { name: 'ASAR' })
    await waitFor(() => expect((toggle as HTMLButtonElement).disabled).toBe(false))
    return toggle
  }

  it('高级选项默认收起，展开后显示默认开启的 ASAR 开关', async () => {
    renderCore()
    expect(screen.queryByRole('switch', { name: 'ASAR' })).toBeNull()

    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))

    const toggle = await screen.findByRole('switch', { name: 'ASAR' })
    await waitFor(() => expect((toggle as HTMLInputElement).checked).toBe(true))
    const hint = enUS['core.asar_hint']
    expect(screen.getByText(hint).textContent).toBe(hint)
  })

  it('关闭 ASAR 先警告，选择非 ASAR 核心并确认后才切换和重启', async () => {
    const toggle = await openAdvanced()
    fireEvent.click(toggle)

    const dialog = await findDialog()
    expect(within(dialog).getByRole('heading').textContent).toBe(enUS['core.asar_confirm_title'])
    const description = enUS['core.asar_confirm_desc']
    expect(within(dialog).getByText(description).textContent).toBe(description)
    expect(mocks.invoke).not.toHaveBeenCalledWith('set_core_asar', expect.anything())

    fireEvent.click(within(dialog).getByRole('button', { name: 'Confirm' }))

    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(mocks.invoke).not.toHaveBeenCalledWith('set_core_asar', expect.anything())
    expect(mocks.restart).not.toHaveBeenCalled()
    expect((toggle as HTMLInputElement).checked).toBe(false)

    fireEvent.click(await screen.findByRole('button', { name: `Switch ${nextPatch}` }))
    const confirm = await findDialog()
    expect(within(confirm).getByRole('heading').textContent).toBe(enUS['core.switch_confirm_title'])
    const confirmDescription = enUS['core.asar_switch_confirm_desc'].replace('{{version}}', nextPatch)
    expect(within(confirm).getByText(confirmDescription).textContent).toBe(confirmDescription)
    expect(mocks.invoke).not.toHaveBeenCalledWith('set_core_asar', expect.anything())

    fireEvent.click(within(confirm).getByRole('button', { name: 'Confirm' }))

    await waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('set_core_asar', {
      enabled: false,
      tag: managedFixture.tag,
    }))
    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith(`Downloading and switching to core ${nextPatch}…`, {
      variant: 'accent',
      timeout: 0,
    }))
    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('Switched to the directory core', {
      variant: 'accent',
      description: 'Core switched — restarting the service…',
      timeout: 10_000,
    }))
    await waitFor(() => expect(mocks.restart).toHaveBeenCalledTimes(1))
    expect((toggle as HTMLInputElement).checked).toBe(false)
  })

  it('取消确认框不切换格式、不重启', async () => {
    const toggle = await openAdvanced()
    fireEvent.click(toggle)

    const dialog = await findDialog()
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(mocks.invoke).not.toHaveBeenCalledWith('set_core_asar', expect.anything())
    expect(mocks.restart).not.toHaveBeenCalled()
    expect((toggle as HTMLInputElement).checked).toBe(true)
  })

  it('切换期间通过 toast 展示下载进度', async () => {
    let release!: () => void
    asarWait = new Promise<void>((resolve) => {
      release = resolve
    })
    const toggle = await openAdvanced()
    fireEvent.click(toggle)
    fireEvent.click(within(await findDialog()).getByRole('button', { name: 'Confirm' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    fireEvent.click(await screen.findByRole('button', { name: `Switch ${nextPatch}` }))
    fireEvent.click(within(await findDialog()).getByRole('button', { name: 'Confirm' }))

    await waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('set_core_asar', {
      enabled: false,
      tag: managedFixture.tag,
    }))
    mocks.listeners['install-progress']?.({ payload: {
      title: '',
      detail: 'Extracting 50%',
      log: '',
      type: 'extract',
      percentage: 50,
      progress: 50,
    } })
    await waitFor(() => expect(mocks.toast.update).toHaveBeenCalledWith(undefined, {
      title: `Downloading and switching to core ${nextPatch}…`,
      description: '50% · Extracting 50%',
    }))
    release()
    await waitFor(() => expect(mocks.restart).toHaveBeenCalledTimes(1))
  })

  it('随包内核构建禁用 ASAR 开关', async () => {
    cores = [{ ...managedFixture, id: 'app-bundled', bundled: true }]
    renderCore()
    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))

    const toggle = await screen.findByRole('switch', { name: 'ASAR' })
    expect((toggle as HTMLButtonElement).disabled).toBe(true)
  })

  it('本地核心生效时禁用 ASAR 开关', async () => {
    cores = [{ ...localFixture, active: true }, { ...managedFixture, active: false }]
    renderCore()
    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))
    expect((await screen.findByRole('switch', { name: 'ASAR' }) as HTMLInputElement).disabled).toBe(true)
  })

  it('切换失败时提示失败并保留原格式', async () => {
    coreAsarError = 'CORE_ASAR_SWITCH_FAILED: download unavailable'
    const errorLog = vi.spyOn(console, 'error').mockImplementation(() => {})
    const toggle = await openAdvanced()
    fireEvent.click(toggle)
    fireEvent.click(within(await findDialog()).getByRole('button', { name: 'Confirm' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    fireEvent.click(await screen.findByRole('button', { name: `Switch ${nextPatch}` }))
    fireEvent.click(within(await findDialog()).getByRole('button', { name: 'Confirm' }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('Failed to switch the core format', { variant: 'danger', description: coreAsarError }))
    expect(errorLog).toHaveBeenCalledWith('[ConfigCore] switch core format failed:', coreAsarError)
    expect(mocks.restart).not.toHaveBeenCalled()
    expect((toggle as HTMLInputElement).checked).toBe(true)
  })
})

describe('核心目录（依赖根）迁移', () => {
  async function openAdvanced(): Promise<HTMLButtonElement> {
    renderCore()
    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))
    const change = await screen.findByRole('button', { name: enUS['core.deps_root_change'] }) as HTMLButtonElement
    await waitFor(() => expect(change.disabled).toBe(false))
    return change
  }

  it('高级选项里显示当前核心目录与「更改路径」入口', async () => {
    renderCore()
    expect(screen.queryByRole('button', { name: enUS['core.deps_root_change'] })).toBeNull()

    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))

    expect(await screen.findByText(depsRoot.root)).toBeTruthy()
    expect(screen.getByText(enUS['core.deps_root'])).toBeTruthy()
  })

  it('确认后迁移核心目录、提示成功并重启服务', async () => {
    const change = await openAdvanced()
    fireEvent.click(change)

    const dialog = await findDialog()
    expect(within(dialog).getByRole('heading').textContent).toBe(enUS['core.deps_root_confirm_title'])
    expect(mocks.invoke).not.toHaveBeenCalledWith('migrate_dependencies_root', expect.anything())

    fireEvent.click(within(dialog).getByRole('button', { name: enUS['core.deps_root_confirm'] }))

    await waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('preview_dependencies_root_migration', { path: depsPick }))
    await waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('migrate_dependencies_root', { path: depsPick }))
    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith(enUS['core.deps_root_migrated_toast'], { variant: 'success' }))
    await waitFor(() => expect(mocks.restart).toHaveBeenCalledTimes(1))
  })

  it('取消确认框不迁移也不重启', async () => {
    const change = await openAdvanced()
    fireEvent.click(change)

    fireEvent.click(within(await findDialog()).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(mocks.invoke).not.toHaveBeenCalledWith('migrate_dependencies_root', expect.anything())
    expect(mocks.restart).not.toHaveBeenCalled()
  })

  it('选目录被取消时不弹确认框、不迁移', async () => {
    depsPick = null
    const change = await openAdvanced()
    fireEvent.click(change)

    await waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('pick_dependencies_root'))
    expect(screen.queryByRole('alertdialog')).toBeNull()
    expect(mocks.invoke).not.toHaveBeenCalledWith('migrate_dependencies_root', expect.anything())
    expect(mocks.restart).not.toHaveBeenCalled()
  })

  it('目标磁盘空间不足时拒绝迁移并说明缺口', async () => {
    depsPreview = { ...depsPreview, enoughSpace: false, targetFreeBytes: 1024 }
    const errorLog = vi.spyOn(console, 'error').mockImplementation(() => {})
    const change = await openAdvanced()
    fireEvent.click(change)
    fireEvent.click(within(await findDialog()).getByRole('button', { name: enUS['core.deps_root_confirm'] }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith(enUS['core.deps_root_migrate_failed'], expect.objectContaining({ variant: 'danger' })))
    expect(mocks.invoke).not.toHaveBeenCalledWith('migrate_dependencies_root', expect.anything())
    expect(mocks.restart).not.toHaveBeenCalled()
    expect(errorLog).toHaveBeenCalled()
  })

  it('迁移失败时提示失败且不重启', async () => {
    depsMigrateError = 'DEPS_ROOT_RETIRE_RENAME: locked'
    const errorLog = vi.spyOn(console, 'error').mockImplementation(() => {})
    const change = await openAdvanced()
    fireEvent.click(change)
    fireEvent.click(within(await findDialog()).getByRole('button', { name: enUS['core.deps_root_confirm'] }))

    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith(enUS['core.deps_root_migrate_failed'], {
      variant: 'danger',
      description: depsMigrateError,
    }))
    expect(errorLog).toHaveBeenCalledWith('[ConfigCore] migrate dependencies root failed:', depsMigrateError)
    expect(mocks.restart).not.toHaveBeenCalled()
  })

  it('由安装包或包管理器管理的核心目录不可迁移', async () => {
    depsRoot = { ...depsRoot, movable: false }
    renderCore()
    fireEvent.click(await screen.findByRole('switch', { name: 'Advanced options' }))

    const change = await screen.findByRole('button', { name: enUS['core.deps_root_change'] }) as HTMLButtonElement
    expect(change.disabled).toBe(true)
    expect(screen.getByText(enUS['core.deps_root_locked'])).toBeTruthy()
  })
})

describe('面板头部控件顺序', () => {
  it('高级选项开关排在管理范围（远端切换器）之前', async () => {
    renderCore()

    const advanced = await screen.findByRole('switch', { name: 'Advanced options' })
    const scope = screen.getByTestId('dsh-config-core-target')

    expect(advanced.compareDocumentPosition(scope) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })
})
