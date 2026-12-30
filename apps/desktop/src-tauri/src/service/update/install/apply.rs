use super::*;

/// 校验已规范化的安装包路径确实位于 updates 目录内（防 `..`、符号链接、路径穿越）。
///
/// 拆成纯函数便于单测：路径判定是安全边界，必须能在不进文件系统/不起 Tauri 的
/// 情况下断言（见 tests）。
pub(super) fn ensure_within_updates_dir(
    canonical: &std::path::Path,
    updates_real: &std::path::Path,
) -> Result<(), String> {
    // `Path::starts_with` 只按组件前缀比较、不做归一化：`updates/../evil.exe` 会被
    // 判为位于 `updates` 下。调用方已 canonicalize（不含 `..`），这里再显式拒绝
    // `..` 组件，避免将来有人拿未归一的路径调用它而绕过目录边界。
    let has_parent_dir = canonical
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir));
    if has_parent_dir || !canonical.starts_with(updates_real) {
        log::error!(
            "Rejecting installer outside updates dir: {} (root {})",
            canonical.display(),
            updates_real.display()
        );
        return Err(
            "UPDATE_PATH_REJECTED: installer path is outside updates directory".to_string(),
        );
    }
    Ok(())
}

pub(in crate::service::update) struct PreparedInstaller {
    staged: tempfile::TempPath,
    #[cfg(target_os = "linux")]
    running_appimage: Option<PathBuf>,
}

/// 校验缓存并准备系统处理器或 AppImage 替换所需的临时文件，完成后才停服。
///
/// 安全边界：任意路径、绝对/相对遍历、`..`、指向目录外的符号链接都会拒绝，
/// 避免被伪装的 frame 或插件利用去执行任意文件。
pub(in crate::service::update) fn prepare_installer(
    app_handle: &AppHandle,
    path: &str,
) -> Result<PreparedInstaller, String> {
    ensure_self_updatable()?;
    let updates_dir = updates_dir(app_handle)?;
    let p = std::path::Path::new(path);
    if !p.exists() || !p.is_file() {
        return Err(format!("UPDATE_NOT_FOUND: {path}"));
    }
    // 规范化后必须仍在 updates 目录内。用 `dunce::canonicalize`（std
    // `fs::canonicalize`）——它返回的路径不带 Windows `\\?\` verbatim 前缀，
    // `starts_with` 与日志展示更一致。
    let canonical = dunce::canonicalize(p).map_err(|e| format!("UPDATE_OPEN: {e}"))?;
    let updates_real = dunce::canonicalize(&updates_dir).map_err(|e| format!("UPDATE_DIR: {e}"))?;
    ensure_within_updates_dir(&canonical, &updates_real)?;
    let digest = read_installer_digest(&canonical)?;
    // 便携镜像在原目录暂存，发布时原子替换用户实际启动的文件（issue #1410）。
    #[cfg(target_os = "linux")]
    let running_appimage = if is_appimage(&canonical) {
        Some(running_appimage().ok_or(
            "UPDATE_MEDIA_UNSUPPORTED: portable image cannot replace this install",
        )?)
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let running_path = running_appimage.as_deref();
    #[cfg(not(target_os = "linux"))]
    let running_path: Option<&Path> = None;
    let staging_dir = match running_path {
        Some(path) => path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf(),
        None => {
            let dir = updates_real.join(HANDOFF_DIR);
            std::fs::create_dir_all(&dir).map_err(|e| format!("UPDATE_FILE: {e}"))?;
            if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
                return Err("UPDATE_FILE: invalid installer handoff directory".into());
            }
            dir
        }
    };
    let staged = stage_verified_installer(&canonical, &digest, &staging_dir)?;
    Ok(PreparedInstaller {
        staged,
        #[cfg(target_os = "linux")]
        running_appimage,
    })
}

/// 是否是 AppImage 安装包（Linux 便携格式，自带运行时可执行）。
#[cfg(target_os = "linux")]
pub(super) fn is_appimage(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("AppImage"))
}

