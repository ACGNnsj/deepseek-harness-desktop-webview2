import type { JsonValue } from '@/ipc/generated'
import { commands, unwrapIpc } from '@/ipc'

export interface FetchOptions {
  baseURL?: string
  method?: string
  params?: object
  body?: unknown
}

export function ofetch<T>(path: string, options: FetchOptions = {}): Promise<T> {
  return unwrapIpc(commands.remote(
    `${(options.method ?? 'get').toUpperCase()} ${options.baseURL ?? ''}${path}`,
    (options.params ?? options.body ?? null) as JsonValue | null,
  )) as Promise<T>
}
