import { existsSync, readdirSync, readFileSync, renameSync } from 'node:fs'
import path from 'node:path'
import process from 'node:process'
import { readReleaseIdentity } from './release-identity.mjs'

const repo = process.env.GITHUB_WORKSPACE || process.cwd()
const { version, semver } = readReleaseIdentity(repo)
const configFile = semver.prerelease?.split('.')[0] === 'nightly' ? 'tauri.nightly.conf.json' : 'tauri.conf.json'
const { productName } = JSON.parse(readFileSync(path.join(repo, 'apps/desktop/src-tauri', configFile), 'utf8').replace(/^\uFEFF/, ''))
const sourcePrefix = `${productName}_${version}_`
const baseVersion = version.split('-')[0].split('+')[0]
const wixMsiPrefix = baseVersion !== version ? `${productName}_${baseVersion}_` : null
const assetPrefix = `Deepseek.Harness.Desktop_${version}_`
const directories = process.argv.slice(2).map(directory => path.resolve(repo, directory))

if (directories.length === 0)
  throw new Error('RELEASE_ASSETS_DIR: provide bundle directories')

const planned = []
const plannedTargets = new Set()
for (const directory of directories) {
  const files = readdirSync(directory, { withFileTypes: true })
    .filter(file => file.isFile() && /\.(?:exe|msi|dmg|AppImage|deb)(?:\.sig)?$/.test(file.name))
  if (files.length === 0)
    throw new Error(`RELEASE_ASSETS_EMPTY: ${directory}`)

  for (const file of files) {
    if (file.name.startsWith(assetPrefix))
      continue
    let matchedPrefix = null
    if (file.name.startsWith(sourcePrefix))
      matchedPrefix = sourcePrefix
    else if (wixMsiPrefix && /\.msi(?:\.sig)?$/.test(file.name) && file.name.startsWith(wixMsiPrefix))
      matchedPrefix = wixMsiPrefix

    if (!matchedPrefix)
      throw new Error(`RELEASE_ASSET_NAME: ${file.name}`)

    const source = path.join(directory, file.name)
    const target = path.join(directory, assetPrefix + file.name.slice(matchedPrefix.length))
    if (existsSync(target) || plannedTargets.has(target))
      throw new Error(`RELEASE_ASSET_EXISTS: ${target}`)
    plannedTargets.add(target)
    planned.push({ source, target })
  }
}

for (const { source, target } of planned) {
  console.log(`${source} -> ${target}`)
  renameSync(source, target)
}
