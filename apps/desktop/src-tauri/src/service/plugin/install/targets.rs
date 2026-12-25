use super::*;

/// Desktop carrier 启动参数：所有 `dsh plugin --profile ...` 调用都必须经过它，
/// 由 carrier 以 `runCli({ manageDesktopProfile: true })` 进入 CLI。目录型核心
/// 没有 asar 桥接需求，但同样不能直接执行 bin.js，否则上游 CLI 会拒绝管理
/// Electron 持有的 `desktop` profile。
pub(super) fn plugin_cli_carrier_args(
    caches: &RuntimeCaches,
    native_bridge: Option<&Path>,
    node: &Path,
) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(bridge) = native_bridge {
        args.extend([
            OsString::from("--require"),
            bridge.as_os_str().to_os_string(),
        ]);
    }
    args.extend(crate::service::profile::carrier_node_args(false));
    args.extend(
        env::system_ca_args(caches, node)
            .iter()
            .copied()
            .map(OsString::from),
    );
    args
}

/// 组装 Desktop 内部 CLI 的启动前缀：asar 核心额外加载原生桥接，目录核心也必须
/// 使用 carrier，不能绕过上游的 Desktop profile 归属保护。
pub(super) fn plugin_cli_prefix(
    app_handle: &AppHandle,
    dsh_bin: &Path,
    node: &Path,
) -> Result<Vec<OsString>, String> {
    let native_bridge = config::asar_ancestor(dsh_bin)
        .is_some()
        .then(|| core::prepare_native_bridge(&cli::get_bin_dir(app_handle)))
        .transpose()?;
    Ok(plugin_cli_carrier_args(&ensure_services(app_handle).caches, native_bridge.as_deref(), node))
}

use pnpm::ensure_pnpm;

use single::single_plugin_args;

pub(crate) use spec::local_spec_from_path;

use spec::{bundled_dir_of, normalize_git_spec, preset_spec_for_install};

/// 允许构建重试的上限。每次重试解决 pnpm 报出的一个允许键（git depPath 或
/// 传递构建包名），多个 git 插件 / 多个原生依赖各占一次，上限封顶防死循环。
pub(super) const MAX_ALLOW_LIST_RETRIES: usize = 8;

/// 瞬时文件系统错误的重试上限。Windows 下 `dsh plugin add` 重建内置插件的
/// 链接（junction / reparse point）后立即回读其 `package.json` 会随机失败：
/// libuv 报 `UV_UNKNOWN`（退出码 -4094，输出含 `[UNKNOWN] unknown error, open ...`），
/// 一次随机失败就让整个安装放弃——`link:` 依赖没有写入 profile `package.json`，
/// 下次启动又判定 `dep_ok=false` 而重装，形成不可恢复的启动死循环（issue #264）。
/// 该失败是「刚重建的 reparse point 落定 / 实时杀软扫刚写入路径」的瞬时态，重跑
/// 同一 `dsh plugin add` 即可越过。首启期间杀软可能持续占用新文件，短暂的固定重试
/// 窗口不足以覆盖扫描时间，因此使用指数退避扩大到约两分钟的恢复窗口。
pub(super) const TRANSIENT_FS_RETRIES: usize = 8;

