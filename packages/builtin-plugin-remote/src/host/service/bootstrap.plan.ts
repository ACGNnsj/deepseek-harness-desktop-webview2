import type { Config } from '../config/schema'
import type { DshVersionInstallPlan, ReleaseAvailability, RemoteInstallPlan } from './bootstrap.types'
import { Buffer } from 'node:buffer'
import { messageOf } from '../../shared/error'
import { assetMatrixFor, dshNpmTarballUrls, dshZipDownloadUrls, NODE_SHASUMS256_SHA256, NODE_VERSION, nodeDownloadUrls, nodeShasumUrls, parsePlatform, PNPM_SHA256, PNPM_VERSION, pnpmDownloadUrls } from '../utils/assets'
import { assertSupportedDshVersion, isSupportedDshVersion, listGithubAssets, listGithubReleases, npmDistMetadata, parseGitHubRepo, parseVersionFromTag, pickReleaseTag, pkgRepoOf } from '../utils/version'
import { DSH_NPM_ENTRY, DSH_ZIP_ENTRY } from './bootstrap.probe'

export { buildCoreVersionInstallScript, buildInstallScript } from './bootstrap.script'

/**
 * HEAD 探测发行包是否真的可下载。用来区分「release 被删」与「本机网络不通」：
 * 前者必须换候选 tag，后者只能照旧把 URL 交给远端（远端网络可能正常）。
 */
async function probeReleaseDownload(url: string, timeoutMs = 8000): Promise<ReleaseAvailability> {
  if (url === '')
    return 'unknown'
  try {
    const response = await fetch(url, { method: 'HEAD', redirect: 'follow', signal: AbortSignal.timeout(timeoutMs) })
    if (response.ok)
      return 'available'
    return response.status === 404 ? 'missing' : 'unknown'
  }
  catch {
    return 'unknown'
  }
}

function isNotFoundError(error: unknown): boolean {
  const status = (error as { status?: number } | null)?.status
  if (typeof status === 'number')
    return status === 404
  return messageOf(error).includes('HTTP 404')
}

export function normalizeNpmIntegrity(integrity: string | undefined): string | undefined {
  if (integrity === undefined)
    return undefined
  const sri = /^sha(256|512)-([A-Za-z0-9+/]+={0,2})$/u.exec(integrity)
  if (sri !== null)
    return `sha${sri[1]}:${Buffer.from(sri[2] ?? '', 'base64').toString('hex')}`
  return integrity.startsWith('sha256:') || integrity.startsWith('sha512:') ? integrity : undefined
}

