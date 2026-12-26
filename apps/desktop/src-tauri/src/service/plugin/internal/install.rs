use tauri::Manager;
use super::*;

pub(super) struct InternalPluginCheck {
    pub(super) manifest: Option<serde_json::Value>,
    pub(super) need: Vec<(String, String, PathBuf)>,
    pub(super) orphans: Vec<String>,
    pub(super) sources_ready: bool,
    pub(super) migration_pending: bool,
}

pub(super) fn read_profile_manifest(manifest_path: &Path) -> Result<Option<serde_json::Value>, String> {
    match std::fs::read_to_string(manifest_path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| format!("INTERNAL_PLUGIN_MANIFEST_PARSE_FAILED: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("INTERNAL_PLUGIN_MANIFEST_READ_FAILED: {e}")),
    }
}

pub(super) fn seed_installed_connectors(path: &Path) -> Result<(), String> {
    let Some(mut value) = read_profile_manifest(path)? else {
        return Ok(());
    };
    if !manifest::seed_connectors(&mut value) {
        return Ok(());
    }
    let Some(profile) = path.parent() else {
        return Ok(());
    };
    let _lock = super::super::process::acquire_plugin_writer_lock(profile)
        .map_err(|error| format!("INTERNAL_PLUGIN_CONNECTOR_MANIFEST_LOCK_FAILED: {error}"))?;
    if let Some(mut value) = read_profile_manifest(path)?
        && manifest::seed_connectors(&mut value)
    {
        write_profile_manifest(path, &value)?;
    }
    Ok(())
}

pub(super) fn managed_internal_roots(app_handle: &AppHandle) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(resource_dir) = app_handle.path().resource_dir() {
        roots.push(resource_dir);
    }
    roots.push(config::get_base_dir(app_handle).join("internal-plugins"));
    #[cfg(debug_assertions)]
    roots.push(super::super::preset::dev_plugins_root());
    roots
}

