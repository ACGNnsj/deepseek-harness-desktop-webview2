            env.insert(
                "DSH_TOOLCHAIN_PNPM_NATIVE".to_string(),
                if self.pnpm.native { "1" } else { "0" }.to_string(),
            );
        }
        for (name, tool) in [
            ("NODE", &self.node),
            ("NPM", &self.npm),
            ("PNPM", &self.pnpm),
        ] {
            env.insert(
                format!("DSH_TOOLCHAIN_{name}_SOURCE"),
                tool.source.as_str().to_string(),
            );
            env.insert(
                format!("DSH_TOOLCHAIN_{name}_COMPATIBLE"),
                if tool.compatible { "1" } else { "0" }.to_string(),
            );
            if let Some(version) = &tool.version {
                env.insert(format!("DSH_TOOLCHAIN_{name}_VERSION"), version.clone());
            }
        }
        if let Ok(json) = serde_json::to_string(self) {
            env.insert("DSH_TOOLCHAIN".to_string(), json);
        }
        env
    }
}

fn normalize_abs(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn same_path(a: &Path, b: &Path) -> bool {
    let a = dunce::simplified(&normalize_abs(a)).to_string_lossy().to_string();
    let b = dunce::simplified(&normalize_abs(b)).to_string_lossy().to_string();
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

fn cli_wrapper_dir(cli: &Path, tool: &str) -> Option<PathBuf> {
    let parent = cli.parent()?;
    let mut candidates = vec![parent.to_path_buf()];
    if let Some(prefix) = parent
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        candidates.push(prefix.to_path_buf());
    }
    let names: &[String] = &if cfg!(windows) {
        vec![format!("{tool}.cmd"), format!("{tool}.exe"), format!("{tool}.bat")]
    } else {
        vec![tool.to_string()]
    };
    candidates
        .into_iter()
        .find(|dir| names.iter().any(|name| dir.join(name).is_file()))
}

pub(crate) fn path_is_in_dir(path: &Path, dir: &Path) -> bool {
    let path = normalize_abs(path);
    let dir = normalize_abs(dir);
    if cfg!(windows) {
        let path_text = path.to_string_lossy().to_lowercase();
        let dir_text = dir
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase();
        path_text == dir_text || path_text.starts_with(&format!("{dir_text}\\"))
    } else {
        path.starts_with(&dir)
    }
}

pub(crate) fn skip_dir(path: &Path, bin_dir: &Path) -> bool {
    same_path(path, bin_dir) || path.as_os_str().is_empty()
}

pub(crate) fn user_path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

fn merge_override(
    base: &ToolchainOverrideSetting,
    overlay: &ToolchainOverrideSetting,
    env: &ToolchainOverrideSetting,
) -> ToolchainOverrideSetting {
    ToolchainOverrideSetting {
        node: env
            .node
            .clone()
            .or_else(|| overlay.node.clone())
            .or_else(|| base.node.clone()),
        npm: env
            .npm
            .clone()
            .or_else(|| overlay.npm.clone())
            .or_else(|| base.npm.clone()),
        pnpm: env
            .pnpm
            .clone()
            .or_else(|| overlay.pnpm.clone())
            .or_else(|| base.pnpm.clone()),
    }
}

fn env_override(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn inputs_for<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    scope: Option<&str>,
) -> ToolchainInputs {
    let setting = config::get_store_dat_setting(app_handle);
    let bin_dir = crate::service::cli::get_bin_dir(app_handle);
    let default_override = setting
        .toolchain_overrides
        .get("default")
        .cloned()
        .unwrap_or_default();
    let scoped_override = scope
        .and_then(|scope| setting.toolchain_overrides.get(scope))
        .cloned()
        .unwrap_or_default();
    let env_overrides = ToolchainOverrideSetting {
        node: env_override("DSH_TOOLCHAIN_OVERRIDE_NODE"),
        npm: env_override("DSH_TOOLCHAIN_OVERRIDE_NPM"),
        pnpm: env_override("DSH_TOOLCHAIN_OVERRIDE_PNPM"),
    };
    let override_setting = merge_override(&default_override, &scoped_override, &env_overrides);
    let bundled_node = config::node_executable(app_handle)
        .ok()
        .filter(|path| path.is_file());
    let bundled_npm_cli = config::get_bundled_npm_cli_path(app_handle);
    let bundled_pnpm_cli = Some(config::get_pnpm_binary_path(app_handle))
        .filter(|path| path.is_file());
    ToolchainInputs {
        mode: config::normalize_toolchain_mode(&setting.toolchain_mode),
        bin_dir,
        path_dirs: user_path_dirs(),
        home_dir: config::user_home_dir(),
        override_setting,
        selected: setting.toolchain_selected.clone(),
        takeover: setting.tool_takeover.clone(),
        bundled_node,
        bundled_npm_cli,
        bundled_pnpm_cli,
        bundled_node_version: {
            let version = config::get_active_node_version(app_handle);
            (!version.is_empty()).then_some(version)
        },
        bundled_npm_version: None,
        bundled_pnpm_version: None,
    }
}

/// 本机 PATH 上兼容的用户 Node 与伴随 npm CLI（都来自用户环境时才返回）。
pub fn local_user_toolchain<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
) -> Option<(PathBuf, PathBuf)> {
    let inputs = inputs_for(app_handle, None);
    let (node, npm) = detect_user_toolchain(&inputs, &SystemProbe);
    Some((node?.0, npm?.0))
}

