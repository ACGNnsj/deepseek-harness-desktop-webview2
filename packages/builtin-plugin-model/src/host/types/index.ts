import type { Context } from '@deepseek-ai/cordis'
import type { GenerateOptions, StreamChunk } from 'dsh-tauri'

export interface IndexInjectEntry {
  kind: 'global'
  name: string
  value: unknown
}

export interface IndexInjectTable {
  push: (entry: IndexInjectEntry) => void
}

export type IndexInjectListener = (table: IndexInjectTable) => void

export interface HostContext {
  webServer: Context['webServer']
  on: ((event: 'webserver/index-inject', listener: IndexInjectListener) => () => void)
    & ((event: 'llm/stream', listener: (options: GenerateOptions, next: () => AsyncIterable<StreamChunk>) => AsyncIterable<StreamChunk>) => () => void)
  effect: (callback: () => (() => void) | void, name?: string) => void
  get: (name: string) => unknown
}
