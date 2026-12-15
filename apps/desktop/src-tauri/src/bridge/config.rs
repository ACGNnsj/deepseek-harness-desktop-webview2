    let host = host
        .as_deref()
        .map(config::parse_service_host)
        .transpose()?
        .map(|host| config::service_host_value(host));
    // 命令行集成与设置写入在同一个串行化事务内：资源先应用、设置后提交，
    // 失败时回滚资源；旧的状态刷新不能在这之间用过期设置重新写回 shim。
    let setting = cli::with_cli_sync(|| -> Result<config::Setting, String> {
        let old_setting = config::get_store_dat_setting(&app_handle);
        let mut attempted = old_setting.clone();
        if let Some(proxy_url) = proxy_url {
            attempted.proxy_url = proxy_url;
        }
        if let Some(appearance) = appearance {
            attempted.appearance = appearance;
        }
        if let Some(port) = port {
            attempted.port = port;
            // 记住用户手动选择的端口：自动避让递增后仍能回落回用户值，而不是
            // 一路顶高（issue #91，见 workflow::launch 的端口自愈逻辑）
            attempted.manual_port = Some(port);
        }
        if let Some(host) = host {
            attempted.host = host;
        }
        if let Some(zoom_factor) = zoom_factor {
            attempted.zoom_factor = zoom_factor;
        }
        if let Some(mb) = harness_max_heap_mb {
            attempted.harness_max_heap_mb = (mb != 0).then_some(mb);
        }
        if let Some(auto_start) = auto_start {
            attempted.auto_start = auto_start;
        }
        if let Some(auto_update) = auto_update {
            attempted.auto_update = auto_update;
        }
        if let Some(enabled) = cli_link_enabled {
            attempted.cli_link_enabled = enabled;
        }
        if let Some(action) = close_action {
            attempted.close_action = action;
        }
        if let Some(count) = backup_retention_count {
            attempted.backup_retention_count = count;
        }
        if let Some(include) = backup_include_credentials {
            attempted.backup_include_credentials = include;
        }
        if let Some(registry) = plugin_registry {
            attempted.plugin_registry = registry;
        }
        if let Some(enabled) = cli_link_enabled {
            if enabled {
                cli::ensure_locked(&app_handle)?;
            } else {
                cli::remove_locked(&app_handle)?;
            }
        }
        let staged =
            config::stage_changed_setting_fields(&app_handle, &old_setting, &attempted);
        let (setting, value) = match staged {
            Ok(staged) => staged,
            Err(error) => {
                if let Err(rollback_error) = config::rollback_changed_setting_fields(
                    &app_handle,
                    &old_setting,
                    &attempted,
                ) {
                    log::warn!(
                        "restoring setting after save failure also failed: {rollback_error}"
                    );
                }
                if cli_link_enabled.is_some() {
                    let rollback = if old_setting.cli_link_enabled {
                        cli::ensure_locked(&app_handle).map(|_| ())
                    } else {
                        cli::remove_locked(&app_handle).map(|_| ())
                    };
                    if let Err(rollback_error) = rollback {
                        log::warn!("CLI integration rollback after setting save failed: {rollback_error}");
                    }
                }
                return Err(error);
            }
        };
        config::emit_staged_setting(&app_handle, &value);
        Ok(setting)
    })?;
    if zoom_factor.is_some() {
        for (label, window) in app_handle.webview_windows() {
            if let Err(error) = crate::desktop::zoom::apply_native_zoom(&window, setting.zoom_factor) {
                log::warn!("[zoom] window zoom was not applied ({label}): {error}");
            }
        }
    }
    // 关闭自动更新时立刻丢弃已下载的待安装包：否则用户退出前又打开开关，旧的
    // 安装包会在退出时被直接拉起安装（见 service::update::clear_pending_installer）。
    if auto_update == Some(false) {
        update::clear_pending_installer(&app_handle);
    }
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    let mut setting = setting;
    setting.active_profile = profile.clone();
    setting.port = crate::service::workflow::instances::scope_sync(profile, || {
        crate::service::workflow::instances::port(&app_handle)
    });
    Ok(setting)
}

/// 查询桌面应用是否已注册为随当前用户登录启动。
///
/// 系统启动项才是真实来源：用户可能在 Windows 任务管理器或其它平台的系统设置中
/// 改动它，因此不能用应用 store 中的布尔值代替实际状态。
#[tauri::command]
pub fn get_launch_on_login(app_handle: AppHandle) -> Result<bool, String> {
    crate::desktop::autostart::is_enabled(&app_handle)
}

/// 启用或移除桌面应用的系统登录启动项，并复查系统中的最终状态。
#[tauri::command]
pub fn set_launch_on_login(app_handle: AppHandle, enabled: bool) -> Result<bool, String> {
    crate::desktop::autostart::set_enabled(&app_handle, enabled)
}

