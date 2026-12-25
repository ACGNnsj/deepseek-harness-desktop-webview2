use super::*;

/// patch、home patch；如果旧 checkout 曾把内置插件 patch 写入其中，单纯重装
/// `node_modules` 无法消除重复 loader entry。只清理桌面端明确拥有的内置 id，
/// 绝不触碰用户插件。
pub(super) fn repair_loader_state(
    profile: &Path,
    dsh_home: &Path,
    internal: &[&PreinstallPluginInfo],
    manifest: &mut Option<serde_json::Value>,
    prepare: bool,
) -> Result<bool, String> {
    let bundle_ids: HashSet<&str> = internal.iter().map(|preset| preset.id.as_str()).collect();
    let mut pending = false;
    if let Some(manifest) = manifest.as_mut()
        && dedupe_profile_bundles(manifest)
    {
        if prepare {
            write_profile_manifest(&profile.join("package.json"), manifest)?;
        } else {
            pending = true;
        }
    }

    for patch_path in super::super::patch_layer_paths(profile, dsh_home) {
        let raw = match std::fs::read_to_string(&patch_path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                let code = if error.kind() == std::io::ErrorKind::InvalidData {
                    super::super::patch_guard::PATCH_ENCODING_FAILED
                } else {
                    "INTERNAL_PLUGIN_PATCH_READ_FAILED"
                };
                return Err(format!("{code}: {}: {error}", patch_path.display()));
            }
        };
        let mut patch = super::super::parse_patch_layer(&raw).map_err(|e| {
            format!(
                "INTERNAL_PLUGIN_PATCH_PARSE_FAILED: {}: {e}",
                patch_path.display()
            )
        })?;
        if remove_duplicate_bundle_entries_from_patch(&mut patch, &bundle_ids) {
            if !prepare {
                pending = true;
                continue;
            }
            let rendered = super::super::render_patch_layer(&patch)
                .map_err(|e| format!("INTERNAL_PLUGIN_PATCH_RENDER_FAILED: {e}"))?;
            super::super::atomic_write::write_patch_layer_atomically(&patch_path, &rendered).map_err(
                |e| {
                    format!(
                        "INTERNAL_PLUGIN_PATCH_WRITE_FAILED: {}: {e}",
                        patch_path.display()
                    )
                },
            )?;
            log::warn!(
                "INTERNAL_PLUGIN_PROFILE_MIGRATED: removed stale internal loader entries from {}",
                patch_path.display()
            );
        }
    }

    if !prepare {
        return Ok(pending);
    }

    // dsh 会把运行时组合结果写回 cordis.yml；旧版本留下的组合结果会在下一次
    // 启动时与新 patch 再合并，必须恢复官方约定的空根配置。
    let root = profile.join("cordis.yml");
    const EMPTY_ROOT: &str = "# dsh profile root — an empty entry list. The tree is composed as patches:\n# each bundle in package.json's dsh.profile.bundles, then cordis.patch.yml, then any\n# --patch overlays. Edit cordis.patch.yml, not this file.\n[]\n";
    let existing = match std::fs::read_to_string(&root) {
        Ok(raw) => Some(raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "INTERNAL_PLUGIN_ROOT_READ_FAILED: {}: {error}",
                root.display()
            ));
        }
    };
    if existing.as_deref() != Some(EMPTY_ROOT) && profile.is_dir() {
        std::fs::write(&root, EMPTY_ROOT)
            .map_err(|e| format!("INTERNAL_PLUGIN_ROOT_WRITE_FAILED: {}: {e}", root.display()))?;
        log::warn!(
            "INTERNAL_PLUGIN_PROFILE_MIGRATED: reset stale profile root {}",
            root.display()
        );
    }
    Ok(false)
}

/// 核对输入指纹：档案路径 + loader 状态修复的全部输入 + 核心版本 + 内置插件的安装规格。
///
/// 只用于判断「这次调用与上次成功的那次是不是同一份输入」，因此取的都是廉价且必然
/// 随状态变化而变化的量。除了档案清单，还必须带上 `repair_loader_state` 会读写的另三个
/// 文件（档案根 `cordis.yml` 与两层 patch 层）：只盯 `package.json` 的话，patch 被改或
/// 根被写脏时指纹不变，复用就会连修复一起跳过，把脏状态留在档案里。内置插件按元组排序
/// 后整体喂入，避免清单条目顺序抖动造成假失效。