/// 瞬时文件系统错误的首次重试延迟；后续延迟按指数增长，最多 64 秒。
pub(super) const TRANSIENT_FS_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) async fn resolve_targets(
    app_handle: &AppHandle,
    targets: &[InstallTarget],
    runtime: Option<&str>,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<Vec<InstallTarget>, String> {
    ensure_not_cancelled(cancel)?;
    if !targets
        .iter()
        .any(|target| spec::is_bare_package_spec(&target.spec))
    {
        return Ok(targets.to_vec());
    }
    let Some(runtime) = runtime else {
        log::warn!(
            "active dsh version unavailable; installing bare plugin specs without compatibility resolution"
        );
        return Ok(targets.to_vec());
    };
    let results = futures_util::future::join_all(
        targets
            .iter()
            .map(|target| resolve_target(app_handle, target, runtime, cancel)),
    )
    .await;
    results.into_iter().collect()
}

pub(super) async fn resolve_target(
    app_handle: &AppHandle,
    target: &InstallTarget,
    runtime: &str,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<InstallTarget, String> {
    if !spec::is_bare_package_spec(&target.spec) {
        return Ok(target.clone());
    }
    let registry = with_cancel(packument(app_handle, &target.spec), cancel).await?;
    ensure_not_cancelled(cancel)?;
    if registry.is_none() {
        log::warn!(
            "failed to fetch registry metadata for {}; leaving bare spec to dsh",
            target.spec
        );
    }
    let resolved = spec::resolve_bare_spec(&target.spec, Some(runtime), registry.as_ref())?;
    if resolved != target.spec {
        log::info!(
            "Resolved plugin {} to compatible version {resolved}",
            target.id
        );
    }
    Ok(InstallTarget {
        spec: resolved,
        ..target.clone()
    })
}

pub(super) async fn resolve_install_targets(
    app_handle: &AppHandle,
    requested: &[InstallTarget],
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<(Vec<InstallTarget>, PathBuf, PathBuf), String> {
    const MAX_CORE_RESOLVE_ATTEMPTS: usize = 3;
    for attempt in 1..=MAX_CORE_RESOLVE_ATTEMPTS {
        ensure_not_cancelled(cancel)?;
        let runtime = core::active_version(app_handle);
        let dsh_bin = core::active_dsh_binary(app_handle);
        let cwd = core::active_core_dir(app_handle);
        let resolved = resolve_targets(app_handle, requested, runtime.as_deref(), cancel).await;
        if let Err(error) = &resolved
            && error.starts_with("PLUGIN_OPERATION_CANCELLED:")
        {
            return Err(error.clone());
        }
        ensure_not_cancelled(cancel)?;
        let current_bin = core::active_dsh_binary(app_handle);
        let current_cwd = core::active_core_dir(app_handle);
        if core::active_version(app_handle) == runtime
            && current_bin == dsh_bin
            && current_cwd == cwd
        {
            return resolved.map(|targets| (targets, current_bin, current_cwd));
        }
        log::warn!(
            "active dsh core changed while resolving plugin versions (attempt {attempt}/{MAX_CORE_RESOLVE_ATTEMPTS}); re-resolving"
        );
    }
    Err(
        "CORE_CHANGED_DURING_PLUGIN_INSTALL: active dsh core changed while resolving plugin versions"
            .to_string(),
    )
}

/// 预设 id → 安装目标：解析捆绑目录与清单 spec，规范化为 `git+https://`。
///
/// 内置插件改为从随包分发的捆绑目录安装（`link:` 本地联接依赖，见
/// preset::bundled_dep_spec；不用 `file:`——pnpm 对盘符冒号的绝对路径会当相对
/// 路径解析），其余沿用清单声明的 spec；随后统一把 `github:user/repo` 规范为显式
/// `git+https://...`，绕开 pnpm 对 GitHub 简写「HTTPS 探测失败即回退 SSH」的已知
/// 缺陷（pnpm issue #3948 / #7243 / #13276）：公开仓库一旦落进 git+ssh，在没有
/// SSH 配置的桌面机上必然 `Host key verification failed` / `Permission denied
/// (publickey)`。
pub(super) fn preset_targets(app_handle: &AppHandle, ids: &[String]) -> Result<Vec<InstallTarget>, String> {
    if ids.is_empty() {
        return Err("PREINSTALL_EMPTY: no plugins selected".to_string());
    }

    // 单次读取预设并构建查找表，提升算法效率至 O(N)
    let presets = load_presets(app_handle);
    let preset_map: HashMap<&str, &PreinstallPluginInfo> =
        presets.iter().map(|p| (p.id.as_str(), p)).collect();
    let core_version = crate::service::core::active_version(app_handle);

    let mut targets = Vec::with_capacity(ids.len());
    for id in ids {
        let preset = preset_map
            .get(id.as_str())
            .ok_or_else(|| format!("PREINSTALL_INVALID_ID: {id}"))?;
        let raw = normalize_git_spec(&preset_spec_for_install(
            preset,
            bundled_dir_of(app_handle, preset),
            core_version.as_deref(),
        )?);
        targets.push(InstallTarget {
            id: preset.id.clone(),
            name: Some(installed_name(preset).to_string()),
            spec: raw,
        });
    }
    Ok(targets)
}

/// 原始 spec → 安装目标：本地目录 spec 规范成 `link:<绝对路径>` 并读目标包名
/// （读不到回落目录名），npm 形态剥离版本后缀，git / URL 形态无法静态得知包名，
/// 回落 spec 本身并放弃产物核验。
///
/// 命中资源清单的 spec 走 [`preset_targets`] 同一套解析：同一条目无论从预装引导页
/// （预设 id）还是从面板 / 市场（原始 spec）进入，都必须解析出相同的安装目标——内置
/// 插件的捆绑 `link:` 目录与清单版本矩阵只能在这一侧得到。解析失败（内置插件缺
/// 捆绑产物，属发布缺陷）时退回裸 spec，让 pnpm 报出真实原因而不是静默跳过该条目。
///
/// 本地目录在交给 pnpm 之前先校验：目录与 `package.json` 缺一都会让 pnpm 装出
/// 一个没有清单的联接，随后的产物核验只会报出「命令成功但没有产物」这种与真实
/// 原因无关的错误。
pub(super) fn spec_targets(app_handle: &AppHandle, specs: &[String]) -> Result<Vec<InstallTarget>, String> {
    let core_version = crate::service::core::active_version(app_handle);
    let presets = load_presets(app_handle);
    // 相对路径的基准：`dsh plugin` 不切换 cwd，pnpm 在活动核心目录下执行（与
    // [`install_with_cancel`] 传入的 cwd 同源），故本地 spec 必须在这里先绝对化，
    // 用户输入的 `./plugins/x` 才不会被解析到应用安装目录里。
    let base = crate::service::core::active_core_dir(app_handle);
    let mut targets = Vec::with_capacity(specs.len());
    for spec in specs {
        let spec = spec.trim();
        if spec.is_empty() {
            continue;
        }
        if let Some(local) = spec::local_path_spec(spec) {
            targets.push(local_target(&local, &base)?);
            continue;
        }
        if let Some(preset) = presets
            .iter()
            .find(|preset| preset.id == spec || preset.spec == spec)
            && let Ok(raw) = preset_spec_for_install(
                preset,
                bundled_dir_of(app_handle, preset),
                core_version.as_deref(),
            )
        {
            targets.push(InstallTarget {
                id: preset.id.clone(),
                name: Some(installed_name(preset).to_string()),
                spec: normalize_git_spec(&raw),
            });
            continue;
        }
        let raw = normalize_git_spec(spec);
        let name = spec::package_name_of_spec(&raw, &base);
        targets.push(InstallTarget {
            id: name.clone().unwrap_or_else(|| raw.clone()),
            name,
            spec: raw,
        });
    }
    Ok(targets)
}

/// 本地目录 spec → 安装目标：目录与清单都必须在场，spec 统一改写成 `link:` 绝对路径。
///
/// `id` 取包名（产物核验、快照、错误记录都以包名为键）；清单读不出时回落绝对路径
/// ——它是这条 spec 唯一的稳定标识，且与 pnpm 落盘的依赖键（`link:<路径>`）可读地对应。
pub(super) fn local_target(raw: &Path, base: &Path) -> Result<InstallTarget, String> {
    let spec = raw.to_string_lossy();
    let Some(dir) = spec::local_dir_of(&spec, base) else {
        return Err(format!("PLUGIN_LOCAL_SPEC_INVALID: {spec}"));
    };
    if !dir.is_dir() {
        return Err(format!(
            "PLUGIN_LOCAL_DIR_MISSING: local plugin directory not found: {}",
            dir.display()
        ));
    }
    let name = spec::local_package_name(&dir);
    let link = format!("link:{}", spec::forward_slashes(&dir));
    Ok(InstallTarget {
        id: name.clone().unwrap_or_else(|| link.clone()),
        name,
        spec: link,
    })
}

/// 被门禁拦下的条目**全部**已在 lock 中时，返回该补写的豁免条目（精确 `包名@版本`）。
pub(super) fn locked_release_age_exemptions(
    profile: &Path,
    blocked: &[PolicyBlockedVersion],
) -> Option<Vec<String>> {
    if blocked.is_empty() {
        return None;
    }
    let content = std::fs::read_to_string(profile.join("pnpm-lock.yaml")).ok()?;
    let lockfile: serde_yaml::Value = serde_yaml::from_str(&content).ok()?;
    let packages = lockfile.get("packages")?.as_mapping()?;
    let mut entries = Vec::with_capacity(blocked.len());
    for item in blocked {
        let entry = format!("{}@{}", item.name, item.version);
        if !packages
            .keys()
            .filter_map(serde_yaml::Value::as_str)
            .any(|key| {
                key.strip_prefix(&entry).is_some_and(|suffix| {
                    suffix.is_empty() || (suffix.starts_with('(') && suffix.ends_with(')'))
                })
            })
        {
            return None;
        }
        entries.push(entry);
    }
    Some(entries)
}

pub(super) fn heal_locked_release_age(profile: &Path, output: &str) -> bool {
    let blocked = policy_blocked_versions(output);
    let Some(entries) = locked_release_age_exemptions(profile, &blocked) else {
        return false;
    };
    match release_age_excludes_at(profile, &entries) {
        Ok(()) => {
            log::warn!(
                "pnpm release-age policy blocked {} entries that are already locked; recorded exact exemptions and retrying with the default window",
                entries.len()
            );
            true
        }
        Err(error) => {
            log::warn!("failed to record the release-age exemptions for locked entries: {error}");
            false
        }
    }
}
