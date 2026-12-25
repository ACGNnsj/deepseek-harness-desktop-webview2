import { describe, expect, it, vi } from 'vitest'

import { IpcCommandError, unwrapIpc } from '../apps/desktop/src/ipc'

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

describe('structured IPC errors', () => {
  it('wraps IpcError objects into IpcCommandError with code and detail', async () => {
    const raw = {
      code: 'PLUGIN_UPDATE_NO_CHANGE',
      message: 'PLUGIN_UPDATE_NO_CHANGE: [{"name":"dsh-a"}]',
      detail: [{ name: 'dsh-a' }],
    }
    await expect(unwrapIpc(Promise.resolve({ status: 'error', error: raw })))
      .rejects
      .toSatisfy((err: unknown) => {
        expect(err).toBeInstanceOf(IpcCommandError)
        const typed = err as IpcCommandError
        expect(typed.code).toBe('PLUGIN_UPDATE_NO_CHANGE')
        expect(typed.detail).toEqual([{ name: 'dsh-a' }])
        expect(typed.message).toBe(raw.message)
        expect(String(typed)).toBe(raw.message)
        return true
      })
  })

  it('throws plain string errors unchanged for non-structured commands', async () => {
    await expect(unwrapIpc(Promise.resolve({ status: 'error', error: 'RAW_FAILURE: boom' })))
      .rejects
      .toBe('RAW_FAILURE: boom')
  })
})