/// 安装后仍未真实落盘的内置插件入口（`node_modules/<name>/package.json` 不可读）。
pub(super) fn unlinked_internal_entries(need: &[(String, String, PathBuf)]) -> Vec<String> {
    need.iter()
        .filter(|(_, _, entry)| !internal_plugin_entry_is_ready(entry))
        .map(|(_, name, _)| name.clone())
        .collect()
}

/// 安装收尾校验：返回清单里缺登记的安装包名（`dependencies` 与
/// `dsh.profile.bundles` 任一缺失即算），全都在则返回 `None`。
pub(super) fn presets_missing_from_manifest(
    profile: &Path,
    need: &[(String, String, PathBuf)],
) -> Option<Vec<String>> {
    let manifest = std::fs::read_to_string(profile.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let dependencies = manifest
        .as_ref()
        .and_then(|value| value.get("dependencies"));
    let bundles = manifest
        .as_ref()
        .and_then(|value| value.pointer("/dsh/profile/bundles"))
        .and_then(|value| value.as_array());
    let missing: Vec<String> = need
        .iter()
        .filter(|(_, name, _)| {
            let dep_ok = dependencies
                .and_then(|deps| deps.get(name.as_str()))
                .and_then(|value| value.as_str())
                .is_some();
            let bundle_ok = bundles.is_some_and(|list| {
                list.iter()
                    .any(|bundle| bundle.as_str() == Some(name.as_str()))
            });
            !dep_ok || !bundle_ok
        })
        .map(|(_, name, _)| name.clone())
        .collect();
    (!missing.is_empty()).then_some(missing)
}

/// 链接回读失败的处置提示：兜底失败与「同类但无法归因」时都要给，避免用户只看到
/// 裸 pnpm 报错而无从下手。RedirectionGuard 强制模式与杀软拦截的处置完全不同，
/// 前者重试/加排除项都没用，必须换一个干净的启动上下文。
pub(super) fn link_readback_hint(profile: &Path, redirection_guard: bool) -> String {
    if redirection_guard {
        return "提示：当前进程继承了 Windows RedirectionGuard 的强制执行策略，无法读取普通用户创建的目录链接（os error 448）。请从开始菜单或资源管理器重新启动应用；若仍失败，请用管理员权限重建链接后重试。".to_string();
    }
    format!(
        "提示：若本机安全软件（实时防护 / EDR / 云盘同步）拦截了档案目录的目录链接，\
         请把 {} 加入排除项后重试。",
        profile.join("node_modules").display()
    )
}

/// pnpm 诊断是否属于「`link:` 入口建成后回读 / 落盘失败」这一类签名（尚未归因）。
///
/// 注意退出码的措辞：`install` 落盘的是 `dsh plugin exited with code -4094`，
/// 匹配 `code -4094` 而不是 `exit code -4094`。
pub(super) fn looks_like_link_readback_failure(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("preinstall_failed")
        && lower.contains("node_modules")
        && (lower.contains("code -4094") || lower.contains("unknown error, open"))
}

/// pnpm 的 lockfile 供应链校验（`minimumReleaseAge`）把档案里**已声明**的条目按发布
/// 时间判成违规——每一次插件操作都会在这里硬失败，与内置插件的产物本身无关（包目录
/// 随安装包分发）。因此这类失败同样改走离线自建链接，而不是把启动自愈卡死（#1348）。
///
/// 两种可观测形态都认：`install` 解析出精确条目时返回 `PLUGIN_POLICY_BLOCKED: [...]`；
/// 解析不出条目（pnpm 文案改版、违规条目来自用户自己的依赖）时只剩 pnpm 的原始输出
/// `ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION` / `Lockfile failed supply-chain policy check`。
pub(super) fn is_supply_chain_policy_failure(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    // 同一句标题也用于信任降级（用户自己的依赖被降级），那不是发布时间门禁，不能绕过
    if trust_policy_rejection(error) {
        return false;
    }
    lower.contains("plugin_policy_blocked:")
        || lower.contains("err_pnpm_minimum_release_age_violation")
        || lower.contains("lockfile failed supply-chain policy check")
}

/// 失败回退：只补回本轮移除且当前清单中仍缺失的声明与 bundle 条目，
/// 在 profile 写锁内基于最新清单合并，避免覆盖其它写入者的并发变更。
pub(super) fn restore_removed_internal_entries(
    profile: &Path,
    manifest_path: &Path,
    removed_dependencies: &[(String, String)],
    removed_bundles: &[(usize, String)],
) {
    if removed_dependencies.is_empty() && removed_bundles.is_empty() {
        return;
    }
    let _lock = match super::super::process::acquire_plugin_writer_lock(profile) {
        Ok(lock) => lock,
        Err(error) => {
            log::warn!("INTERNAL_PLUGIN_MANIFEST_RESTORE_SKIPPED: {error}");
            return;
        }
    };
    let raw = match std::fs::read_to_string(manifest_path) {
        Ok(raw) => raw,
        Err(error) => {
            log::warn!("INTERNAL_PLUGIN_MANIFEST_RESTORE_READ_FAILED: {error}");
            return;
        }
    };
    let mut manifest: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => {
            log::warn!("INTERNAL_PLUGIN_MANIFEST_RESTORE_PARSE_FAILED: {error}");
            return;
        }
    };
    let mut changed = false;
    if !removed_dependencies.is_empty()
        && let Some(dependencies) = manifest
            .get_mut("dependencies")
            .and_then(serde_json::Value::as_object_mut)
    {
        for (name, spec) in removed_dependencies {
            if dependencies.contains_key(name) {
                continue;
            }
            if manifest::is_local_link_dep(spec)
                && !manifest::local_link_target_exists(spec, profile)
            {
                log::warn!(
                    "INTERNAL_PLUGIN_MANIFEST_RESTORE_SKIPPED: {name} 的旧本地链接已失效: {spec}"
                );
                continue;
            }
            dependencies.insert(name.clone(), serde_json::Value::String(spec.clone()));
            changed = true;
        }
    }
    let dependency_names: std::collections::HashSet<String> = manifest
        .get("dependencies")
        .and_then(serde_json::Value::as_object)
        .map(|dependencies| dependencies.keys().cloned().collect())
        .unwrap_or_default();
    if !removed_bundles.is_empty()
        && let Some(bundles) = manifest
            .pointer_mut("/dsh/profile/bundles")
            .and_then(serde_json::Value::as_array_mut)
    {
        for (index, name) in removed_bundles {
            if !dependency_names.contains(name) {
                continue;
            }
            if !internal_plugin_entry_is_ready(&profile.join("node_modules").join(name)) {
                log::warn!(
                    "INTERNAL_PLUGIN_MANIFEST_RESTORE_SKIPPED: {name} 的旧入口不可用，保留移除状态"
                );
                continue;
            }
            if !bundles
                .iter()
                .any(|bundle| bundle.as_str() == Some(name.as_str()))
            {
                let insert_at = (*index).min(bundles.len());
                bundles.insert(insert_at, serde_json::Value::String(name.clone()));
                changed = true;
            }
        }
    }
    if changed
        && let Err(error) = write_profile_manifest(manifest_path, &manifest)
    {
        log::warn!("INTERNAL_PLUGIN_MANIFEST_RESTORE_FAILED: {error}");
    }
    drop(_lock);
}

