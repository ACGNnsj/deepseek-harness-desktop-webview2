import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (path: string): string => readFileSync(resolve(process.cwd(), path), 'utf8')

const zoom = read('apps/desktop/src-tauri/src/desktop/zoom.rs')
const builder = read('apps/desktop/src-tauri/src/desktop/builder/mod.rs')

describe('desktop zoom replay', () => {
  it('exposes a replay hook that reapplies the stored factor', () => {
    expect(zoom).toContain('pub fn replay_zoom_on_page_load')
    expect(zoom).toMatch(/replay_zoom_on_page_load[\s\S]*apply_zoom_on_load/)
  })

  it('replays on every finished page load in both window builders', () => {
    const calls = builder.match(/replay_zoom_on_page_load/g) ?? []
    expect(calls).toHaveLength(2)
    expect(builder.match(/PageLoadEvent::Finished/g)?.length).toBe(2)
  })

  it('keeps the build-time zoom write so the first frame is already scaled', () => {
    expect(builder.match(/apply_zoom_on_load/g)?.length).toBe(2)
  })
})