export async function planRemoteInstall(
  unameOut: string,
  config: Pick<Config, 'installRepo' | 'installRef'>,
  fetchers: {
    listReleases?: (repo: string) => Promise<{ tag: string, prerelease: boolean }[]>
    listAssets?: (repo: string, tag: string) => Promise<Array<{ name: string, url: string, digest?: string }>>
    npmDist?: (packageName: string, version: string) => Promise<{ url: string, mirrorUrl: string, integrity?: string }>
    probe?: (url: string) => Promise<ReleaseAvailability>
  } = {},
): Promise<RemoteInstallPlan> {
  const { os, arch } = parsePlatform(unameOut)
  const ref = config.installRef?.trim()
  if (ref !== undefined && ref !== '')
    assertSupportedDshVersion(ref.startsWith('dsh-') ? parseVersionFromTag(ref) ?? '' : ref)
  const matrix = assetMatrixFor(os, arch)
  const repo = pkgRepoOf(config.installRepo)
  const notes: string[] = []
  const configuredRepo = config.installRepo?.trim()
  if (configuredRepo !== undefined && configuredRepo !== '' && parseGitHubRepo(configuredRepo) === undefined)
    notes.push(`installRepo "${configuredRepo}" 无法解析为 GitHub 仓库，回退官方发行仓 ${repo}`)
  const listReleases = fetchers.listReleases ?? listGithubReleases
  const listAssets = fetchers.listAssets ?? listGithubAssets
  const npmDist = fetchers.npmDist ?? npmDistMetadata
  const probe = fetchers.probe ?? probeReleaseDownload
  let metas
  try {
    metas = await listReleases(repo)
  }
  catch (error) {
    notes.push(`release 列表获取失败（${messageOf(error)}）`)
  }
  const supported = metas?.filter(meta => isSupportedDshVersion(parseVersionFromTag(meta.tag) ?? ''))
  const resolved = pickReleaseTag(supported, { ref: config.installRef })
  assertSupportedDshVersion(resolved.version)
  notes.push(...resolved.notes.map(note => `版本选择: ${note}`))
  const node = {
    urls: nodeDownloadUrls(os, arch),
    shasumUrls: nodeShasumUrls(),
    shasumSha256: NODE_SHASUMS256_SHA256,
    filename: matrix.nodeFilename,
    version: NODE_VERSION,
  }
  const pnpm = { urls: pnpmDownloadUrls(), sha256: PNPM_SHA256, version: PNPM_VERSION }
  if (matrix.dshKind === 'pkg-zip') {
    const zipName = matrix.dshZipName ?? ''
    let urls: string[] | undefined
    let digest: string | undefined
    let tag = resolved.tag
    // 候选 tag 逐个验证：上游删掉 release 后 git tag 还在，发行包已 404。
    const candidates = resolved.candidates.length > 0 ? resolved.candidates : [resolved.tag]
    const availability = new Map<string, ReleaseAvailability>()
    // 元数据不可达说明网络整体不通，继续逐个查询只会把失败路径拖长。
    let metadataUnreachable = false
    for (const candidate of candidates) {
      if (metadataUnreachable) {
        availability.set(candidate, 'unknown')
        continue
      }
      try {
        const assets = await listAssets(repo, candidate)
        const asset = assets.find(item => item.name === zipName)
        if (asset !== undefined) {
          tag = candidate
          urls = [asset.url, ...dshZipDownloadUrls(repo, candidate, zipName).slice(1)]
          digest = asset.digest
          availability.set(candidate, 'available')
          break
        }
        availability.set(candidate, 'missing')
        notes.push(`release ${candidate} 没有 ${zipName}，尝试下一个候选 tag`)
      }
      catch (error) {
        const state = isNotFoundError(error) ? 'missing' : 'unknown'
        availability.set(candidate, state)
        notes.push(`release 资产元数据获取失败（${candidate}: ${messageOf(error)}）`)
        if (state === 'unknown') {
          metadataUnreachable = true
          notes.push('release 元数据不可达，剩余候选不再逐个查询')
        }
      }
    }
    if (urls === undefined) {
      // 元数据不可用时按候选顺序探测，确认可下载才写进脚本。
      let probeUnreachable = false
      for (const candidate of candidates) {
        if (availability.get(candidate) === 'missing')
          continue
        if (probeUnreachable) {
          availability.set(candidate, 'unknown')
          continue
        }
        const candidateUrls = dshZipDownloadUrls(repo, candidate, zipName)
        const state = await probe(candidateUrls[0] ?? '')
        availability.set(candidate, state)
        if (state === 'available') {
          tag = candidate
          urls = candidateUrls
          break
        }
        if (state === 'unknown')
          probeUnreachable = true
        notes.push(`候选 release ${candidate} ${state === 'missing' ? '已确认不存在' : '可用性未知（网络不可达）'}`)
      }
      if (urls === undefined) {
        const unknown = candidates.find(candidate => availability.get(candidate) === 'unknown')
        if (unknown === undefined)
          throw new Error(`REMOTE_DSH_RELEASE_UNAVAILABLE: 候选 release 均已确认不存在（${candidates.join('、')}），无法安装 DSH 内核；请改用 installRef 指定其它版本`)
        tag = unknown
        urls = dshZipDownloadUrls(repo, tag, zipName)
        notes.push(`候选 release 可用性未知，回退 ${tag}`)
      }
    }
    if (digest === undefined)
      notes.push(`未取得 ${zipName} 的可信摘要，将跳过 SHA-256 校验；校验不了就不启用镜像`)
    const dshUrls = urls
    // 版本以实际选中的 tag 为准，避免候选跨版本时上报的版本与安装物不符。
    const dshVersion = parseVersionFromTag(tag) ?? resolved.version
    assertSupportedDshVersion(dshVersion)
    return {
      os,
      arch,
      matrix,
      repo,
      dshEntry: DSH_ZIP_ENTRY,
      dshVersion,
      node,
      // 摘要缺失时脚本会跳过 SHA-256 校验：此时只留官方源，绝不额外放大可写入口。
      dsh: { kind: 'pkg-zip', urls: digest === undefined ? dshUrls.slice(0, 1) : dshUrls, ...digest === undefined ? {} : { digest }, zipName, tag },
      pnpm,
      notes,
    }
  }
  const packageName = matrix.dshNpmPackage ?? '@deepseek-ai/dsh'
  if (resolved.version === '')
    throw new Error(`cannot resolve a DSH npm version from tag "${resolved.tag}"`)
  // 摘要缺失时脚本会跳过校验：此时只留官方 registry 的 tarball，
  // 绝不额外放大可写入口（与 pkg-zip 分支同规则）。
  const officialUrls = dshNpmTarballUrls(packageName, resolved.version).slice(0, 1)
  let urls: string[] | undefined
  let integrity: string | undefined
  try {
    const dist = await npmDist(packageName, resolved.version)
    integrity = normalizeNpmIntegrity(dist.integrity)
    urls = integrity === undefined ? officialUrls : [...new Set([dist.url, dist.mirrorUrl])]
  }
  catch (error) {
    notes.push(`npm 元数据获取失败（${messageOf(error)}），回退确定性 URL`)
  }
  if (integrity === undefined)
    notes.push(`未取得 ${packageName}@${resolved.version} 的可校验完整性摘要，仅使用官方下载源并跳过校验`)
  return {
    os,
    arch,
    matrix,
    repo,
    dshEntry: DSH_NPM_ENTRY,
    dshVersion: resolved.version,
    node,
    dsh: { kind: 'npm-tgz', urls: urls ?? officialUrls, ...integrity === undefined ? {} : { integrity }, packageName, version: resolved.version },
    pnpm,
    notes,
  }
}

