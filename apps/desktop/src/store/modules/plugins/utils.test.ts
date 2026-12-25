import type { DshPlugin } from '@/types'
import { describe, expect, it } from 'vitest'
import { IpcCommandError } from '@/ipc'
import { enrichInstalled, parseUpdateHold } from './utils'

describe('plugin store mapping', () => {
  it('keeps the backend camelCase repoUrl field', () => {
    const raw: DshPlugin = {
      id: 'dsh-demo',
      path: 'C:\\Users\\me\\.dsh\\profiles\\desktop\\node_modules\\dsh-demo',
      name: 'dsh-demo',
      version: '1.0.0',
      description: '',
      repoUrl: 'https://github.com/acme/dsh-demo',
      bundled: false,
      disabled: false,
      recommended: false,
      fix: false,
      internal: false,
      hasSnapshot: false,
      updateAvailable: false,
    }
    expect(enrichInstalled([raw])[0]?.repoUrl).toBe('https://github.com/acme/dsh-demo')
    expect(enrichInstalled([raw])[0]?.path).toBe(raw.path)
  })
})

describe('structured blocked refusals', () => {
  it('reads update-hold payload from a multi-code IpcCommandError detail map', () => {
    const err = new IpcCommandError(
      'PLUGIN_UPDATE_NO_CHANGE',
      'PLUGIN_UPDATE_NO_CHANGE: [{"name":"a","latest":"1.2.3","retryable":true}]\nPLUGIN_UPDATE_FAILED: [{"name":"b","message":"NETWORK_ERROR: offline"}]',
      {
        PLUGIN_UPDATE_NO_CHANGE: [{ name: 'a', latest: '1.2.3', retryable: true }],
        PLUGIN_UPDATE_FAILED: [{ name: 'b', message: 'NETWORK_ERROR: offline' }],
      },
    )
    expect(parseUpdateHold(err)).toEqual({
      kind: 'update-hold',
      versions: [{ name: 'a', version: '1.2.3' }],
      retryable: true,
      retryableNames: ['a'],
      heldNames: [],
    })
  })

  it('falls back to the raw message when a multi-code detail map omits the requested key', () => {
    const err = new IpcCommandError(
      'PLUGIN_UPDATE_NO_CHANGE',
      'PLUGIN_UPDATE_NO_CHANGE: [{"name":"a","latest":"1.2.3","retryable":true}]\nPLUGIN_UPDATE_FAILED: [{"name":"b","message":"offline"}]',
      { PLUGIN_UPDATE_FAILED: [{ name: 'b', message: 'offline' }] },
    )
    expect(parseUpdateHold(err)?.kind).toBe('update-hold')
  })
})
