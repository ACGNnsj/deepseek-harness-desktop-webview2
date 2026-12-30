use super::*;

pub(super) fn output_tail(stdout: &[u8], stderr: &[u8]) -> String {
    let mut lines: Vec<String> = stdout
        .iter()
        .chain(stderr)
        .copied()
        .collect::<Vec<u8>>()
        .split(|byte| *byte == b'\n')
        .map(|line| String::from_utf8_lossy(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() > 12 {
        lines = lines.split_off(lines.len() - 12);
    }
    lines.join(" | ")
}

pub(super) fn is_asar_core(dir: &Path) -> bool {
    config::core_archive_in(dir).is_some()
}

pub(super) fn node_shim_root(dir: &Path) -> Result<std::path::PathBuf, String> {
    dir.canonicalize()
        .ok()
        .and_then(|install_dir| {
            install_dir
                .ancestors()
                .skip(1)
                .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.is_dir())
                .map(Path::to_path_buf)
        })
        .ok_or_else(|| "CORE_INSTALL_NODE_SHIM_FAILED: install dir has no parent".to_string())
}

pub(super) fn create_node_shim(program: &Path, root: &Path) -> Result<tempfile::TempDir, String> {
    let dir = tempfile::Builder::new()
        .prefix("dsh-core-node-shim-")
        .tempdir_in(root)
        .map_err(|error| format!("CORE_INSTALL_NODE_SHIM_FAILED: {error}"))?;
    #[cfg(windows)]
    {
        let program = program.to_string_lossy().replace('%', "%%");
        let script = format!("@echo off\r\n\"{program}\" %*\r\n");
        std::fs::write(dir.path().join("node.cmd"), script)
            .map_err(|error| format!("CORE_INSTALL_NODE_SHIM_FAILED: {error}"))?;
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let escaped = program.to_string_lossy().replace('\'', "'\\''");
        let script = format!("#!/bin/sh\nexec '{escaped}' \"$@\"\n");
        let shim = dir.path().join("node");
        std::fs::write(&shim, script)
            .map_err(|error| format!("CORE_INSTALL_NODE_SHIM_FAILED: {error}"))?;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("CORE_INSTALL_NODE_SHIM_FAILED: {error}"))?;
    }
    Ok(dir)
}

pub async fn install_into(
    app: &AppHandle,
    dir: &Path,
    version: &str,
    tracker: &mut download::ProgressTracker<'_, tauri::Wry>,
    site: PkgInstallSite<'_>,
) -> Result<(), String> {
    let registry = npm::registry_base(app);
    install_into_with_registry(app, dir, version, tracker, &registry, site).await
}

