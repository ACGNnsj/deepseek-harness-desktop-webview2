import { afterEach, describe, expect, it, vi } from 'vitest'
import { tasks } from './tasks'

afterEach(() => {
  vi.useRealTimers()
})

describe('tasks terminal retention', () => {
  it('在途任务超过保留期后仍可通过 since 补拉事件', () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-01-01T00:00:00.000Z'))
    const accepted = tasks.create('installVersion', 'target-running')
    const taskId = accepted.taskId!
    tasks.append(taskId, 'install', 'working')

    vi.setSystemTime(new Date('2026-01-01T00:02:00.000Z'))
    const page = tasks.since(taskId)
    expect(page.events.some(event => event.stage === 'install')).toBe(true)
  })

  it('终态任务保留期内可补拉，超过保留期后由 since 回收', () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-01-01T00:00:00.000Z'))
    const accepted = tasks.create('installVersion', 'target-terminal')
    const taskId = accepted.taskId!
    tasks.append(taskId, 'install', 'done', { terminal: 'success' })

    vi.setSystemTime(new Date('2026-01-01T00:00:30.000Z'))
    expect(tasks.since(taskId).events.some(event => event.terminal === 'success')).toBe(true)

    vi.setSystemTime(new Date('2026-01-01T00:02:00.000Z'))
    expect(tasks.since(taskId)).toEqual({ events: [], nextSeq: 1 })
  })
})