/// pnpm 进程本身无法正常执行（可执行文件或其入口缺失、bundled pnpm 未就绪），
/// 而非 pnpm 正常执行后返回的业务失败。内置插件产物随包分发，这类失败同样应走
/// 离线自建链接，避免 profile 停在「依赖已移出但未写回」的半修复状态。
pub(super) fn is_pnpm_execution_failure(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("preinstall_pnpm_execution_failed:")
        || lower.contains("pnpm_integrity_failed:")
        || lower.contains("pnpm_extract_failed:")
        || lower.contains("pnpm_download_failed:")
        || lower.contains("shim_write_failed:")
        || lower.contains("shim_mkdir_failed:")
        || lower.contains("internal_shim_")
}

/// 同类签名但诊断里读不到失败路径：无从确认失败的就是内置插件入口。
pub(super) fn is_untraceable_link_readback_failure(error: &str) -> bool {
    failed_open_path(error).is_none() && looks_like_link_readback_failure(error)
}

/// 判定安装失败是否属于「pnpm 建好 `link:` 入口后无法回读 / 未落盘」且**可归因到
/// 本轮待装的内置插件**——即离线自建链接能修、且修了不会掩盖别的失败的那一类。
///
/// - `PREINSTALL_SILENT_FAIL`：pnpm 以 0 退出却没落盘产物（源码存在时自建链接必然成功）；
/// - `cannot resolve profile bundle "<name>"`：pnpm 以 0 退出后，dsh 结算新依赖时
///   解析不到 `node_modules/<name>`（pnpm 对「目标目录不可见 / 刚建好的重解析点」
///   只发警告并 exit 0），**且**点名的包是本轮待装入口；
/// - `PREINSTALL_FAILED`：诊断含 `node_modules` 与 `unknown error, open
///   '<profile>/node_modules/...'`（或退出码 `-4094`，libuv `UV_UNKNOWN`），**且**
///   诊断里的失败路径确实落在本轮待装入口之下。
///
/// 网络 / spec / git 传输层 / 入口构建失败绝不命中：那些不是链接问题。同一签名也
/// 可能来自用户自己的 `link:` 依赖（`pnpm add` 会一并解析档案依赖），路径不可归因
/// 时一律不兜底——宁可漏修也不能把真实失败吞成「安装成功」，此时调用方改为给出
/// 排除项提示（见 [`is_untraceable_link_readback_failure`] 与 [`link_readback_hint`]）。
pub(super) fn is_link_materialization_failure(error: &str, need: &[(String, String, PathBuf)]) -> bool {
    if error
        .to_ascii_lowercase()
        .contains("preinstall_silent_fail")
    {
        return true;
    }
    if names_unresolved_internal_bundle(error, need) {
        return true;
    }
    if !looks_like_link_readback_failure(error) {
        return false;
    }
    match failed_open_path(error) {
        Some(path) => need
            .iter()
            .any(|(_, _, entry)| path_lives_under(&path, entry)),
        None => false,
    }
}