pub(crate) async fn install_into_with_registry(
    app: &AppHandle,
    dir: &Path,
    version: &str,
    tracker: &mut download::ProgressTracker<'_, tauri::Wry>,
    registry: &str,
    site: PkgInstallSite<'_>,
) -> Result<(), String> {
    if is_asar_core(dir) {
        return Err(format!(
            "CORE_INSTALL_CONFLICT: {} already holds an asar core",
            dir.display()
        ));
    }
    if directory_core_uses_pkg() {
        return install_pkg_directory_into(app, dir, version, tracker, site).await;
    }
    let compatible_node =
        crate::service::cli::find_user_node(&crate::service::cli::get_bin_dir(app));
    let node = compatible_node
        .clone()
        .or_else(|| crate::service::workflow::node_executable(app).ok())
        .ok_or_else(|| "NODE_EXECUTABLE_MISSING: node runtime was not found".to_string())?;
    let bundled_pnpm = config::get_pnpm_binary_path(app);
    let (program, prefix) = if bundled_pnpm.is_file() {
        (node.clone(), Some(bundled_pnpm))
    } else if let Some(user_pnpm) = crate::service::cli::find_user_pnpm(app) {
        (user_pnpm, None)
    } else {
        return Err("PNPM_MISSING: pnpm is required to install the core".to_string());
    };
    let setup_dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&setup_dir)
            .map_err(|error| format!("CORE_INSTALL_DIR_FAILED: {error}"))?;
        let manifest = setup_dir.join(config::DSH_MANIFEST_RELATIVE);
        if !manifest.is_file() {
            std::fs::write(&manifest, "{\"name\":\"dsh-core\",\"private\":true}\n")
                .map_err(|error| format!("CORE_INSTALL_DIR_FAILED: {error}"))?;
        }
        let workspace = setup_dir.join("pnpm-workspace.yaml");
        if !workspace.is_file() {
            std::fs::write(&workspace, ALLOW_BUILDS)
                .map_err(|error| format!("CORE_INSTALL_DIR_FAILED: {error}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|error| format!("CORE_INSTALL_DIR_FAILED: {error}"))??;

    let spec = format!("{}@{}", config::DSH_NPM_NAME, version);
    tracker.start_phase("install", &format!("Installing Harness core {version}"));
    tracker.update(
        10.0,
        format!("pnpm add {spec}"),
        format!("pnpm add {spec} in {}", dir.display()),
    );

    let proxy_setting = config::get_store_dat_setting(app);
    let proxy_env = config::proxy::proxy_child_env(&proxy_setting.proxy_url);
    let mut command = Command::new(&program);
    if let Some(pnpm) = &prefix {
        command.arg(pnpm);
    }
    command
        .arg("add")
        .arg(&spec)
        .arg("--config.confirmModulesPurge=false")
        .arg("--reporter=append-only")
        .current_dir(dir)
        .env("ELECTRON_RUN_AS_NODE", "1")
        .env("npm_config_registry", registry)
        .env("pnpm_config_registry", registry)
        .env_remove("NODE_OPTIONS");
    // pnpm 11 在 Windows 上用 cmd 跑包生命周期时，byline 会包住子进程 stdout 并
    // 抛 "readStream must be readable"（CI 上稳定复现，本地无法复现）。改走 pnpm
    // 自带的 shell 模拟器，生命周期仍由 pnpm 执行，但不再经过该 spawn 路径。
    #[cfg(windows)]
    command.arg("--config.shell-emulator=true");
    for (key, value) in proxy_env {
        command.env(key, value);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);

    let log_path = dir.join(".core-install.log");
    let log_file = std::fs::File::create(&log_path)
        .map_err(|error| format!("CORE_INSTALL_LOG_FAILED: {error}"))?;
    let log_err = log_file
        .try_clone()
        .map_err(|error| format!("CORE_INSTALL_LOG_FAILED: {error}"))?;
    let shim = match node_shim_root(dir).and_then(|root| create_node_shim(&node, &root)) {
        Ok(shim) => Some(shim),
        Err(error) if compatible_node.is_some() => {
            log::warn!("core install node shim unavailable, using system node directly: {error}");
            None
        }
        Err(error) => return Err(error),
    };
    if let Some(path) = std::env::var_os("PATH") {
        let mut entries = Vec::new();
        if let Some(shim) = &shim {
            entries.push(shim.path().to_path_buf());
        }
        if let Some(parent) = program.parent() {
            entries.push(parent.to_path_buf());
        }
        entries.extend(std::env::split_paths(&path));
        if let Ok(joined) = std::env::join_paths(entries) {
            command.env("PATH", joined);
        }
    }
    // 把 pnpm 输出落到核心目录内的临时日志，失败时读回尾部作为错误详情。
    // stdin 必须是可读管道：pnpm 11 的包生命周期会给 process.stdin 建行流，
    // Windows 上 NUL 设备不是可读流，会直接报 "readStream must be readable"。
    log::info!(
        "core install: program={} node={} comspec={:?}",
        program.display(),
        node.display(),
        std::env::var_os("COMSPEC")
    );
    // pnpm 生命周期子进程的 spawn 失败会被它的流包装吞掉，只剩 ENOTCONN；
    // 先用同样的 stdio 直接起一次 cmd，把真实的系统错误暴露在日志里。
    #[cfg(windows)]
    {
        match Command::new(std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd".into()))
            .args(["/d", "/s", "/c", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .output()
            .await
        {
            Ok(output) => log::info!("core install preflight: cmd {:?}", output.status),
            Err(error) => log::warn!("core install preflight failed: {error}"),
        }
    }
    let status_result = async {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn()?;
        drop(child.stdin.take());
        child.wait().await
    }
    .await;
    if let Some(shim) = shim
        && let Err(error) = shim.close()
    {
        log::warn!("CORE_INSTALL_NODE_SHIM_CLEANUP_FAILED: {error}");
    }
    let status = match status_result {
        Ok(status) => status,
        Err(error) => {
            let _ = std::fs::remove_file(&log_path);
            return Err(format!("CORE_INSTALL_FAILED: {error}"));
        }
    };
    let output = std::fs::read(&log_path).unwrap_or_default();
    let _ = std::fs::remove_file(&log_path);
    if !status.success() {
        log::warn!(
            "CORE_INSTALL_PNPM_LOG:\n{}",
            String::from_utf8_lossy(&output)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .rev()
                .take(60)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        );
        return Err(format!(
            "CORE_INSTALL_FAILED: {}",
            output_tail(&output, b"")
        ));
    }

    tracker.update(90.0, format!("Core {version} installed"), String::default());
    if !config::core_entry_exists(&ensure_services(app).caches.catalogs,
        &config::dsh_binary_at(dir, app)) {
        return Err(format!(
            "CORE_INSTALL_INCOMPLETE: {version} installed without a runnable entry"
        ));
    }
    tracker.end_phase();
    Ok(())
}

pub async fn resolve_target(app: &AppHandle, target: Option<&str>) -> Result<String, String> {
    if let Some(version) = target {
        return Ok(version.to_string());
    }
    if directory_core_uses_pkg() {
        let info = download::fetch_latest_dsh_pkg_info(app).await?;
        return download::parse_version_from_tag(&info.tag).ok_or_else(|| {
            "CORE_VERSION_UNAVAILABLE: latest pkg release tag has no version".to_string()
        });
    }
    if let Some(latest) = npm::fetch_latest(app).await? {
        return Ok(latest);
    }
    let versions = npm::fetch_versions(app).await?;
    versions
        .into_iter()
        .find(|version| !npm::is_preview_version(version))
        .ok_or_else(|| {
            "CORE_VERSION_UNAVAILABLE: npm registry lists no installable core".to_string()
        })
}

