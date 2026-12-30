import { readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

export function stripSemverSuffix(rawVersion) {
  if (typeof rawVersion !== 'string' || !rawVersion.trim())
    throw new Error('MSI_VERSION_EMPTY: tauri.conf.json version is missing')
  return rawVersion.trim().replace(/[-+].*$/, '')
}

export function writeMsiVersionOverride(repoRoot = process.cwd()) {
  const confPath = path.join(repoRoot, 'apps/desktop/src-tauri/tauri.conf.json')
  const outPath = path.join(repoRoot, 'apps/desktop/release-msi-version.tmp.json')
  const { version } = JSON.parse(readFileSync(confPath, 'utf8'))
  const cleanVer = stripSemverSuffix(version)
  writeFileSync(
    outPath,
    JSON.stringify({ bundle: { windows: { wix: { version: cleanVer } } } }),
  )
  return { cleanVer, outPath }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { cleanVer } = writeMsiVersionOverride(process.env.GITHUB_WORKSPACE || process.cwd())
  console.log('MSI version override ->', cleanVer)
}
