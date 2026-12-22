import type { UnlistenFn } from '@tauri-apps/api/event'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { useEffect, useState } from 'react'

/** 与 Rust `desktop/window.rs` 的 `REMOTE_SHELL_STATE_EVENT` 保持一致。 */
const REMOTE_SHELL_STATE_EVENT = 'remote-shell-state-changed'

type RemoteShellState = { machineId: string } | null

export function useRemoteShellMachine(): string | null | undefined {
  const [machineId, setMachineId] = useState<string | null | undefined>(undefined)
  useEffect(() => {
    let alive = true
    let pushed = false
    let stop: UnlistenFn | undefined
    const apply = (state: RemoteShellState): void => {
      if (alive)
        setMachineId(state?.machineId ?? null)
    }
    void (async () => {
      try {
        // 先完成事件订阅再拉初值：订阅建立期间发生的变更不会漏，初值也不会覆盖更新的推送。
        const unlisten = await listen<RemoteShellState>(REMOTE_SHELL_STATE_EVENT, (event) => {
          pushed = true
          apply(event.payload)
        })
        if (!alive) {
          unlisten()
          return
        }
        stop = unlisten
      }
      catch {
        // 事件订阅不可用时仍拉一次初值，保持只读语义。
      }
      try {
        const state = await invoke<RemoteShellState>('get_remote_shell_state')
        if (!pushed)
          apply(state)
      }
      catch {
        if (!pushed)
          apply(null)
      }
    })()
    return () => {
      alive = false
      stop?.()
    }
  }, [])
  return machineId
}
