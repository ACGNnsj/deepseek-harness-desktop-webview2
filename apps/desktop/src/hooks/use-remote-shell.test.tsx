// @vitest-environment jsdom
import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useRemoteShellMachine } from './use-remote-shell'

type RemoteShellState = { machineId: string } | null
type ShellStateListener = (event: { payload: RemoteShellState }) => void

const { invoke, listen, unlisten } = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn(),
  unlisten: vi.fn(),
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke }))
vi.mock('@tauri-apps/api/event', () => ({ listen }))

let pushed: ShellStateListener | undefined

describe('useRemoteShellMachine', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    pushed = undefined
    invoke.mockReset().mockResolvedValue({ machineId: 'm1' })
    unlisten.mockReset()
    listen.mockReset().mockImplementation((_event: string, listener: ShellStateListener) => {
      pushed = listener
      return Promise.resolve(unlisten)
    })
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it('挂载时拉一次初值并订阅推送，卸载后退订且不再轮询', async () => {
    const { result, unmount } = renderHook(() => useRemoteShellMachine())
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(result.current).toBe('m1')
    expect(invoke).toHaveBeenCalledTimes(1)
    expect(invoke).toHaveBeenCalledWith('get_remote_shell_state')
    expect(listen).toHaveBeenCalledTimes(1)
    expect(listen).toHaveBeenCalledWith('remote-shell-state-changed', expect.any(Function))

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000)
    })
    expect(invoke).toHaveBeenCalledTimes(1)

    act(() => {
      pushed?.({ payload: { machineId: 'm2' } })
    })
    expect(result.current).toBe('m2')
    act(() => {
      pushed?.({ payload: null })
    })
    expect(result.current).toBeNull()

    unmount()
    expect(unlisten).toHaveBeenCalledTimes(1)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000)
    })
    expect(invoke).toHaveBeenCalledTimes(1)
  })

  it('初值请求在途时收到推送，以推送为准不被旧快照覆盖', async () => {
    let resolveInvoke: ((state: RemoteShellState) => void) | undefined
    invoke.mockReset().mockImplementation(() => new Promise((resolve) => {
      resolveInvoke = resolve
    }))
    const { result } = renderHook(() => useRemoteShellMachine())
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(listen).toHaveBeenCalledTimes(1)
    expect(invoke).toHaveBeenCalledTimes(1)

    act(() => {
      pushed?.({ payload: { machineId: 'pushed' } })
    })
    expect(result.current).toBe('pushed')
    await act(async () => {
      resolveInvoke?.({ machineId: 'stale' })
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(result.current).toBe('pushed')
  })

  it('事件订阅不可用时仍拉取初值，读取失败按本地窗口处理', async () => {
    listen.mockRejectedValueOnce(new Error('event api unavailable'))
    const first = renderHook(() => useRemoteShellMachine())
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(first.result.current).toBe('m1')
    first.unmount()

    listen.mockRejectedValueOnce(new Error('event api unavailable'))
    invoke.mockRejectedValueOnce(new Error('boom'))
    const second = renderHook(() => useRemoteShellMachine())
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(second.result.current).toBeNull()
  })
})