/// 命令行集成状态（shim 文件与 PATH 注册情况）
#[tauri::command]
pub fn get_cli_link_status(app_handle: AppHandle) -> Result<cli::CliLinkStatus, String> {
    Ok(cli::get_status(&app_handle))
}

/// 工具链状态：实际解析路径、来源、兼容判断、接管开关与命令集成所有权。
#[tauri::command]
pub async fn get_toolchain_status(
    app_handle: AppHandle,
    scope: Option<String>,
) -> Result<crate::service::toolchain::ToolchainStatus, String> {
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        cli::with_cli_sync(|| {
            if let Err(error) = cli::sync_from_settings_locked(&handle) {
                log::warn!("toolchain sync on status refresh failed: {error}");
            }
            Ok(crate::service::toolchain::resolve(&handle, scope.as_deref()))
        })
    })
    .await
    .map_err(|error| format!("TOOLCHAIN_STATUS_FAILED: {error}"))?
}

/// 在 CLI 同步锁内提交工具链设置：先暂存新设置并应用 shim/PATH，成功后再广播；
/// 应用失败则恢复旧设置并尽量把资源回滚到旧状态。
fn apply_toolchain_setting_locked(
    app_handle: &AppHandle,
    scope: Option<String>,
    update: impl FnOnce(&mut config::Setting),
) -> Result<crate::service::toolchain::ToolchainStatus, String> {
    let old_setting = config::get_store_dat_setting(app_handle);
    let mut attempted = old_setting.clone();
    update(&mut attempted);
    let staged = config::stage_changed_setting_fields(app_handle, &old_setting, &attempted);
    let (_, value) = match staged {
        Ok(staged) => staged,
        Err(error) => {
            if let Err(rollback_error) =
                config::rollback_changed_setting_fields(app_handle, &old_setting, &attempted)
            {
                log::warn!("restoring toolchain setting after save failure failed: {rollback_error}");
            }
            return Err(error);
        }
    };
    if let Err(error) = cli::sync_from_settings_locked(app_handle) {
        if let Err(rollback_error) = config::rollback_changed_setting_fields(
            app_handle,
            &old_setting,
            &attempted,
        )
        {
            log::warn!("restoring toolchain setting after sync failure failed: {rollback_error}");
        }
        if let Err(rollback_error) = cli::sync_from_settings_locked(app_handle) {
            log::warn!("rolling back CLI resources after sync failure failed: {rollback_error}");
        }
        return Err(error);
    }
    config::emit_staged_setting(app_handle, &value);
    Ok(crate::service::toolchain::resolve(app_handle, scope.as_deref()))
}

/// 切换 Node/npm/pnpm 的接管开关；检测到用户兼容工具时禁止重新开启。
#[tauri::command]
pub async fn set_tool_takeover(
    app_handle: AppHandle,
    tool: String,
    enabled: bool,
) -> Result<crate::service::toolchain::ToolchainStatus, String> {
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        cli::with_cli_sync(|| {
            let current = crate::service::toolchain::resolve(&handle, None);
            let detected = match tool.as_str() {
                "node" => current.node.user_detected,
                "npm" => current.npm.user_detected,
                "pnpm" => current.pnpm.user_detected,
                _ => return Err(format!("TOOLCHAIN_TOOL_INVALID: {tool}")),
            };
            if detected {
                if enabled {
                    return Err(format!(
                        "TOOLCHAIN_SYSTEM_TAKEOVER: {tool} is already provided by the system"
                    ));
                }
                return Ok(current);
            }
            apply_toolchain_setting_locked(&handle, None, |setting| match tool.as_str() {
                "node" => setting.tool_takeover.node = enabled,
                "npm" => setting.tool_takeover.npm = enabled,
                "pnpm" => setting.tool_takeover.pnpm = enabled,
                _ => {}
            })
        })
    })
    .await
    .map_err(|error| format!("TOOLCHAIN_UPDATE_FAILED: {error}"))?
}

/// 切换工具链模式：自动 / 仅 DSH 使用自带运行时 / 始终使用 DSH 自带运行时。
#[tauri::command]
pub async fn set_toolchain_mode(
    app_handle: AppHandle,
    mode: String,
) -> Result<crate::service::toolchain::ToolchainStatus, String> {
    let normalized = config::normalize_toolchain_mode(&mode);
    if normalized != mode {
        return Err(format!("TOOLCHAIN_MODE_INVALID: {mode}"));
    }
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        cli::with_cli_sync(|| {
            apply_toolchain_setting_locked(&handle, None, |setting| {
                setting.toolchain_mode = normalized;
            })
        })
    })
    .await
    .map_err(|error| format!("TOOLCHAIN_UPDATE_FAILED: {error}"))?
}

