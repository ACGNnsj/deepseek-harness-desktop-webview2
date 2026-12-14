describe('远端 SSH 版本恢复 #1764', () => {
  it('规划升级期间断开立即关闭 SSH，迟到的下载计划不再触发停机重装', async () => {
    const { actions, session } = remote()
    const planning = Promise.withResolvers<void>()
    const resume = Promise.withResolvers<void>()
    vi.mocked(listGithubAssets).mockImplementationOnce(async () => {
      planning.resolve()
      await resume.promise
      return [{ name: 'deepseek-harness-pkg-linux.zip', url: 'https://example.invalid/dsh.zip' }]
    })
    const attempt = machine.connect(id)
    await planning.promise
    await machine.disconnect(id)
    const closed = vi.mocked(session.close).mock.calls.length
    const cursor = events.since(id).nextSeq
    resume.resolve()
    await expect(attempt).rejects.toThrow('connection cancelled by disconnect')
    expect(actions).toEqual([`package:${old}`])
    expect(closed).toBe(1)
    expect(session.close).toHaveBeenCalledOnce()
    expect(machine.status(id)).toEqual({ machineId: id, state: 'disconnected' })
    expect(events.since(id, cursor - 1).events).toEqual([])
  })

  it('升级后复核包版本时断开，迟到的成功结果不再拉起实例', async () => {
    const { actions, session } = remote()
    const verifying = Promise.withResolvers<void>()
    const resume = Promise.withResolvers<void>()
    const exec = session.exec
    session.exec = async (command, hooks) => {
      const result = await exec(command, hooks)
      if (actions.at(-1) === `package:${supported}`) {
        verifying.resolve()
        await resume.promise
      }
      return result
    }
    const attempt = machine.connect(id)
    await verifying.promise
    await machine.disconnect(id)
    resume.resolve()
    await expect(attempt).rejects.toThrow('connection cancelled by disconnect')
    expect(actions).toEqual([`package:${old}`, 'install', `package:${supported}`])
    expect(session.close).toHaveBeenCalledOnce()
    expect(machine.status(id)).toEqual({ machineId: id, state: 'disconnected' })
  })

  it.each(['Linux 6.8 x86_64', 'Linux 6.8 aarch64'])('%s 的闲置旧内核即使组件齐全也升级，验证实际进程后才建隧道', async (platform) => {
    const { actions, statuses } = remote({ platform })
    await machine.connect(id)
    expect(actions).toEqual([`package:${old}`, 'install', `package:${supported}`, 'launch', `listener:${supported}`, 'tunnel'])
    expect(statuses.some(status => status.progress?.phase === 'installing' && status.progress.log?.includes('升级'))).toBe(true)
    expect(statuses.map(status => status.progress)).toContainEqual({ phase: 'installing', item: supported, log: '::dsh download dsh 0.3.0-alpha.1\n' })
    expect(events.since(id).events.filter(event => event.stage === 'download').map(event => event.line)).toEqual(['dsh 0.3.0-alpha.1'])
    expect(machine.status(id).state).toBe('connected')
  })

  it.each([false, true])('监听实例低于最低版本时升级并重启（HTTP 401：%s）', async (authRequired) => {
    const { actions } = remote({ listening: old, authRequired })
    await machine.connect(id)
    expect(actions.filter(action => ['install', 'launch', 'tunnel'].includes(action))).toEqual(['install', 'launch', 'tunnel'])
    expect(actions).toContain(`listener:${supported}`)
  })

  it('已有受支持的实例时直接连接，不替换磁盘上的包', async () => {
    const { actions } = remote({ listening: supported })
    await machine.connect(id)
    expect(actions).toEqual([`listener:${supported}`, 'tunnel'])
  })

  it('版本格式无法确认时不覆盖受管目录', async () => {
    const { actions } = remote({ installed: 'invalid' })
    await expect(machine.connect(id)).rejects.toThrow('REMOTE_DSH_VERSION_UNSUPPORTED')
    expect(actions).toEqual(['package:invalid'])
    expect(machine.status(id).state).toBe('given-up')
  })

  it('旧包不阻塞手动重装，返回磁盘实际版本并自动恢复连接', async () => {
    const { actions } = remote({ listening: old, afterInstall: '0.3.0-rc.1' })
    await expect(machine.install(id, { force: true })).resolves.toMatchObject({ dshVersion: '0.3.0-rc.1' })
    await vi.waitFor(() => expect(machine.status(id).state).toBe('connected'))
    expect(actions[0]).toBe('install')
    expect(actions.filter(action => action === 'install')).toHaveLength(1)
    expect(actions.at(-1)).toBe('tunnel')
  })

  it('重装后包仍旧时拒绝上报成功', async () => {
    const { actions } = remote({ afterInstall: old })
    await expect(machine.install(id, { force: true })).rejects.toThrow('REMOTE_DSH_VERSION_UNSUPPORTED')
    expect(actions).toEqual(['install', `package:${old}`])
  })

  it('磁盘升级成功但启动实例仍旧时停止重试并提示重装', async () => {
    const { actions, connect } = remote({ afterLaunch: old })
    await expect(machine.connect(id)).rejects.toThrow(/REMOTE_DSH_VERSION_UNSUPPORTED.*重装 DSH/)
    expect(actions).toEqual([`package:${old}`, 'install', `package:${supported}`, 'launch', `listener:${old}`])
    expect(connect).toHaveBeenCalledOnce()
    expect(machine.status(id).state).toBe('given-up')
    expect(machine.status(id).nextRetryAt).toBeUndefined()
  })

  it('普通网络重连时升级失败，保留具体原因与恢复步骤，不再重装', async () => {
    vi.useFakeTimers()
    const { actions, connect } = remote({ installError: 'disk full' })
    connect.mockRejectedValueOnce(new Error('SSH timeout'))
    await expect(machine.connect(id)).rejects.toThrow('SSH timeout')
    expect(machine.status(id).state).toBe('reconnecting')
    await vi.advanceTimersByTimeAsync(10_000)
    expect(machine.status(id)).toMatchObject({ state: 'given-up', lastError: expect.stringMatching(/disk full.*重装 DSH/) })
    expect(actions).toEqual([`package:${old}`, 'install'])
    expect(connect).toHaveBeenCalledTimes(2)
  })

  it('旧版实例的档案不符时不自动停机，也不绕过手动重装确认', async () => {
    const { actions } = remote({ listening: old, profile: 'other' })
    await expect(machine.connect(id)).rejects.toThrow('REMOTE_INSTANCE_PROFILE_MISMATCH')
    await expect(machine.install(id, { force: true })).rejects.toThrow('REMOTE_PROFILE_MISMATCH_CONFIRM_REQUIRED')
    expect(actions).not.toContain('install')
  })

  it('自定义命令指向旧实例时提示更改命令而不是覆盖受管目录', async () => {
    const { actions } = remote({ listening: old, startCommand: 'custom-dsh web' })
    await expect(machine.connect(id)).rejects.toThrow(/REMOTE_DSH_VERSION_UNSUPPORTED.*自定义启动命令/)
    expect(machine.status(id).state).toBe('given-up')
    expect(actions).toEqual([`listener:${old}`])
  })

  it('不受支持的 Windows 远端拒绝执行 POSIX 安装脚本', async () => {
    const { actions } = remote({ platform: 'Windows_NT 10 amd64' })
    await expect(machine.connect(id)).rejects.toThrow('REMOTE_PLATFORM_UNSUPPORTED')
    expect(machine.status(id).state).toBe('given-up')
    expect(actions).not.toContain('install')
  })
})