/// 把下载好的新镜像覆盖到用户启动时使用的那个 AppImage 上（issue #1410）。
///
/// 同目录原子替换保留桌面条目指向的路径，且不会在原路径留下写了一半的镜像。
#[cfg(target_os = "linux")]
pub(super) fn replace_running_appimage(target: &Path, staged: tempfile::TempPath) -> Result<(), String> {
    staged.persist(target).map_err(|error| {
        format!(
            "UPDATE_MEDIA_UNSUPPORTED: cannot replace {}: {error}",
            target.display()
        )
    })?;
    log::info!("Replaced running AppImage {}", target.display());
    Ok(())
}

/// 安装包对应的 MIME 类型（用于解析桌面默认处理器），只认 /deb/rpm。
#[cfg(target_os = "linux")]
pub(super) fn installer_mime(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "deb" => Some("application/vnd.debian.binary-package"),
        "rpm" => Some("application/x-rpm"),
        _ => None,
    }
}

/// 桌面条目的下探层数上限（id 是相对 `applications/` 的路径，理论上可嵌套任意层，
/// 实际发行版最多到 `vendor/` 一级，留 4 层足够且不会无界遍历）。
#[cfg(target_os = "linux")]
pub(super) const MAX_DESKTOP_ENTRY_DEPTH: usize = 4;

/// 桌面条目搜索目录：`$XDG_DATA_HOME/applications` + `$XDG_DATA_DIRS/applications`。
///
/// 纯函数（环境值由调用方传入），空串按 XDG 规范等同未设置：`XDG_DATA_HOME` 空
/// 则退回 `$HOME/.local/share`，`XDG_DATA_DIRS` 空则退回
/// `/usr/local/share:/usr/share`，否则会把系统 applications 目录整个漏掉。
#[cfg(target_os = "linux")]
pub(super) fn applications_dirs_from(
    data_home: Option<&std::ffi::OsStr>,
    data_dirs: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    match data_home.filter(|value| !value.is_empty()) {
        Some(dir) => roots.push(PathBuf::from(dir)),
        None => {
            if let Some(home) = home.filter(|value| !value.is_empty()) {
                roots.push(PathBuf::from(home).join(".local/share"));
            }
        }
    }
    let data_dirs = data_dirs
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    roots.extend(
        data_dirs
            .split(':')
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from),
    );
    roots
        .into_iter()
        .map(|dir| dir.join("applications"))
        .collect()
}