/// 诊断是否点名了「本轮待装内置插件解析不到」。`dsh` 的措辞是
/// `cannot resolve profile bundle "<package>"`，包名即 `dsh.profile.bundles` 里的
/// 安装名；只比对安装名——预设 id 与安装名不同（scoped 包）时用 id 比对，会把用户
/// 同名的普通依赖误认成内置插件。
pub(super) fn names_unresolved_internal_bundle(error: &str, need: &[(String, String, PathBuf)]) -> bool {
    if !error.contains("cannot resolve profile bundle") {
        return false;
    }
    need.iter().any(|(_, name, _)| {
        error.contains(&format!("cannot resolve profile bundle \"{name}\""))
            || error.contains(&format!("cannot resolve profile bundle '{name}'"))
    })
}

/// 取 pnpm 诊断里 `unknown error, open '<path>'` 的路径（统一分隔符、去尾斜杠）。
pub(super) fn failed_open_path(error: &str) -> Option<String> {
    const MARKER: &str = "unknown error, open ";
    // 大小写折叠只改 ASCII 字节，偏移量在两份字符串上一致，因此仍返回原始大小写。
    let lower = error.to_ascii_lowercase();
    let start = lower.find(MARKER)? + MARKER.len();
    let rest = error.get(start..)?.trim_start();
    let rest = rest.strip_prefix('\'')?;
    let end = rest.find('\'')?;
    Some(normalize_link_path(&rest[..end]))
}

pub(super) fn normalize_link_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// 路径比较统一折叠大小写：Windows 不区分大小写，宁可漏兜底也不误吞其它依赖的失败。
pub(super) fn path_lives_under(path: &str, entry: &Path) -> bool {
    let entry = normalize_link_path(&entry.to_string_lossy()).to_ascii_lowercase();
    let path = path.to_ascii_lowercase();
    path == entry || path.starts_with(&format!("{entry}/"))
}