/// on_entry 在每个条目真正开始核对前被调用（启动页据此指名当前条目，见 issue #1503）；
/// 只报名字，不参与任何判定。
pub(super) fn prepare_internal_plugins(
    profile: &Path,
    dsh_home: &Path,
    internal: &[&PreinstallPluginInfo],
    managed_roots: &[PathBuf],
    prepare: bool,
    on_entry: impl Fn(&str),
    resolve_bundle: impl Fn(&str) -> Option<PathBuf>,
) -> Result<InternalPluginCheck, String> {
    let manifest_path = profile.join("package.json");
    let mut manifest = match std::fs::read_to_string(&manifest_path) {
        Ok(raw) => Some(
            serde_json::from_str::<serde_json::Value>(&raw)
                .map_err(|e| format!("INTERNAL_PLUGIN_MANIFEST_PARSE_FAILED: {e}"))?,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("INTERNAL_PLUGIN_MANIFEST_READ_FAILED: {e}")),
    };
    if prepare {
        crate::service::perm::ensure_writable_path(profile, dsh_home, "PROFILE_NOT_WRITABLE")?;
    }
    let mut migration_pending =
        repair_loader_state(profile, dsh_home, internal, &mut manifest, prepare)?;
    let parsed = manifest
        .as_ref()
        .map(|value| serde_json::from_value::<ProfilePackageJson>(value.clone()))
        .transpose()
        .map_err(|error| format!("INTERNAL_PLUGIN_MANIFEST_SCHEMA_FAILED: {error}"))?;
    let empty_dependencies = HashMap::new();
    let dependencies = parsed
        .as_ref()
        .map(|manifest| &manifest.dependencies)
        .unwrap_or(&empty_dependencies);
    let keep: HashSet<&str> = internal
        .iter()
        .flat_map(|preset| [preset.id.as_str(), installed_name(preset)])
        .collect();
    let mut orphans = manifest
        .as_ref()
        .map(|manifest| collect_dangling_local_link_deps(manifest, &keep, profile, managed_roots))
        .unwrap_or_default();
    let mut need = Vec::new();
    let mut sources_ready = true;
    let mut skipped = HashSet::new();
    let patch_disable = super::super::disable::PatchDisableState::load(profile);
    for preset in internal {
        let name = installed_name(preset);
        if patch_disable.is_disabled_for(profile, &preset.id)
            || patch_disable.is_disabled_for(profile, name)
        {
            continue;
        }
        let entry = profile.join("node_modules").join(name);
        on_entry(name);
        let entry_problem = internal_plugin_entry_problem(&entry);
        let link_ok = entry_problem.is_none();
        let bundled = resolve_bundle(&preset.id);
        let source_ready = bundled
            .as_deref()
            .map(internal_plugin_entry_problem)
            .unwrap_or_else(|| Some("INTERNAL_PLUGIN_SOURCE_ABSENT: no bundled directory".into()));
        let Some(bundled) = bundled.filter(|_| source_ready.is_none()) else {
            log::warn!(
                "INTERNAL_PLUGIN_SOURCE_MISSING: {name}: bundled manifest or host entry unavailable, skipping repair (installed_ready={link_ok}, installed_entry={}, installed_problem={entry_problem:?}, bundled_problem={source_ready:?})",
                entry.display()
            );
            sources_ready = false;
            if !link_ok {
                skipped.insert(name);
            }
            continue;
        };
        let name = name.to_string();
        let expected = bundled_dep_spec(&bundled);
        // ① 依赖声明：未声明，或声明的值不再指向当前捆绑目录（路径变更/被改
        // 写）→ 重装；② 依赖真实性：node_modules 链接/拷贝须真实存在（用户
        // 手动清过 node_modules 时声明可能残留但产物已不在）→ 重装。
        let declared = dependencies.get(&name);
        let dep_ok = declared.is_some_and(|actual| dep_matches_spec(actual, &expected));

        let bundle_ok = manifest
            .as_ref()
            .and_then(|value| value.pointer("/dsh/profile/bundles"))
            .and_then(|bundles| bundles.as_array())
            .is_some_and(|bundles| {
                bundles
                    .iter()
                    .any(|bundle| bundle.as_str() == Some(name.as_str()))
            });
        if !dep_ok || !link_ok || !bundle_ok {
            log::info!(
                "INTERNAL_PLUGIN_NEEDS_REINSTALL: {name}（dep_ok={dep_ok}, actual={declared:?}, expected={expected}, link_ok={link_ok}, entry={}, problem={entry_problem:?}, bundle_ok={bundle_ok}）",
                entry.display()
            );
            // 应用升级会移动 `.app` 内的捆绑目录，旧 profile 可能留下指向上个
            // 版本资源的悬空链接。pnpm 在处理这些入口时会在真正改写依赖前以
            // 254 退出；先只清理 node_modules 入口（绝不跟随链接删除目标），再
            // 走常规 add，令 pnpm 从当前捆绑目录重建链接。
            need.push((preset.id.clone(), name, entry));
        }
    }
    if let Some(value) = manifest.as_mut()
        && manifest::remove_internal_plugin_bundles(value, &skipped)
    {
        if prepare {
            write_profile_manifest(&manifest_path, value)?;
        } else {
            migration_pending = true;
        }
    }
    orphans.sort();
    orphans.dedup();
    Ok(InternalPluginCheck {
        manifest,
        need,
        orphans,
        sources_ready,
        migration_pending,
    })
}