/// 当前进程环境下的桌面条目搜索目录。
#[cfg(target_os = "linux")]
pub(super) fn applications_dirs() -> Vec<PathBuf> {
    applications_dirs_from(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("XDG_DATA_DIRS").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// 按目录顺序查找桌面条目。
///
/// 桌面条目的 id 是相对 `applications/` 的路径把 `/` 换成 `-`（`foo/bar.desktop`
/// 的 id 是 `foo-bar.desktop`），所以要逐层下探并按推导出的 id 比对；同一 id 命中
/// 多个时先命中的层更浅，正合「浅路径优先」的规范约定。
#[cfg(target_os = "linux")]
pub(super) fn find_desktop_entry(id: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if id.contains('/') || id.contains("..") {
        return None;
    }
    dirs.iter().find_map(|dir| find_entry_in_dir(id, dir))
}

/// 在单个 applications 目录内按层序（浅层优先）查找指定 id 的条目。
#[cfg(target_os = "linux")]
pub(super) fn find_entry_in_dir(id: &str, dir: &std::path::Path) -> Option<PathBuf> {
    let mut level = vec![(dir.to_path_buf(), String::new())];
    for _ in 0..MAX_DESKTOP_ENTRY_DEPTH {
        let mut next = Vec::new();
        for (current, prefix) in level {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                else {
                    continue;
                };
                if path.is_dir() {
                    next.push((path, format!("{prefix}{name}-")));
                } else if format!("{prefix}{name}") == id {
                    return Some(path);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    None
}

/// 当前 MIME 类型的默认处理器 id（`xdg-mime query default`）。
#[cfg(target_os = "linux")]
pub(super) fn default_handler_id(mime: &str) -> Option<String> {
    let output = std::process::Command::new("xdg-mime")
        .args(["query", "default", mime])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// 按空白切分 `Exec`，双引号成组、反斜杠转义。
///
/// 切分结果直接作为 argv 交给系统调用，不经 shell 二次解释，因此引号与转义
/// 只需还原为字面量。
#[cfg(target_os = "linux")]
pub(super) fn split_exec(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// 解析 `.desktop` 的 `[Desktop Entry]` 段：返回 `Exec` 参数与是否需要终端。
///
/// 只认主段，`[Desktop Action …]` 等其它段里的 `Exec` 不参与（动作不是文件处理器）。
#[cfg(target_os = "linux")]
pub(super) fn parse_desktop_entry(text: &str) -> Option<(Vec<String>, bool)> {
    let mut group = String::new();
    let mut exec = None;
    let mut terminal = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            group = line[1..line.len() - 1].to_string();
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }
        if let Some(value) = line.strip_prefix("Exec=") {
            exec = Some(split_exec(value));
        } else if let Some(value) = line.strip_prefix("Terminal=") {
            terminal = value.trim().eq_ignore_ascii_case("true");
        }
    }
    Some((exec?, terminal))
}

/// 展开 `Exec` 字段码：首个 `%f/%F/%u/%U` 换成安装包路径，其余字段码丢弃；
/// 完全不含文件码时按处理器惯例追加路径。
#[cfg(target_os = "linux")]
pub(super) fn exec_with_file(tokens: &[String], file: &str) -> Vec<String> {
    let mut used = false;
    let mut command = Vec::with_capacity(tokens.len() + 1);
    for token in tokens {
        let mut expanded = String::new();
        let mut chars = token.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                expanded.push(ch);
                continue;
            }
            match chars.next() {
                Some('%') => expanded.push('%'),
                Some(code) if "fFuU".contains(code) => {
                    if !used {
                        expanded.push_str(file);
                        used = true;
                    }
                }
                Some(_) => {}
                None => expanded.push('%'),
            }
        }
        if !expanded.is_empty() {
            command.push(expanded);
        }
    }
    if !used {
        command.push(file.to_string());
    }
    command
}

/// 处理器程序是否真实存在且可执行（含 `/` 的按路径判断，裸名按 `PATH` 查找）。
///
/// 桌面条目可能指向已被卸载的程序（处理器卸了、条目还在），此时 `sh` 会以 127
/// 退出，而 spawn 本身是成功的——不先验一遍就会吞掉失败、让上层错过兜底。
#[cfg(target_os = "linux")]
pub(super) fn resolves_to_executable(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &std::path::Path| {
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if program.contains('/') {
        return executable(std::path::Path::new(program));
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| executable(&dir.join(program)))
    })
}

/// 由一个等待子进程的 shell 启动处理器：`/bin/sh -c '"$@"' sh <命令…>`。
///
/// 返回的句柄可丢弃：子进程独立存活，丢弃只表示本进程不再回收它。
#[cfg(target_os = "linux")]
pub(super) fn spawn_waited_handler(command: &[String]) -> Result<std::process::Child, String> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| "UPDATE_OPEN: empty handler command".to_string())?;
    if !resolves_to_executable(program) {
        return Err(format!("UPDATE_OPEN: handler program not found: {program}"));
    }
    let mut child = std::process::Command::new("/bin/sh");
    child
        .arg("-c")
        .arg(r#""$@""#)
        .arg("sh")
        .arg(program)
        .args(args)
        .stdin(std::process::Stdio::null());
    child.spawn().map_err(|e| format!("UPDATE_OPEN: {e}"))
}

/// 用系统默认处理器打开安装包，并保证处理器始终有活着的父进程。
///
/// `xdg-open`（opener 插件底层 `open::that_detached` 的 double-fork + `setsid`）
/// 启动处理器后立即退出，处理器被 init 收养（`PPID=1`）；而处理器（GDebi 等）的
/// 安装按钮会 `exec` `pkexec`，pkexec 在 `getppid()==1` 时拒绝运行，表现为
/// 「点了安装、窗口直接消失、什么都没装上」（issue #865）。这里自行解析默认
/// 处理器的 `Exec` 并交由一个等待子进程的 shell 启动：「对话框立即更新」路径下
/// 该 shell 是本进程的子进程，「退出时自动打开」路径下它被 init 收养但仍在等待，
/// 两条路径下处理器的父进程都活着，提权因此可用。
#[cfg(target_os = "linux")]
pub(super) fn open_with_system_handler(file: &std::path::Path) -> Result<(), String> {
    let mime = installer_mime(file)
        .ok_or_else(|| "UPDATE_OPEN: unsupported installer type".to_string())?;
    let id =
        default_handler_id(mime).ok_or_else(|| "UPDATE_OPEN: no default handler".to_string())?;
    let entry = find_desktop_entry(&id, &applications_dirs())
        .ok_or_else(|| format!("UPDATE_OPEN: desktop entry not found: {id}"))?;
    let text = std::fs::read_to_string(&entry).map_err(|e| format!("UPDATE_OPEN: {e}"))?;
    let (exec, terminal) = parse_desktop_entry(&text)
        .ok_or_else(|| format!("UPDATE_OPEN: no Exec in {}", entry.display()))?;
    if terminal {
        return Err(format!("UPDATE_OPEN: handler needs a terminal: {id}"));
    }
    let command = exec_with_file(&exec, &file.to_string_lossy());
    spawn_waited_handler(&command).map(|_| ())
}

pub(super) fn stage_verified_installer(
    path: &Path,
    digest: &str,
    staging_dir: &Path,
) -> Result<tempfile::TempPath, String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .ok_or("UPDATE_FILE: installer has no file extension")?;
    // 交接名带上目标版本，`prune_expired_handoffs` 才能在升级完成后按版本立即
    // 回收副本；文件名解析不出版本时退回原名格式，由保留期与数量上限兜底。
    let version = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(installer_file_version);
    let prefix = match version.as_ref() {
        Some(version) => format!("{HANDOFF_PREFIX}{version}-"),
        None => HANDOFF_PREFIX.to_owned(),
    };
    let mut staged = tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(&format!(".{extension}"))
        .tempfile_in(staging_dir)
        .map_err(|e| format!("UPDATE_FILE: {e}"))?;
    let mut source = std::fs::File::open(path)
        .map_err(|e| format!("UPDATE_CACHE_UNVERIFIED: cannot open installer: {e}"))?;
    std::io::copy(&mut source, staged.as_file_mut()).map_err(|e| format!("UPDATE_FILE: {e}"))?;
    verify_installer_sha256(staged.path(), digest)
        .map_err(|e| format!("UPDATE_CACHE_UNVERIFIED: {e}"))?;
    #[cfg(unix)]
    ensure_installer_executable(staged.path())?;
    Ok(staged.into_temp_path())
}