export async function planRemoteVersionInstall(
  unameOut: string,
  config: Pick<Config, 'installRepo'>,
  tag: string,
  fetchers: {
    listAssets?: (repo: string, tag: string) => Promise<Array<{ name: string, url: string, digest?: string }>>
    npmDist?: (packageName: string, version: string) => Promise<{ url: string, mirrorUrl: string, integrity?: string }>
    probe?: (url: string) => Promise<ReleaseAvailability>
  } = {},
): Promise<DshVersionInstallPlan> {
  const { os, arch } = parsePlatform(unameOut)
  const matrix = assetMatrixFor(os, arch)
  const repo = pkgRepoOf(config.installRepo)
  const listAssets = fetchers.listAssets ?? listGithubAssets
  const npmDist = fetchers.npmDist ?? npmDistMetadata
  const probe = fetchers.probe ?? probeReleaseDownload
  const notes: string[] = []
  const version = parseVersionFromTag(tag) ?? ''
  if (version === '')
    throw new Error(`REMOTE_CORE_TAG_INVALID: 无法从版本标识 ${tag} 解析版本号`)
  assertSupportedDshVersion(version)
  if (matrix.dshKind === 'pkg-zip') {
    const zipName = matrix.dshZipName ?? ''
    let urls: string[] | undefined
    let digest: string | undefined
    try {
      const assets = await listAssets(repo, tag)
      const asset = assets.find(item => item.name === zipName)
      if (asset !== undefined) {
        urls = [asset.url, ...dshZipDownloadUrls(repo, tag, zipName).slice(1)]
        digest = asset.digest
      }
      else {
        notes.push(`release ${tag} 没有 ${zipName}`)
      }
    }
    catch (error) {
      notes.push(`release 资产元数据获取失败（${tag}: ${messageOf(error)}）`)
    }
    if (urls === undefined) {
      const candidateUrls = dshZipDownloadUrls(repo, tag, zipName)
      const state = await probe(candidateUrls[0] ?? '')
      if (state === 'missing')
        throw new Error(`REMOTE_DSH_RELEASE_UNAVAILABLE: release ${tag} 没有 ${zipName}，无法安装该版本`)
      urls = candidateUrls
      notes.push(`release ${tag} 可用性未知（${state}），继续尝试下载`)
    }
    if (digest === undefined)
      notes.push(`未取得 ${zipName} 的可信摘要，仅使用官方下载源并跳过 SHA-256 校验`)
    const downloadUrls = digest === undefined ? urls.slice(0, 1) : urls
    return {
      os,
      arch,
      repo,
      tag,
      version,
      dshEntry: DSH_ZIP_ENTRY,
      dsh: { kind: 'pkg-zip', urls: downloadUrls, ...digest === undefined ? {} : { digest }, zipName, tag },
      notes,
    }
  }
  const packageName = matrix.dshNpmPackage ?? '@deepseek-ai/dsh'
  // 摘要缺失时脚本会跳过校验：此时只留官方 registry 的 tarball，
  // 否则镜像文件会绕过校验直接被解包安装（与 pkg-zip 分支同规则）。
  const officialUrls = dshNpmTarballUrls(packageName, version).slice(0, 1)
  let urls: string[] | undefined
  let integrity: string | undefined
  try {
    const dist = await npmDist(packageName, version)
    integrity = normalizeNpmIntegrity(dist.integrity)
    urls = integrity === undefined ? officialUrls : [...new Set([dist.url, dist.mirrorUrl])]
  }
  catch (error) {
    notes.push(`npm 元数据获取失败（${packageName}@${version}: ${messageOf(error)}）`)
  }
  if (urls === undefined)
    urls = officialUrls
  if (integrity === undefined)
    notes.push(`未取得 ${packageName}@${version} 的可校验完整性摘要，仅使用官方下载源并跳过校验`)
  return {
    os,
    arch,
    repo,
    tag,
    version,
    dshEntry: DSH_NPM_ENTRY,
    dsh: { kind: 'npm-tgz', urls, ...integrity === undefined ? {} : { integrity }, packageName, version },
    notes,
  }
}