pub(super) fn require_running_plugins_ready(
    profile: &Path,
    check: &InternalPluginCheck,
) -> Result<(), String> {
    let fallback = profile
        .join(".dsh-module-fallback")
        .try_exists()
        .map_err(|error| format!("INTERNAL_PLUGIN_FALLBACK_READ_FAILED: {error}"))?;
    if check.manifest.is_none()
        || !check.need.is_empty()
        || !check.orphans.is_empty()
        || check.migration_pending
        || fallback
    {
        return Err(format!(
            "INTERNAL_PLUGIN_RESTART_REQUIRED: 内置插件需要修复；请停止当前服务后通过正常启动重试（need={:?}, orphans={:?}, migration={}, sources_ready={}, fallback={}）。",
            check
                .need
                .iter()
                .map(|(id, _, _)| id.as_str())
                .collect::<Vec<_>>(),
            check.orphans,
            check.migration_pending,
            check.sources_ready,
            fallback,
        ));
    }
    Ok(())
}

pub(super) async fn prepare_internal_plugins_for_install(
    services: &PluginServices,
    resolve_paths: impl FnOnce() -> (PathBuf, PathBuf),
    internal: Vec<PreinstallPluginInfo>,
    managed_roots: Vec<PathBuf>,
    cancel: &tokio::sync::watch::Receiver<bool>,
    on_entry: impl Fn(&str) + Send + 'static,
    resolve_bundle: impl Fn(&str) -> Option<PathBuf> + Send + 'static,
) -> Result<
    (
        tokio::sync::OwnedMutexGuard<()>,
        PathBuf,
        InternalPluginCheck,
    ),
    String,
> {
    let mut cancel_wait = cancel.clone();
    let operation = tokio::select! {
        operation = super::super::process::acquire_operation_lock(services) => operation?,
        _ = cancel_wait.wait_for(|cancelled| *cancelled) => {
            return Err("INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled".into());
        }
    };
    if *cancel.borrow() {
        return Err("INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled".into());
    }
    let (profile, dsh_home) = resolve_paths();
    // 同步文件系统核对/清单修复放进阻塞线程池，避免长时间占用 Tokio worker；
    // `operation` 锁一并移入闭包并随结果返回，取消等待方时不会提前释放锁。
    let prepare_profile = profile.clone();
    let (operation, check) = tauri::async_runtime::spawn_blocking(move || {
        let refs: Vec<&PreinstallPluginInfo> = internal.iter().collect();
        let check = prepare_internal_plugins(
            &prepare_profile,
            &dsh_home,
            &refs,
            &managed_roots,
            true,
            on_entry,
            resolve_bundle,
        )?;
        Ok::<_, String>((operation, check))
    })
    .await
    .map_err(|error| format!("INTERNAL_PLUGIN_PREPARE_TASK_FAILED: {error}"))??;
    Ok((operation, profile, check))
}

fn declared_deps(manifest: &Path) -> Option<Vec<String>> {
    let raw = std::fs::read_to_string(manifest).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let mut deps = Vec::new();
    for key in ["dependencies", "optionalDependencies"] {
        if let Some(object) = value.get(key).and_then(serde_json::Value::as_object) {
            deps.extend(object.keys().cloned());
        }
    }
    Some(deps)
}

/// 随包目录是否自包含：清单无 `dependencies`/`optionalDependencies`，或每项直接与
/// 传递依赖都已随 `bundled_dir/node_modules/<dep>` 分发。满足时可由桌面端直接建链接，
/// 完全跳过启动期的 Node/pnpm 探测与 `pnpm add`。
pub(super) fn is_self_contained_bundle(bundled_dir: &Path) -> bool {
    let node_modules = bundled_dir.join("node_modules");
    let Some(mut pending) = declared_deps(&bundled_dir.join("package.json")) else {
        return false;
    };
    let mut seen = HashSet::new();
    while let Some(dep) = pending.pop() {
        if !seen.insert(dep.clone()) {
            continue;
        }
        let pkg_dir = node_modules.join(&dep);
        if !pkg_dir.exists() {
            return false;
        }
        // 已随包分发的依赖本身也可能声明未随包的传递依赖；清单缺失/不可解析时
        // 保守判为非自包含，交回 pnpm 解析。
        let Some(next) = declared_deps(&pkg_dir.join("package.json")) else {
            return false;
        };
        pending.extend(next);
    }
    true
}

