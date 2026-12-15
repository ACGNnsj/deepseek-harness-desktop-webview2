
describe('plugin data source', () => {
  it('hides with advanced options, saves the trimmed registry, and refuses non-http values', async () => {
    render(<ConfigPlugin />)
    expect(screen.queryByRole('textbox', { name: 'plugins.registry' })).toBeNull()

    showAdvanced()
    const input = screen.getByRole('textbox', { name: 'plugins.registry' })
    fireEvent.change(input, { target: { value: 'ftp://npm.corp.example/' } })
    fireEvent.click(screen.getByRole('button', { name: 'buttons.save' }))
    await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('plugins.registry_invalid', { variant: 'danger' }))
    expect(settingUpdate).not.toHaveBeenCalled()

    fireEvent.change(input, { target: { value: ' https://npm.corp.example ' } })
    fireEvent.click(screen.getByRole('button', { name: 'buttons.save' }))
    await waitFor(() => expect(settingUpdate).toHaveBeenCalledWith({ pluginRegistry: 'https://npm.corp.example' }))
    expect(mocks.toast).toHaveBeenCalledWith('plugins.registry_saved')
  })
})

describe('plugin title link fallback', () => {
  function renderManaged(overrides: Partial<Plugin> = {}) {
    manager.installed = [plugin({ internal: false, ...overrides })]
    render(<ConfigPlugin />)
    return screen.getByRole('button', { name: overrides.name ?? 'DSH Tauri Archive' })
  }

  it('opens the repository URL when repoUrl is a valid http(s) link', async () => {
    const title = renderManaged({ repoUrl: 'https://github.com/acme/dsh-demo' })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith('open_external_url', {
      url: 'https://github.com/acme/dsh-demo',
    })
    expect(mocks.toast).not.toHaveBeenCalled()
  })

  it('normalizes uppercase http protocol before handing the URL to the backend', async () => {
    const title = renderManaged({ repoUrl: 'HTTPS://github.com/acme/dsh-demo' })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith('open_external_url', {
      url: 'https://github.com/acme/dsh-demo',
    })
    expect(mocks.toast).not.toHaveBeenCalled()
  })

  it('ignores non-http repository URLs and falls back to the npm package page', async () => {
    const title = renderManaged({ repoUrl: 'ftp://example.com/plugin' })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith('open_external_url', {
      url: 'https://www.npmjs.com/package/dsh-tauri-archive',
    })
    expect(mocks.toast).not.toHaveBeenCalled()
  })

  it('keeps scoped npm package names on the package page fallback', async () => {
    const title = renderManaged({ id: '@anionex/dsh-turn-rewind', name: 'Rewind', repoUrl: '' })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith('open_external_url', {
      url: 'https://www.npmjs.com/package/@anionex/dsh-turn-rewind',
    })
    expect(mocks.toast).not.toHaveBeenCalled()
  })

  it('opens the local plugin directory when no external URL target exists', async () => {
    const title = renderManaged({
      id: 'github:acme/dsh-demo',
      repoUrl: '',
      path: 'D:/dsh/profiles/desktop/node_modules/dsh-local',
    })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith('open_dir', {
      path: 'D:/dsh/profiles/desktop/node_modules/dsh-local',
    })
    expect(mocks.toast).not.toHaveBeenCalled()
  })

  it('opens the local plugin directory when the external URL fails to open', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    mocks.invoke.mockImplementation(async (command: string) => {
      if (command === 'open_external_url')
        throw new Error('EXTERNAL_URL_FAILED')
      if (command === 'open_dir')
        return null
      throw new Error(`Unexpected command: ${command}`)
    })
    const title = renderManaged({
      repoUrl: 'https://github.com/acme/dsh-demo',
      path: 'D:/dsh/profiles/desktop/node_modules/dsh-tauri-archive',
    })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke.mock.calls).toEqual([
      ['open_external_url', { url: 'https://github.com/acme/dsh-demo' }],
      ['open_dir', { path: 'D:/dsh/profiles/desktop/node_modules/dsh-tauri-archive' }],
    ])
    expect(mocks.toast).not.toHaveBeenCalled()
  })

  it('reports failure when neither external nor local target exists', async () => {
    const title = renderManaged({ id: 'github:acme/dsh-demo', repoUrl: '', path: '' })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke).not.toHaveBeenCalled()
    expect(mocks.toast).toHaveBeenCalledExactlyOnceWith('messages.open_link_failed', { variant: 'danger' })
  })

  it('reports failure when every open target fails', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    mocks.invoke.mockRejectedValue(new Error('OPEN_FAILED'))
    const title = renderManaged({
      repoUrl: 'https://github.com/acme/dsh-demo',
      path: 'D:/dsh/profiles/desktop/node_modules/dsh-tauri-archive',
    })
    await act(async () => fireEvent.click(title))
    expect(mocks.invoke.mock.calls).toEqual([
      ['open_external_url', { url: 'https://github.com/acme/dsh-demo' }],
      ['open_dir', { path: 'D:/dsh/profiles/desktop/node_modules/dsh-tauri-archive' }],
    ])
    expect(mocks.toast).toHaveBeenCalledExactlyOnceWith('messages.open_link_failed', { variant: 'danger' })
  })
})
