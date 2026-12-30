import type { Config } from '../config/schema'
import type { BootstrapInstallOptions, DshVersionInstallPlan, ReleaseAvailability, RemoteInstallPlan } from './bootstrap.types'
import { Buffer } from 'node:buffer'
import { messageOf } from '../../shared/error'
import { BOOTSTRAP_LOG_PREFIX } from '../config/constants'
import { assetMatrixFor, dshNpmTarballUrls, dshZipDownloadUrls, NODE_SHASUMS256_SHA256, NODE_VERSION, nodeDownloadUrls, nodeShasumUrls, parsePlatform, PNPM_SHA256, PNPM_VERSION, pnpmDownloadUrls } from '../utils/assets'
import { remoteInstanceStopCommand, remoteSlotClaimShell } from '../utils/instance'
import { shQuote } from '../utils/shell'
import { assertSupportedDshVersion, isSupportedDshVersion, listGithubAssets, listGithubReleases, npmDistMetadata, parseGitHubRepo, parseVersionFromTag, pickReleaseTag, pkgRepoOf } from '../utils/version'
import { DSH_NPM_ENTRY, DSH_ZIP_ENTRY, PNPM_ENTRY } from './bootstrap.probe'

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

function quoteUrls(urls: string[]): string {
  return urls.map(shQuote).join(' ')
}