/// 升级后首次启动快路径判定：本轮 `need` 全部自包含时离线物化链接并返回 Ok(true)；
/// 任一插件含外部（含传递）依赖或直连失败时返回 Ok(false)，由调用方回退 pnpm。
pub(super) fn try_self_contained_fastpath(
    profile: &Path,
    need: &[(String, String, PathBuf)],
    bundled_dir: impl Fn(&str) -> Option<PathBuf>,
    materialize: impl FnOnce(&Path, &[(String, String, PathBuf)]) -> Result<(), String>,
) -> Result<bool, String> {
    if !need.iter().all(|(id, _, _)| {
        bundled_dir(id).is_some_and(|dir| is_self_contained_bundle(&dir))
    }) {
        return Ok(false);
    }
    let started = std::time::Instant::now();
    match materialize(profile, need) {
        Ok(()) => {
            log::info!(
                "INTERNAL_PLUGIN_SELF_CONTAINED_FASTPATH: materialized {} links offline in {} ms (no pnpm)",
                need.len(),
                started.elapsed().as_millis()
            );
            Ok(true)
        }
        Err(error) => {
            log::warn!(
                "INTERNAL_PLUGIN_SELF_CONTAINED_FASTPATH_FALLBACK: offline materialization failed ({error}); falling back to pnpm"
            );
            Ok(false)
        }
    }
}