/// 将已验证的暂存安装包交给系统处理器，或发布并启动新的 AppImage。
///
/// **调用方必须先停 Harness**（见 [`stop_for_installer`](crate::service::workflow::stop_for_installer)）：
/// 安装器会强杀桌面端进程，桌面端先消失就没人回收 Harness 子进程，它变成孤儿继续
/// 占用配置端口，更新后的新实例会撞上 EADDRINUSE。两条调用路径各自完成停服：
/// 「对话框立即更新」用 async 的 `workflow::stop`（要更新状态），「退出时自动更新」
/// 用同步的 `stop_for_installer`（退出路径没有 async 运行时可用）。停止动作不放在
/// 这里，是为了让每条路径都能按自己的时序等待端口释放。
pub(in crate::service::update) fn open_installer_now(
    app_handle: &AppHandle,
    installer: PreparedInstaller,
) -> Result<(), String> {
    log::info!("Opening desktop installer: {}", installer.staged.display());
    // Linux：AppImage 自带运行时，直接执行；xdg-open 依赖桌面注册的 MIME
    // 处理器，COSMIC 等未注册的环境会静默失败（open::that_detached 只检查
    // 进程是否 spawn 成功，看不到 xdg-open 的退出码）。
    #[cfg(target_os = "linux")]
    if let Some(running) = installer.running_appimage {
        replace_running_appimage(&running, installer.staged)?;
        let mut command = std::process::Command::new(&running);
        crate::config::apply_dsh_home_env(&mut command);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("UPDATE_OPEN: {e}"))?;
        return Ok(());
    }

    // .deb/.rpm 仍交给系统默认处理器（软件中心 / 包管理器），但由本进程启动，
    // 让处理器有活着的父进程，否则其提权按钮会被 pkexec 的孤儿检查拒绝
    // （issue #865）。处理器解析失败时退回 opener 的分离式交接：至少能打开。
    // 处理器可能在本进程退出后读取文件；更新检查会按保留期清理成功交付的副本。
    let handoff = installer
        .staged
        .keep()
        .map_err(|e| format!("UPDATE_FILE: {e}"))?;
    #[cfg(target_os = "linux")]
    match open_with_system_handler(&handoff) {
        Ok(()) => return Ok(()),
        Err(error) => log::warn!("UPDATE_OPEN: system handler launch failed: {error}"),
    }

    let result = app_handle
        .opener()
        .open_path(handoff.to_string_lossy(), None::<&str>)
        .map_err(|e| format!("UPDATE_OPEN: {e}"));
    if result.is_err() {
        let _ = std::fs::remove_file(handoff);
    }
    result
}

