import { describe, expect, it } from 'vitest'
import { clearBootDiagnostics } from './boot-commit'

describe('clearBootDiagnostics', () => {
  it('resets all startup diagnostic fields to clean defaults', () => {
    const state = {
      errorMsg: 'boom',
      errorLogs: ['line 1', 'line 2'],
      pluginConflictHint: 'conflict',
      inotifyLimitHint: 'inotify',
      patchLayerHint: 'patch',
      heapOomHint: 'oom',
    }

    clearBootDiagnostics(state)

    expect(state).toEqual({
      errorMsg: '',
      errorLogs: [],
      pluginConflictHint: '',
      inotifyLimitHint: '',
      patchLayerHint: '',
      heapOomHint: '',
    })
  })
})