pub(super) async fn ensure_inner(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    internal: &[&PreinstallPluginInfo],
    cancel: tokio::sync::watch::Receiver<bool>,
    owner: ProcessOwner,
) -> Result<(), String> {
    if *cancel.borrow() {
        return Err("INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled".into());
    }
    let internal_len = internal.len();
    let managed_roots = managed_internal_roots(app_handle);
    let (operation, profile, check) = prepare_internal_plugins_for_install(
        &ensure_services(app_handle).plugin,
        || {
            (
                profile_dir(app_handle, ctx.profile()),
                config::get_dsh_data_path(app_handle),
            )
        },
        internal.iter().map(|preset| (*preset).clone()).collect(),
        managed_roots,
        &cancel,
        {
            let progress_ctx = ctx.clone();
            let progress_app = app_handle.clone();
            move |entry: &str| {
                emit_phase(
                    &progress_ctx,
                    &progress_app,
                    "progress",
                    InternalPluginPhaseDetail::Checking,
                    0,
                    internal_len,
                    Some(entry),
                );
            }
        },
        {
            let bundle_app = app_handle.clone();
            move |id| bundled_plugin_dir(&bundle_app, id)
        },
    )
    .await?;
    let manifest_path = profile.join("package.json");
    let InternalPluginCheck {
        mut manifest,
        need,
        orphans,
        ..
    } = check;
    let redirection_guard = crate::service::workflow::redirection_trust_enforced();
    // RedirectionGuard 强制执行下，入口回读 448 是「当前进程上下文」问题，删掉再建
    // （仍然是以普通用户身份创建 level-1 junction）只会破坏本来健康的链接，重试也
    // 不会越过；直接以专用错误码交给启动编排处理（逃逸重拉见 workflow::start）。
    #[cfg(windows)]
    if redirection_guard {
        if let Some((_, name, entry)) = need.iter().find(|(_, _, entry)| {
            manifest::internal_plugin_entry_manifest_os_error(entry)
                == Some(manifest::ERROR_UNTRUSTED_MOUNT_POINT)
        }) {
            let reason = format!(
                "INTERNAL_PLUGIN_REDIRECTION_TRUST_ENFORCED: 内置插件入口 {name} 因 Windows RedirectionGuard 强制执行而不可读（os error 448: {}）。重装与重试都无法绕过，请从开始菜单或资源管理器重新启动应用。",
                entry.display()
            );
            log::error!("{reason}");
            return Err(reason);
        }
    }
    if !orphans.is_empty() {
        log::info!("Uninstalling orphaned internal preset plugins: {orphans:?}");
        for name in &orphans {
            if !super::super::recovery::is_actionable_plugin_ref(name) {
                log::warn!("INTERNAL_PLUGIN_ORPHAN_SKIPPED: {name}（核心/官方包不执行孤儿卸载）");
                continue;
            }
            match super::super::uninstall_recovery(ctx, app_handle, name) {
                Ok(()) => {
                    if let Some(value) = manifest.as_mut() {
                        remove_internal_plugins_from_manifest(
                            value,
                            &HashSet::from([name.as_str()]),
                        );
                    }
                }
                Err(e) => log::warn!("INTERNAL_PLUGIN_ORPHAN_UNINSTALL_FAILED: {name}: {e}"),
            }
        }
    }
    // 无论本轮是否需要重装，都清理旧版 dsh 生成的 profile-local fallback。
    // 否则本轮 no-op 后，用户稍后从市场安装插件仍会把同一批 junction 交给 pnpm。
    //
    // best-effort（issue #466）：这只是旧目录的 housekeeping，失败绝不能中止本轮
    // 的插件核对/重装——该目录属主是 root（不可删除）时，用户看到的会是
    // 「Plugin installation 阶段失败：INTERNAL_PLUGIN_FALLBACK_REMOVE_FAILED」，
    // 把「档案目录权限不可写」这个真正要修的问题掩盖掉。与孤儿卸载「任何失败
    // 只记告警」的约定一致；安装失败分支同样忽略该错误。
    remove_legacy_profile_module_fallback_best_effort(&profile);
    if need.is_empty() {
        return seed_installed_connectors(&manifest_path);
    }

    let ids: Vec<String> = need.iter().map(|(id, _, _)| id.clone()).collect();
    log::info!("Reinstalling internal preset plugins: {ids:?}");

    // pnpm add 会先解析清单里的所有既有依赖。0.9.0 将随包目录从
    // `preset-plugins` 迁至 `internal-plugins` 后，旧 file:/link: 路径已不存在，pnpm
    // 会在真正改写依赖前以 ENOENT/254 退出。仅移除本轮即将重装的 internal 包声明
    // 与 bundle 引用，保留所有其它插件；add 成功后 dsh 会把它们按当前路径写回。
    let mut removed_dependencies: Vec<(String, String)> = Vec::new();
    let mut removed_bundles: Vec<(usize, String)> = Vec::new();
    if let Some(value) = manifest.as_mut() {
        let names: HashSet<&str> = need.iter().map(|(_, name, _)| name.as_str()).collect();
        if let Some(dependencies) = value.get("dependencies").and_then(serde_json::Value::as_object) {
            for name in &names {
                if let Some(spec) = dependencies
                    .get(*name)
                    .and_then(serde_json::Value::as_str)
                {
                    removed_dependencies.push(((*name).to_string(), spec.to_string()));
                }
            }
        }
        if let Some(bundles) = value
            .pointer("/dsh/profile/bundles")
            .and_then(serde_json::Value::as_array)
        {
            for (index, bundle) in bundles.iter().enumerate() {
                if let Some(name) = bundle.as_str()
                    && names.contains(name)
                {
                    removed_bundles.push((index, name.to_string()));
                }
            }
        }
        if remove_internal_plugins_from_manifest(value, &names) {
            write_profile_manifest(&manifest_path, value)?;
        }
    }
    let restore_removed_manifest = || {
        restore_removed_internal_entries(
            &profile,
            &manifest_path,
            &removed_dependencies,
            &removed_bundles,
        );
    };

    // 升级后首次启动快路径：本轮待修复的内置插件全部自包含时，直接离线写清单并
    // 重建目录链接，不拉起 Node/pnpm（原 `pnpm add` 路径常需 5–20s）。清单中本轮
    // 条目已先移除，materialize_links 可按当前随包路径重新写入，不会被陈旧
    // file:/link: 声明跳过；任一插件含外部依赖或直连失败则无缝回退到下方 pnpm 路径。
    if try_self_contained_fastpath(
        &profile,
        &need,
        |id| bundled_plugin_dir(app_handle, id),
        |profile, need| super::links::materialize_internal_links(app_handle, profile, need),
    )? {
        return seed_installed_connectors(&manifest_path);
    }

    // 必须等全部检查完成后再删除旧入口：多个 internal id 可能映射到同一 npm 包，
    // 边遍历边删除会让后续原本健康的别名被误判缺失。统一去重后只删一次。
    //
    // 幂等跳过：仅删除「真的损坏/缺失」的入口。依赖声明缺失（dep_ok=false）但链接本身
    // 健康（link_ok=true）时仍会进入 need，此时绝不要 delete + recreate——Windows 下
    // 重建 junction/reparse point 后立即回读会随机 `-4094 [UNKNOWN] unknown error`
    // （issue #264），一处失败即令整个安装放弃、`link:` 依赖不落盘，下次启动又判定
    // dep_ok=false 再装，形成不可恢复的启动死循环。保留健康链接，交给本轮 `dsh plugin
    // add` 重写依赖声明即可（pnpm 处理 link: 依赖时会自行覆盖旧入口）。
    let mut entries = HashSet::new();
    for (_, name, entry) in &need {
        if !entries.insert(entry.clone()) {
            continue;
        }
        // pnpm 把整批 id 一次性交给子进程，逐条上报是为了让启动页在整个安装
        // 期间都有条目可指名；heartbeat 会沿用最后一条原因（issue #1503）。
        emit_phase(
            ctx, app_handle,
            "progress",
            InternalPluginPhaseDetail::Installing,
            0,
            ids.len(),
            Some(name),
        );
        if internal_plugin_entry_is_ready(entry) {
            log::info!(
                "INTERNAL_PLUGIN_ENTRY_HEALTHY: keeping intact link {} (no delete + recreate)",
                entry.display()
            );
            continue;
        }
        if let Err(error) = remove_stale_plugin_entry(entry) {
            restore_removed_manifest();
            return Err(format!(
                "INTERNAL_PLUGIN_STALE_ENTRY_REMOVE_FAILED: {}: {error}",
                entry.display()
            ));
        }
    }
    // 复用常规安装编排（环境准备/补齐 pnpm/`dsh plugin add file:<dir>`）；
    // 启动阶段无持有进程，install 内部不会停服务。失败同样交给调用方告警。
    let install_result = install_internal(ctx, app_handle, &ids, cancel, owner, &operation).await;
    let (_process, install_result) = match finish_internal_install(&
        ensure_services(app_handle).plugin, install_result).await {
        Ok(result) => result,
        Err(error) => return Err(error),
    };
    if let Err(e) = install_result {
        // 即使 pnpm 失败也清掉旧 fallback，下一次重试必须从干净入口开始。
        remove_legacy_profile_module_fallback_best_effort(&profile);
        // 两类**与内置插件本身无关**的 pnpm 失败都不该让启动自愈永久卡住：前者是
        // pnpm 的 `link:` 入口回读失败（libuv UV_UNKNOWN / 退出码 -4094，实时防护、
        // 云盘、重解析点过滤驱动等环境因素，重试与重装都越不过），后者是 pnpm 11 的
        // lockfile 供应链校验（`ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION`）把档案里
        // **已声明**的条目按发布时间判成违规，于是每一次插件操作都在这里硬失败
        // （issue #1348：内置插件每轮被打回，dsh-taiwind 永不落盘、界面错位）。
        // 内置插件的产物就随包分发，本不需要 registry 复核，因此统一改由桌面端自建
        // 链接并补齐清单（见 [`materialize`]）。
        let offline_reason = if is_supply_chain_policy_failure(&e) {
            Some("[harness] pnpm 的供应链校验拒绝了档案锁文件，内置插件改由应用直接建立链接…")
        } else if is_link_materialization_failure(&e, &need) {
            Some("[harness] pnpm 未把插件链接落盘，改由应用直接建立链接…")
        } else if is_pnpm_execution_failure(&e) {
            Some("[harness] pnpm 无法正常执行，内置插件改由应用直接建立链接…")
        } else {
            None
        };
        if let Some(line) = offline_reason {
            ctx.emit_event(
                app_handle,
                crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: line.to_string(),
                }),
            );
            match materialize_internal_links(app_handle, &profile, &need) {
                Ok(()) => {
                    log::warn!(
                        "INTERNAL_PLUGIN_OFFLINE_LINK_RECOVERED: internal plugin links materialized after pnpm failure: {e}"
                    );
                    return seed_installed_connectors(&manifest_path);
                }
                Err(fallback) => {
                    log::error!("INTERNAL_PLUGIN_OFFLINE_LINK_FAILED: {fallback}");
                    restore_removed_manifest();
                    return Err(format!(
                        "INTERNAL_PLUGIN_INSTALL_FAILED: {e}（离线自建链接兜底失败：{fallback}）\n{}",
                        link_readback_hint(&profile, redirection_guard)
                    ));
                }
            }
        }
        // 同一签名但诊断里读不到失败路径：无法确认失败的是内置插件入口，因此不做
        // 兜底（免得把用户自己依赖的真实失败吞成成功），只给可操作的排除项提示。
        if is_untraceable_link_readback_failure(&e) {
            log::warn!("INTERNAL_PLUGIN_OFFLINE_LINK_UNATTRIBUTED: {e}");
            restore_removed_manifest();
            return Err(format!(
                "INTERNAL_PLUGIN_INSTALL_FAILED: {e}\n{}",
                link_readback_hint(&profile, redirection_guard)
            ));
        }
        restore_removed_manifest();
        return Err(format!("INTERNAL_PLUGIN_INSTALL_FAILED: {e}"));
    }

    // pnpm 成功 ≠ 链接与清单落盘：核心的 install 会按自己解析到的插件集重写
    // `dependencies` 与 `dsh.profile.bundles`，解析不到的内置插件会被**剪掉**
    // （本机 web profile 实测 13→2、11→0）；pnpm 也可能以 0 退出却没建出入口
    // （目标目录对它不可见时只发警告，见 pnpm local-resolver）。两者都会让内置
    // 插件不挂载：宿主插件的 apply 不运行，索引恒 401、健康检查永远 `boot page
    // returned 401`、最终 Process boot 超时。收尾同时回读入口与清单，缺任一项
    // 就用同一套物化路径写回（幂等）——否则 `bundle_ok` 每轮判需重装、每轮又被打回原形。
    let missing_manifest = presets_missing_from_manifest(&profile, &need);
    let unlinked = unlinked_internal_entries(&need);
    if missing_manifest.is_some() || !unlinked.is_empty() {
        materialize_internal_links(app_handle, &profile, &need)
            .map_err(|error| format!("INTERNAL_PLUGIN_MANIFEST_RECOVER_FAILED: {error}"))?;
        log::warn!(
            "INTERNAL_PLUGIN_MANIFEST_RECOVERED: repaired internal plugins after install (missing_manifest={missing_manifest:?}, unlinked={unlinked:?})"
        );
    }

    seed_installed_connectors(&manifest_path)
}

pub(super) async fn finish_internal_install(
    services: &PluginServices,
    result: Result<(), String>,
) -> Result<(tokio::sync::OwnedMutexGuard<()>, Result<(), String>), String> {
    let process = super::super::process::acquire_process_lock(services).await?;
    if result.as_ref().is_err_and(|reason| {
        reason.starts_with(super::super::process::OPERATION_CANCELLED_PREFIX)
            || reason.starts_with("INTERNAL_PLUGIN_INSTALL_CANCELLED:")
    }) {
        return Err("INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled".into());
    }
    Ok((process, result))
}
