import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { afterAll, expect, it } from 'vitest'
import { stripSemverSuffix, writeMsiVersionOverride } from './prepare-msi-version.mjs'

const root = mkdtempSync(path.join(tmpdir(), 'prepare-msi-version-'))
afterAll(() => rmSync(root, { recursive: true, force: true }))

it('strips prerelease and build metadata for WiX MSI version', () => {
  expect(stripSemverSuffix('0.37.7')).toBe('0.37.7')
  expect(stripSemverSuffix('0.0.0-nightly.test')).toBe('0.0.0')
  expect(stripSemverSuffix('0.38.0-rc.1+build.42')).toBe('0.38.0')
  expect(() => stripSemverSuffix('')).toThrow('MSI_VERSION_EMPTY')
})

it('writes release-msi-version.tmp.json from tauri.conf.json', () => {
  const repoDir = mkdtempSync(path.join(root, 'repo-'))
  const confDir = path.join(repoDir, 'apps/desktop/src-tauri')
  mkdirSync(confDir, { recursive: true })
  writeFileSync(path.join(confDir, 'tauri.conf.json'), JSON.stringify({ version: '0.37.8-beta.1' }))

  const { cleanVer, outPath } = writeMsiVersionOverride(repoDir)
  expect(cleanVer).toBe('0.37.8')
  expect(JSON.parse(readFileSync(outPath, 'utf8'))).toEqual({
    bundle: { windows: { wix: { version: '0.37.8' } } },
  })
})