const INSTALL_SHELL_HELPERS: string[] = [
  'fetch_one() {',
  '  _dst="$1"; _url="$2"',
  '  if command -v curl >/dev/null 2>&1; then',
  '    log download "$_url"',
  '    if curl -fsSL --retry 3 --connect-timeout 15 -o "$_dst" "$_url" 2>"$TMP/fetch.err"; then return 0; fi',
  '    _errs="$_errs | $_url: $(head -n 1 "$TMP/fetch.err" 2>/dev/null || echo download failed)"',
  '    return 1',
  '  fi',
  '  if command -v wget >/dev/null 2>&1; then',
  '    log download "$_url"',
  '    if wget -q --tries=3 -O "$_dst" "$_url" 2>/dev/null; then return 0; fi',
  '    _errs="$_errs | $_url: wget download failed"',
  '    return 1',
  '  fi',
  '  log failed "REMOTE_INSTALL_NO_DOWNLOADER: 远端缺少 curl 或 wget，请先安装其一"',
  '  exit 9',
  '}',
  'fetch() {',
  '  _dst="$1"; shift',
  '  _errs=""',
  '  for _url in "$@"; do',
  '    if fetch_one "$_dst" "$_url"; then return 0; fi',
  '  done',
  '  log failed "所有下载源均失败:$_errs"',
  '  exit 10',
  '}',
  'fetch_verified() {',
  '  _dst="$1"; _want="$2"; _name="$3"; shift 3',
  '  _errs=""',
  '  _mismatch=0',
  '  for _url in "$@"; do',
  '    if fetch_one "$_dst" "$_url"; then',
  '      if verify "$_dst" "$_want" "$_name"; then return 0; fi',
  '      _mismatch=1',
  '      log verify "改用下一个下载源: $_url"',
  '    fi',
  '  done',
  '  if [ "$_mismatch" = 0 ]; then',
  '    log failed "所有下载源均失败:$_errs"',
  '    exit 10',
  '  fi',
  '  log failed "checksum mismatch: $_name (want sha$_algo:$_hex, got $_got)"',
  '  exit 11',
  '}',
  'verify() {',
  '  _file="$1"; _want="$2"; _name="$3"',
  '  case "$_want" in',
  '    sha256:*) _algo=256; _hex="$(printf \'%s\' "$_want" | sed \'s/^sha256://\')" ;;',
  '    sha512:*) _algo=512; _hex="$(printf \'%s\' "$_want" | sed \'s/^sha512://\')" ;;',
  '    "") log verify "警告: 未取得可信摘要，跳过校验 $_name"; return 0 ;;',
  '    *) _algo=256; _hex="$_want" ;;',
  '  esac',
  '  _got=""',
  `  if [ "\$_algo" = 256 ]; then`,
  '    if command -v sha256sum >/dev/null 2>&1; then _got="$(sha256sum "$_file" | cut -d\' \' -f1)"',
  '    elif command -v shasum >/dev/null 2>&1; then _got="$(shasum -a 256 "$_file" | cut -d\' \' -f1)"',
  '    fi',
  '  else',
  '    if command -v sha512sum >/dev/null 2>&1; then _got="$(sha512sum "$_file" | cut -d\' \' -f1)"',
  '    elif command -v shasum >/dev/null 2>&1; then _got="$(shasum -a 512 "$_file" | cut -d\' \' -f1)"',
  '    fi',
  '  fi',
  '  if [ -z "$_got" ]; then',
  // 跳过校验等于让镜像同时决定运行时和它的校验依据，这里必须失败而不是放行。
  '    log failed "REMOTE_INSTALL_NO_DIGEST_TOOL: 远端缺少可用的摘要工具（sha256sum/shasum），无法校验 $_name"',
  '    exit 14',
  '  fi',
  '  if [ "$_got" != "$_hex" ]; then',
  '    log verify "校验不通过: $_name (want sha$_algo:$_hex, got $_got)"',
  '    return 1',
  '  fi',
  `  log verify "$_name 校验通过 (sha$_algo)"`,
  '}',
  'extract_zip() {',
  '  _zip="$1"; _dir="$2"',
  '  mkdir -p "$_dir"',
  '  if command -v unzip >/dev/null 2>&1; then unzip -q -o "$_zip" -d "$_dir"',
  '  elif command -v python3 >/dev/null 2>&1; then python3 -m zipfile -e "$_zip" "$_dir"',
  '  else',
  '    log failed "REMOTE_INSTALL_NO_UNZIP: 远端缺少 unzip 或 python3，无法解压发行包"',
  '    exit 12',
  '  fi',
  '}',
  'flatten_move() {',
  '  _src="$1"; _dst="$2"',
  '  _count=0; _top=""',
  '  for _e in "$_src"/*; do',
  '    if [ -e "$_e" ]; then _count=$((_count + 1)); _top="$_e"; fi',
  '  done',
  '  rm -rf "$_dst"',
  '  if [ "$_count" -eq 1 ] && [ -d "$_top" ]; then',
  '    mkdir -p "$_dst"',
  '    for _e in "$_top"/* "$_top"/.[!.]* "$_top"/..?*; do',
  '      if [ -e "$_e" ]; then mv -f "$_e" "$_dst/"; fi',
  '    done',
  '    rmdir "$_top" 2>/dev/null || true',
  '    rmdir "$_src" 2>/dev/null || true',
  '  else',
  '    mv -f "$_src" "$_dst"',
  '  fi',
  '}',
]