/// 解析当前工具链并附带本机命令集成的所有权状态。
pub fn resolve<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    scope: Option<&str>,
) -> ToolchainStatus {
    let inputs = inputs_for(app_handle, scope);
    let probe = SystemProbe;
    let mut status = resolve_with_probe(&inputs, &probe);
    let cli_status = crate::service::cli::get_status(app_handle);
    let ownership = crate::service::cli::ownership_status(app_handle);
    status.modified_local_commands =
        ownership.modified || cli_status.shim_exists || cli_status.path_registered;
    status.bin_dir = cli_status.bin_dir;
    status.cli_link_enabled = cli_status.enabled;
    status.path_registered = cli_status.path_registered;
    status.managed_commands = ownership.managed_commands;
    status.last_applied_at = ownership.last_applied_at.clone();
    status.migration_diffs = ownership.diffs;
    for tool in [&mut status.node, &mut status.npm, &mut status.pnpm] {
        tool.last_effective_at = ownership.last_applied_at.clone();
    }
    status
}

/// 在给定子进程环境上叠加选定工具链与受控 PATH。
pub fn apply_to_env<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    scope: Option<&str>,
    envs: &mut HashMap<String, String>,
) -> ToolchainStatus {
    let status = resolve(app_handle, scope);
    for (key, value) in status.structured_env() {
        envs.insert(key, value);
    }
    if let Some(node) = status.node.path.as_deref().map(Path::new) {
        let node_dir = node.parent().map(Path::to_path_buf);
        if let Some(node_dir) = node_dir {
            let mut paths = vec![node_dir];
            for (cli, tool) in [
                (status.npm_cli.as_deref(), "npm"),
                (status.pnpm_cli.as_deref(), "pnpm"),
            ] {
                if let Some(dir) = cli.map(Path::new).and_then(|cli| cli_wrapper_dir(cli, tool))
                    && !paths.iter().any(|existing| same_path(existing, &dir))
                {
                    paths.push(dir);
                }
            }
            let existing = envs
                .get("PATH")
                .map(PathBuf::from)
                .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                .unwrap_or_else(|| std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect());
            for dir in existing {
                if !paths.iter().any(|existing| same_path(existing, &dir)) {
                    paths.push(dir);
                }
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                envs.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
            }
        }
    }
    status
}

pub fn apply_override_selection(
    setting: &mut config::Setting,
    scope: Option<&str>,
    override_setting: &ToolchainOverrideSetting,
) {
    if let Some(scope) = scope {
        setting
            .toolchain_overrides
            .insert(scope.to_string(), override_setting.clone());
    } else if override_setting.node.is_some()
        || override_setting.npm.is_some()
        || override_setting.pnpm.is_some()
    {
        setting
            .toolchain_overrides
            .insert("default".to_string(), override_setting.clone());
    }
    let is_global = scope.is_none() || scope == Some("default");
    if is_global {
        if override_setting.node.is_some() {
            setting.toolchain_selected.node = override_setting.node.clone();
        }
        if override_setting.npm.is_some() {
            setting.toolchain_selected.npm = override_setting.npm.clone();
        }
        if override_setting.pnpm.is_some() {
            setting.toolchain_selected.pnpm = override_setting.pnpm.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::apply_override_selection;
    use crate::config::{Setting, ToolchainOverrideSetting};

    #[test]
    fn scoped_override_does_not_overwrite_global_selected_tools() {
        let mut setting = Setting::default();
        let scoped = ToolchainOverrideSetting {
            node: Some("D:\\profile-node\\node.exe".into()),
            npm: None,
            pnpm: None,
        };
        apply_override_selection(&mut setting, Some("profile-demo"), &scoped);
        assert_eq!(setting.toolchain_selected.node, None);
        assert!(setting.toolchain_overrides.contains_key("profile-demo"));

        let global = ToolchainOverrideSetting {
            node: None,
            npm: Some("D:\\global\\npm-cli.js".into()),
            pnpm: None,
        };
        apply_override_selection(&mut setting, Some("default"), &global);
        assert_eq!(setting.toolchain_selected.npm.as_deref(), Some("D:\\global\\npm-cli.js"));
        assert!(setting.toolchain_overrides.contains_key("default"));
    }
}