/// 打开安装包：交给系统默认处理器（Windows 会触发 UAC 执行安装器）。
pub async fn open_installer(app_handle: &AppHandle, path: String) -> Result<(), String> {
    if !super::super::version::supports_stable_updates(&app_handle.config().identifier) {
        return Err(
            "UPDATE_CHANNEL_UNSUPPORTED: nightly builds do not install stable updates".into(),
        );
    }
    let services = ensure_services(&app_handle);
    let _transition = workflow::acquire_core_transition(&services.workflow).await?;
    let preparation_handle = app_handle.clone();
    let installer =
        tokio::task::spawn_blocking(move || prepare_installer(&preparation_handle, &path))
            .await
            .map_err(|e| format!("UPDATE_FILE: failed to prepare installer: {e}"))??;
    #[cfg(target_os = "linux")]
    let replaces_appimage = installer.running_appimage.is_some();
    for ctx in workflow::instances::all_contexts() {
        if workflow::has_owned_process(&ctx) {
            workflow::stop(&ctx, app_handle.clone()).await?;
        }
    }
    open_installer_now(app_handle, installer)?;
    // 安装包已交给系统 → 清除「待安装」标记，避免退出应用时重复拉起安装器。
    super::super::pending::set(app_handle, None);

    // Linux AppImage 安装包就是新版本本体，且与当前实例共用单实例 D-Bus 锁：
    // 当前实例不退出时，新进程会转发激活后立即退出（表现为「打开安装包」无效）。
    // 释放单实例名并退出，让已拉起的新版本接管；.deb/.rpm 由包管理器处理，
    // 无需结束当前实例。
    #[cfg(target_os = "linux")]
    if replaces_appimage {
        release_appimage_instance(app_handle).await?;
        app_handle.exit(0);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) async fn release_appimage_instance<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
) -> Result<(), String> {
    let app_handle = app_handle.clone();
    // issue #1347：Linux 单实例锁的 D-Bus 释放会阻塞，不能嵌套在 async 命令的 Tokio 运行时中。
    tauri::async_runtime::spawn_blocking(move || {
        tauri_plugin_single_instance::destroy(&app_handle);
    })
    .await
    .map_err(|error| format!("UPDATE_OPEN: failed to release single-instance lock: {error}"))
}