export function buildInstallScript(plan: RemoteInstallPlan, options: BootstrapInstallOptions = {}): string {
  assertSupportedDshVersion(plan.dshVersion)
  assertSupportedDshVersion(plan.dsh.kind === 'pkg-zip' ? parseVersionFromTag(plan.dsh.tag) ?? '' : plan.dsh.version)
  const reinstallMarker = options.force === true ? ['REINSTALL=1'] : ['REINSTALL=']
  // 强制重装要先停掉远端实例。停与装必须同属一次远端操作：分开执行，中间那一段
  // 没有占用，别的操作（插件同步、切换核心）会插进来动同一个实例。issue #1572。
  const stopSection = options.force === true && options.profileName !== undefined && options.remotePort !== undefined
    ? [
        'log install "重新安装: 停掉远端旧实例"',
        ...remoteInstanceStopCommand(options.profileName, options.remotePort),
      ]
    : []
  const dshSection = plan.dsh.kind === 'pkg-zip'
    ? [
        `if [ -f "$ROOT/dependencies/dsh/${DSH_ZIP_ENTRY}" ] && [ -z "$REINSTALL" ]; then`,
        `  log install "dsh 已就绪"`,
        `else`,
        `  log download "dsh ${plan.dsh.tag}"`,
        `  fetch_verified "$TMP/dsh-pkg.zip" "${plan.dsh.digest ?? ''}" "${plan.dsh.zipName}" ${quoteUrls(plan.dsh.urls)}`,
        `  extract_zip "$TMP/dsh-pkg.zip" "$ROOT/dependencies/dsh.new"`,
        `  flatten_move "$ROOT/dependencies/dsh.new" "$ROOT/dependencies/dsh"`,
        `  log install "dsh 安装完成 (${plan.dsh.tag})"`,
        `fi`,
      ].join('\n')
    : [
        `install_dsh_deps() {`,
        `  for _reg in ${quoteUrls(['https://registry.npmjs.org', 'https://registry.npmmirror.com'])}; do`,
        `    if ( cd "$ROOT/dependencies/dsh" && "$ROOT/runtime/bin/node" "$ROOT/dependencies/pnpm/${PNPM_ENTRY}" install --prod --silent --registry="$_reg" >"$TMP/pnpm.log" 2>&1 ); then`,
        `      log install "dsh 依赖安装完成 (registry $_reg)"`,
        `      return 0`,
        `    fi`,
        `  done`,
        `  log failed "pnpm install 失败: $(tail -n 5 "$TMP/pnpm.log" 2>/dev/null | tr '\n' ' ')"`,
        `  return 1`,
        `}`,
        `if [ -f "$ROOT/dependencies/dsh/${DSH_NPM_ENTRY}" ] && [ -z "$REINSTALL" ]; then`,
        `  log install "dsh 已就绪"`,
        `else`,
        `  log download "dsh ${plan.dsh.packageName}@${plan.dsh.version} (npm)"`,
        `  fetch_verified "$TMP/dsh.tgz" "${plan.dsh.integrity ?? ''}" "${plan.dsh.packageName}-${plan.dsh.version}.tgz" ${quoteUrls(plan.dsh.urls)}`,
        `  rm -rf "$ROOT/dependencies/dsh.new"`,
        `  mkdir -p "$ROOT/dependencies/dsh.new"`,
        `  tar -xzf "$TMP/dsh.tgz" -C "$ROOT/dependencies/dsh.new" --strip-components=1`,
        `  flatten_move "$ROOT/dependencies/dsh.new" "$ROOT/dependencies/dsh"`,
        `  install_dsh_deps || exit 13`,
        `  log install "dsh 安装完成 (${plan.dsh.packageName}@${plan.dsh.version})"`,
        `fi`,
      ].join('\n')
  return [
    'set -eu',
    ...reinstallMarker,
    'ROOT="$HOME/.dsh-desktop"',
    // bootstrap 用按运行隔离的临时目录：退出清理不能扫到版本安装的临时目录和槽位锁，
    // 那两者可能正跑在同一台机器上。
    'TMP="$ROOT/tmp/bootstrap.$$"',
    'mkdir -p "$ROOT/dependencies"',
    // 清掉上次崩溃留下的 bootstrap 临时目录（持有者进程已经不在的）。
    'for _d in "$ROOT/tmp"/bootstrap.*; do',
    '  [ -d "$_d" ] || continue',
    '  _pid="$(basename "$_d" | sed \'s/^bootstrap\\.//\')"',
    '  kill -0 "$_pid" 2>/dev/null || rm -rf "$_d"',
    'done',
    'mkdir -p "$TMP"',
    // 占用声明的路径在拿到声明之前是空的：退出清理按它判断自己有没有占住槽位。
    'CLAIM=""',
    // 没拿到占用声明就退出时，不能删固定名字的暂存目录：那是拿到声明的那一次安装正在写的。
    'cleanup() { rm -rf "$TMP"; if [ -f "$CLAIM" ]; then rm -rf "$ROOT/runtime.new" "$ROOT/dependencies/pnpm.new" "$ROOT/dependencies/dsh.new"; fi; rm -f "$CLAIM"; }',
    'trap cleanup EXIT',
    `log() { printf '${BOOTSTRAP_LOG_PREFIX}%s %s\\n' "$1" "$2"; }`,
    ...INSTALL_SHELL_HELPERS,
    // 活动槽位的占用声明：装的就是活动槽位，与切换核心、插件同步共用这一把锁。
    ...remoteSlotClaimShell('dsh', { busyText: '远端实例正被其它操作改动（切换核心、强制重装或插件同步）' }),
    ...stopSection,
    'if [ -x "$ROOT/runtime/bin/node" ]; then',
    '  log install "node 已就绪: $("$ROOT/runtime/bin/node" --version 2>/dev/null || echo installed)"',
    'else',
    `  log download "node ${plan.node.version}"`,
    `  fetch_verified "$TMP/SHASUMS256.txt" "sha256:${plan.node.shasumSha256}" "SHASUMS256.txt" ${quoteUrls(plan.node.shasumUrls)}`,
    `  _want="$(grep " ${plan.node.filename}\$" "$TMP/SHASUMS256.txt" | head -n 1 | tr -d '\\r' | sed 's/^ *//' | cut -d' ' -f1)"`,
    `  if [ -z "\$_want" ]; then log failed "checksum missing: ${plan.node.filename}"; exit 11; fi`,
    `  fetch_verified "$TMP/node.tar.gz" "\$_want" "${plan.node.filename}" ${quoteUrls(plan.node.urls)}`,
    '  rm -rf "$ROOT/runtime.new"',
    '  mkdir -p "$ROOT/runtime.new"',
    '  tar -xzf "$TMP/node.tar.gz" -C "$ROOT/runtime.new" --strip-components=1',
    '  flatten_move "$ROOT/runtime.new" "$ROOT/runtime"',
    `  log install "node 安装完成: $("$ROOT/runtime/bin/node" --version 2>/dev/null || echo ok)"`,
    'fi',
    `if [ -f "$ROOT/dependencies/pnpm/${PNPM_ENTRY}" ]; then`,
    '  log install "pnpm 已就绪"',
    'else',
    `  log download "pnpm ${plan.pnpm.version}"`,
    `  fetch_verified "$TMP/pnpm.tgz" "sha256:${plan.pnpm.sha256}" "pnpm-${plan.pnpm.version}.tgz" ${quoteUrls(plan.pnpm.urls)}`,
    '  rm -rf "$ROOT/dependencies/pnpm.new"',
    '  mkdir -p "$ROOT/dependencies/pnpm.new"',
    '  tar -xzf "$TMP/pnpm.tgz" -C "$ROOT/dependencies/pnpm.new" --strip-components=1',
    '  flatten_move "$ROOT/dependencies/pnpm.new" "$ROOT/dependencies/pnpm"',
    `  log install "pnpm 安装完成: ${plan.pnpm.version}"`,
    'fi',
    dshSection,
    'log install "远端初始化完成"',
  ].join('\n')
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

export function buildCoreVersionInstallScript(plan: DshVersionInstallPlan, options: { slot: string, force?: boolean }): string {
  assertSupportedDshVersion(plan.version)
  if (!/^[\w.-]+$/u.test(options.slot))
    throw new Error(`REMOTE_CORE_SLOT_INVALID: 非法版本目录名 ${options.slot}`)
  const reinstallMarker = options.force === true ? ['REINSTALL=1'] : ['REINSTALL=']
  const slot = `$ROOT/dependencies/${options.slot}`
  const dshSection = plan.dsh.kind === 'pkg-zip'
    ? [
        `  log download "dsh ${plan.dsh.tag}"`,
        `  fetch_verified "$TMP/dsh-pkg.zip" "${plan.dsh.digest ?? ''}" "${plan.dsh.zipName}" ${quoteUrls(plan.dsh.urls)}`,
        '  rm -rf "$STAGE"',
        '  mkdir -p "$STAGE"',
        '  extract_zip "$TMP/dsh-pkg.zip" "$STAGE"',
      ].join('\n')
    : [
        `  log download "dsh ${plan.dsh.packageName}@${plan.dsh.version} (npm)"`,
        `  fetch_verified "$TMP/dsh.tgz" "${plan.dsh.integrity ?? ''}" "${plan.dsh.packageName}-${plan.dsh.version}.tgz" ${quoteUrls(plan.dsh.urls)}`,
        '  rm -rf "$STAGE"',
        '  mkdir -p "$STAGE"',
        '  tar -xzf "$TMP/dsh.tgz" -C "$STAGE" --strip-components=1',
      ].join('\n')
  return [
    'set -eu',
    ...reinstallMarker,
    'ROOT="$HOME/.dsh-desktop"',
    'TMP="$ROOT/tmp/ver.$$"',
    `SLOT="${slot}"`,
    // 暂存与就绪目录按运行隔离：同一槽位的旧脚本仍在远端运行时，
    // 它的退出清理不能删掉新一次安装写入的文件。
    'STAGE="$SLOT.new.$$"',
    'READY="$SLOT.ready.$$"',
    'mkdir -p "$ROOT/dependencies" "$TMP"',
    `log() { printf '${BOOTSTRAP_LOG_PREFIX}%s %s\\n' "$1" "$2"; }`,
    // 拿锁：原子发布持有者，后到的安装直接失败而不是和旧脚本互相覆盖。
    ...remoteSlotClaimShell(options.slot),
    // 退出清理只删自己的声明与暂存目录。
    'cleanup() { rm -rf "$TMP" "$STAGE" "$READY"; rm -f "$CLAIM"; }',
    // 锁到手后才挂退出清理：拿锁失败时不能把别人的锁删掉。
    'trap cleanup EXIT',
    ...INSTALL_SHELL_HELPERS,
    'if [ ! -x "$ROOT/runtime/bin/node" ]; then',
    '  log failed "REMOTE_CORE_TARGET_NOT_READY: 远端缺少 node 运行时，请先完成远端初始化"',
    '  exit 15',
    'fi',
    ...(plan.dsh.kind === 'pkg-zip'
      ? []
      : [
          `if [ ! -f "$ROOT/dependencies/pnpm/${PNPM_ENTRY}" ]; then`,
          '  log failed "REMOTE_CORE_TARGET_NOT_READY: 远端缺少 pnpm，请先完成远端初始化"',
          '  exit 15',
          'fi',
        ]),
    // 发行包自带依赖，装完即可用；只有 npm 包才需要再装依赖。
    ...(plan.dsh.kind === 'pkg-zip'
      ? []
      : [
          'install_dsh_deps() {',
          '  _dir="$1"',
          `  for _reg in ${quoteUrls(['https://registry.npmjs.org', 'https://registry.npmmirror.com'])}; do`,
          `    if ( cd "$_dir" && "$ROOT/runtime/bin/node" "$ROOT/dependencies/pnpm/${PNPM_ENTRY}" install --prod --silent --registry="$_reg" >"$TMP/pnpm.log" 2>&1 ); then`,
          '      log install "dsh 依赖安装完成 (registry $_reg)"',
          '      return 0',
          '    fi',
          '  done',
          `  log failed "pnpm install 失败: $(tail -n 5 "$TMP/pnpm.log" 2>/dev/null | tr '\n' ' ')"`,
          '  return 1',
          '}',
        ]),
    `if [ -f "$SLOT/${plan.dshEntry}" ] && [ -z "$REINSTALL" ]; then`,
    `  log install "dsh 已就绪 (${plan.tag})"`,
    'else',
    dshSection,
    ...(plan.dsh.kind === 'pkg-zip' ? [] : ['  install_dsh_deps "$STAGE" || { rm -rf "$STAGE"; exit 13; }']),
    '  rm -rf "$READY"',
    '  flatten_move "$STAGE" "$READY"',
    // 发布：把旧槽位换走，再把就绪目录 rename 上去。
    // 直接 rm 再 mv 时，新旧脚本交错会把就绪目录移进已有槽位，而不是替换它。
    '  if [ -e "$SLOT" ]; then',
    '    mv "$SLOT" "$TMP/replaced"',
    '  fi',
    '  mv "$READY" "$SLOT"',
    `  log install "dsh 安装完成 (${plan.tag})"`,
    'fi',
  ].join('\n')
}
