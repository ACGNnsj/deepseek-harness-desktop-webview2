import type { ReadinessProbeResult } from './readiness'
import { expect, it } from 'vitest'
import { pollReadiness } from './readiness'

const NOT_READY: ReadinessProbeResult = {
  healthy: false,
  notOwned: false,
  notListening: true,
  phase: 'process-boot',
  reason: 'HARNESS_NOT_READY: waiting for this Harness process launch URL',
}

function probeWithProgress(progress: number): ReadinessProbeResult {
  return { ...NOT_READY, progress }
}

it('keeps waiting while the Harness keeps producing output even though the probe reason never changes', async () => {
  let clock = 0
  let progress = 0
  const result = await pollReadiness({
    probe: async () => probeWithProgress(progress++),
    intervalMs: 1000,
    inactivityTimeoutMs: 5000,
    absoluteTimeoutMs: 60000,
    now: () => clock,
    wait: async (ms) => {
      clock += ms
    },
  })

  expect(result.timeout).toBe('absolute')
  expect(clock).toBeGreaterThan(5000)
})

it('reports inactivity when the Harness stops producing output', async () => {
  let clock = 0
  const result = await pollReadiness({
    probe: async () => probeWithProgress(7),
    intervalMs: 1000,
    inactivityTimeoutMs: 5000,
    absoluteTimeoutMs: 60000,
    now: () => clock,
    wait: async (ms) => {
      clock += ms
    },
  })

  expect(result.timeout).toBe('inactivity')
  expect(clock).toBe(5000)
})

it('does not treat a failed progress read as activity', async () => {
  let clock = 0
  let call = 0
  const result = await pollReadiness({
    probe: async () => {
      call += 1
      return { ...NOT_READY, progress: call === 2 ? undefined : 5 }
    },
    intervalMs: 1000,
    inactivityTimeoutMs: 5000,
    absoluteTimeoutMs: 60000,
    now: () => clock,
    wait: async (ms) => {
      clock += ms
    },
  })

  expect(result.timeout).toBe('inactivity')
  expect(clock).toBe(5000)
})

it('treats a changing probe reason as activity without any output progress', async () => {
  let clock = 0
  let call = 0
  const result = await pollReadiness({
    probe: async () => {
      call += 1
      return { ...NOT_READY, reason: `phase ${call}` }
    },
    intervalMs: 1000,
    inactivityTimeoutMs: 5000,
    absoluteTimeoutMs: 60000,
    now: () => clock,
    wait: async (ms) => {
      clock += ms
    },
  })

  expect(result.timeout).toBe('absolute')
})