/// 设置按任务/插件作用域（`default` 或档案/插件标识）的显式工具链覆盖。
#[tauri::command]
pub async fn set_toolchain_override(
    app_handle: AppHandle,
    scope: Option<String>,
    node: Option<String>,
    npm: Option<String>,
    pnpm: Option<String>,
) -> Result<crate::service::toolchain::ToolchainStatus, String> {
    let clean = |value: Option<String>| {
        value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    let override_setting = config::ToolchainOverrideSetting {
        node: clean(node),
        npm: clean(npm),
        pnpm: clean(pnpm),
    };
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        cli::with_cli_sync(|| {
            let update_scope = scope.clone();
            apply_toolchain_setting_locked(&handle, scope, |setting| {
                crate::service::toolchain::apply_override_selection(
                    setting,
                    update_scope.as_deref(),
                    &override_setting,
                );
            })
        })
    })
    .await
    .map_err(|error| format!("TOOLCHAIN_UPDATE_FAILED: {error}"))?
}

/// 清理 DSH 内部持久 PATH 条目（仅删除有所有权记录的条目），返回剩余差异。
#[tauri::command]
pub async fn cleanup_toolchain_path(app_handle: AppHandle) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || cli::cleanup_persistent_path(&app_handle))
        .await
        .map_err(|error| format!("TOOLCHAIN_CLEANUP_FAILED: {error}"))?
}

/// 完整撤销本机命令集成与工具链接管；用户命令保留，重启后不恢复接管。
#[tauri::command]
pub async fn revoke_toolchain(
    app_handle: AppHandle,
) -> Result<crate::service::toolchain::ToolchainStatus, String> {
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        cli::with_cli_sync(|| {
            cli::revoke_locked(&handle)?;
            Ok(crate::service::toolchain::resolve(&handle, None))
        })
    })
    .await
    .map_err(|error| format!("TOOLCHAIN_REVOKE_FAILED: {error}"))?
}

/// 保存界面语言偏好。
///
/// 落盘统一存完整资源 id（`zh-CN` / `en-US` / `ko-KR` / `ru-RU` / `ar-SA`）：页面注入、
/// 壳层菜单与 `locale.preference` 都从这一份值派生，短码在任意一端补全都会让
/// 另一端拿到不一致的形态。未知语言回落默认值，不写入非法值。
#[tauri::command]
pub fn set_language(app_handle: AppHandle, lang: String) {
    let normalized = config::i18n::normalize_language(&lang)
        .unwrap_or(config::i18n::DEFAULT_LANGUAGE)
        .to_string();
    config::update_store_dat_setting(&app_handle, |setting| {
        setting.language.clone_from(&normalized);
        setting.language_explicit = true;
    });
    config::i18n::set_language(config::i18n::lang_from_setting(&normalized));
    #[cfg(target_os = "macos")]
    if let Err(error) = crate::desktop::builder::install_macos_menu(&app_handle) {
        log::warn!("[menu] failed to refresh macOS menu language: {error}");
    }
}

/// 切换侧边栏（布局状态保存在前端，保留该命令以对齐参考实现）
#[tauri::command]
pub async fn toggle_sidebar() -> Result<bool, String> {
    Ok(true)
}

/// 用当前保存的代理地址向更新源发一次真实请求，返回连通性结果
#[tauri::command]
pub async fn test_proxy(app_handle: AppHandle) -> Result<config::proxy::ProxyTestResult, String> {
    Ok(config::proxy::test(
        &config::get_store_dat_setting(&app_handle).proxy_url,
        config::PROXY_TEST_URL,
        config::PROXY_TEST_TIMEOUT,
    )
    .await)
}

/// 当前 dsh 主题偏好（light/dark/system），用于让桌面外壳跟随内嵌页面主题
#[tauri::command]
pub fn get_dsh_theme(app_handle: AppHandle) -> config::DshTheme {
    config::get_dsh_theme(&app_handle)
}

/// Linux 下是否强制 Electron 走 X11（Wayland 下透明置顶窗口不可用）
#[tauri::command]
pub fn get_force_xwayland(app: AppHandle) -> bool {
    cfg!(target_os = "linux") && config::get_store_dat_setting(&app).force_xwayland
}

/// 切换强制 X11 开关（仅 Linux 支持）
#[tauri::command]
pub fn set_force_xwayland(app: AppHandle, enabled: bool) -> Result<bool, String> {
    if !cfg!(target_os = "linux") {
        return Err("FORCE_XWAYLAND_UNSUPPORTED: only Linux supports Electron X11 mode".into());
    }
    Ok(config::update_store_dat_setting(&app, |setting| {
        setting.force_xwayland = enabled;
    })
    .force_xwayland)
}