/// 用桌面端的目录链接实现落盘本轮待修复的内置插件入口（离线、不依赖 node/pnpm）。
pub(super) fn materialize_internal_links(
    app_handle: &AppHandle,
    profile: &Path,
    need: &[(String, String, PathBuf)],
) -> Result<(), String> {
    let mut links = Vec::with_capacity(need.len());
    for (id, name, entry) in need {
        let bundled = bundled_plugin_dir(app_handle, id)
            .ok_or_else(|| format!("INTERNAL_PLUGIN_BUNDLE_MISSING: {id}"))?;
        links.push(OfflineLink {
            id: id.clone(),
            name: name.clone(),
            spec: bundled_dep_spec(&bundled),
            bundled,
            entry: entry.clone(),
        });
    }
    materialize_links(profile, &links)?;
    // pnpm 失败路径已为这些 id 记过安装错误；兜底成功后必须清掉，否则插件面板
    // 会继续显示「安装失败」而实际上插件已就绪（与 verify 的成功路径一致）。
    for (id, _, _) in need {
        if let Err(e) = super::super::errors::clear(app_handle, id) {
            log::warn!("failed to clear plugin error for {id} after offline link: {e}");
        }
    }
    Ok(())
}

/// best-effort 包装：旧版 profile-local fallback 清理失败只记告警，绝不阻断本轮的
/// 插件核对与重装（issue #466）。返回 `Err` 的原函数保留完整错误细节供日志定位。
pub(super) fn remove_legacy_profile_module_fallback_best_effort(profile: &Path) {
    if let Err(e) = remove_legacy_profile_module_fallback(profile) {
        log::warn!("INTERNAL_PLUGIN_FALLBACK_CLEANUP_FAILED: {e}");
    }
}

/// 清理旧版 profile-local fallback，避免 pnpm 管理跨目录 junction。
///
/// 先判回退目录是否存在，不存在即返回：要删的 junction 全部指向该目录
/// （[`is_legacy_profile_fallback_target`]），本函数又是仓库内唯一的删除方——删除
/// 之前必先扫过链接，遍历失败则提前返回、不删目录。所以「目录已不存在、却仍有指向
/// 它的链接」只可能来自仓库外的删除（用户手工删掉该目录，或旧版核心自行清理）；那
/// 属于残缺状态，后续插件安装与自愈会重新解析，不值得为它让每次启动都付全树遍历的
/// 代价。
///
/// 该遍历（本机 2273 项 / 207 目录 ≈ 480ms）在健康档案下是纯开销，而它位于每次
/// 启动都要走的核对路径上，必须跳过。
pub(super) fn remove_legacy_profile_module_fallback(profile: &Path) -> Result<(), String> {
    let fallback = profile.join(".dsh-module-fallback");
    if !fallback.is_dir() {
        return Ok(());
    }

    let node_modules = profile.join("node_modules");
    if node_modules.is_dir() {
        remove_legacy_fallback_links(&node_modules)?;
    }

    std::fs::remove_dir_all(&fallback).map_err(|e| {
        format!(
            "INTERNAL_PLUGIN_FALLBACK_REMOVE_FAILED: {}: {e}",
            fallback.display()
        )
    })?;
    log::info!(
        "Removed legacy profile-local module fallback: {}",
        fallback.display()
    );
    Ok(())
}

/// 递归删除旧 fallback 中的 junction，先处理链接本身，不跟随到资源目录。
pub(super) fn remove_legacy_fallback_links(root: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(root).map_err(|e| {
        format!(
            "INTERNAL_PLUGIN_FALLBACK_READ_FAILED: {}: {e}",
            root.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            format!(
                "INTERNAL_PLUGIN_FALLBACK_ENTRY_FAILED: {}: {e}",
                root.display()
            )
        })?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path).map_err(|e| {
            format!(
                "INTERNAL_PLUGIN_FALLBACK_STAT_FAILED: {}: {e}",
                path.display()
            )
        })?;
        if metadata.file_type().is_symlink() {
            if std::fs::read_link(&path)
                .ok()
                .is_some_and(|target| is_legacy_profile_fallback_target(&target))
            {
                remove_stale_plugin_entry(&path).map_err(|e| {
                    format!(
                        "INTERNAL_PLUGIN_FALLBACK_LINK_REMOVE_FAILED: {}: {e}",
                        path.display()
                    )
                })?;
            }
        } else if metadata.is_dir() {
            remove_legacy_fallback_links(&path)?;
        }
    }
    Ok(())
}

/// 判断 junction 目标是否属于旧版 profile-local fallback。
pub(super) fn is_legacy_profile_fallback_target(target: &Path) -> bool {
    target
        .components()
        .any(|component| component.as_os_str() == ".dsh-module-fallback")
}

