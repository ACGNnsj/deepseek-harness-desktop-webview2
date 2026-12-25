//! shim 落盘：生成标记识别、悬空符号链接处理、用户文件保留、按外部解析方的
//! 代码页编码（cmd 用系统代码页、ps1 用带 BOM 的 UTF-8）与写入编排。

use crate::app_services::{ensure_services};
use crate::AppHandle;
use crate::config;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::Runtime;
#[cfg(windows)]
use super::SHIM_PS1_NAME;
#[cfg(not(windows))]
#[allow(unused_imports)] // debug 构建 dsh shim 不写入；测试仍引用
use super::build::{build_node_sh_shim, build_sh_shim};
#[allow(unused_imports)] // 构建函数在 debug 构建/异平台下由 cfg 裁剪，测试仍引用
use super::build::{
    ShimPaths, build_cmd_shim, build_node_cmd_shim, build_npm_cmd_shim,
    build_npx_cmd_shim, build_pnpm_cmd_shim, build_pnpm_ps1_shim, build_pnpm_sh_shim,
    build_ps1_shim,
};
#[cfg(windows)]
use super::build::{build_console_preload, build_npm_ps1_shim, build_npx_ps1_shim};
#[cfg(windows)]
use super::{
    CONSOLE_PRELOAD_NAME, NODE_SHIM_CMD_NAME, NPM_SHIM_CMD_NAME, NPM_SHIM_PS1_NAME,
    NPX_SHIM_CMD_NAME, NPX_SHIM_PS1_NAME, PNPM_SHIM_CMD_NAME, PNPM_SHIM_PS1_NAME, SHIM_CMD_NAME,
};
#[cfg(not(windows))]
use super::{NODE_SHIM_SH_NAME, PNPM_SHIM_SH_NAME, SHIM_SH_NAME};
/// 生成的 shim 自带的可识别标记（首行注释）。用于区分"本应用生成的 shim"
/// 与"用户自行放置的同名文件"。读文件只读该标记行，避免误删用户自有文件。
const GENERATED_MARKER: &str = "DeepSeek Harness Desktop - ";
/// 目标路径已存在且不是本应用生成的 shim（即用户手动放置的 `dsh`/`pnpm`）。
///
/// 此时绝不覆盖，保留用户文件，避免"安装后清空了之前手动安装的工具"。
fn is_foreign_file(path: &Path) -> bool {
    !is_generated_shim(path)
}
/// 路径是否为悬空符号链接（链接本身存在，但指向的目标不存在）。
///
/// 官方 dsh 安装器会在 `~/.local/bin/dsh -> ~/.dsh/source/current/bin/dsh` 留下
/// 符号链接；当 `current` 指向的目录被移动/删除后链接即悬空。此时
/// `Path::exists()` 跟随链接返回 `false`，但直接 `fs::write` 会沿链接打开目标
/// 并在其父目录缺失时报 `No such file or directory (os error 2)`——必须先把
/// 已失效的链接本身移除，才能按"文件不存在"正常写入。
fn is_dangling_symlink(path: &Path) -> bool {
    match path.symlink_metadata() {
        Ok(meta) => meta.file_type().is_symlink() && !path.exists(),
        Err(_) => false,
    }
}
/// 判断路径是否为本应用生成的 shim（生成标记出现在文件头部固定位置）。
///
/// 用于在本地 dsh 探测中区分"本应用 shim"与"用户自行放置的同名文件"：
/// 前者应被排除（它转发到捆绑 dsh，不构成用户本地核心），后者应被识别。
///
/// 标记只在前两行匹配：所有生成的 shim 都在头部第一行（cmd 是 @echo off
/// 后的第二行）写 #/rem DeepSeek Harness Desktop - ...；用户文件即使正文
/// 提到同样的短语（如 README 引用）也不应被误判为本应用 shim。
pub fn is_generated_shim(path: &Path) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes)
            .lines()
            .take(2)
            .any(|line| line.contains(GENERATED_MARKER)),
        Err(_) => false,
    }
}
/// shim 落盘编码。
///
/// cmd.exe 按控制台代码页（中文 Windows 为 936）读取 `.cmd`，PowerShell 5.1 只认
/// 带 BOM 的 UTF-8 `.ps1`。此前一律写 UTF-8：一旦烘焙进内容的绝对路径含非 ASCII
/// （用户名 `小蔡`、含中文的安装目录），`if exist "%PNPM_BIN%"` 判定就落空，shim
/// 走 `:no_pnpm` 以退出码 1 结束，`dsh plugin add` 随之失败并让 Harness 启动停在
/// `INTERNAL_PLUGIN_INSTALL_FAILED: PREINSTALL_FAILED`（重试走同一条 preinstall，
/// 因此永远无法恢复）。纯 ASCII 内容保持原字节，行为完全不变。
fn encode_shim(target: &Path, content: &str) -> Vec<u8> {
    #[cfg(not(windows))]
    let _ = target;
    if content.is_ascii() {
        return content.as_bytes().to_vec();
    }
    #[cfg(windows)]
    match target.extension().and_then(|ext| ext.to_str()) {
        Some("cmd") | Some("bat") => {
            if let Some(bytes) =
                crate::utils::encode_multibyte(content, crate::utils::console_code_page())
            {
                return bytes;
            }
            log::warn!(
                "Shim {target:?} contains characters the console code page cannot represent; \
                 falling back to utf-8, its baked paths will not resolve"
            );
        }
        Some("ps1") => {
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(content.as_bytes());
            return bytes;
        }
        _ => {}
    }
    content.as_bytes().to_vec()
}
/// 写入单个 shim 文件，处理目标已存在时的三种情形：
///
/// 1. 悬空符号链接（用户/官方安装器残留、目标已失效）→ 移除链接后正常写入；
/// 2. 已存在且非本应用生成（用户手动放置的 `dsh`/`pnpm`）→ 跳过，保留用户文件；
/// 3. 其余（不存在，或本应用生成的 shim）→ 直接写入/覆盖。
///
/// 返回是否真的落盘：保留用户文件时为 false，调用方据此决定是否依赖该文件
/// （如隐藏控制台预载）。
fn write_shim_file(target: &Path, content: &str) -> Result<bool, String> {
    if is_dangling_symlink(target) {
        log::warn!(
            "Removing dangling symlink {:?} before writing shim (its target is gone)",
            target
        );
        fs::remove_file(target).map_err(|e| {
            format!(
                "SHIM_REMOVE_LINK_FAILED: remove dangling symlink {} failed: {e}",
                target.display()
            )
        })?;
    }
    if target.exists() && is_foreign_file(target) {
        log::warn!(
            "Skipping shim write to {:?}: an existing user file is preserved",
            target
        );
        return Ok(false);
    }
    let bytes = encode_shim(target, content);
    write_shim_file_atomic(target, &bytes)?;
    Ok(true)
}
static SHIM_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
fn shim_temp_path(target: &Path) -> PathBuf {
    let sequence = SHIM_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "shim".to_string());
    target.with_file_name(format!(
        ".{name}.{}.{sequence}.{nanos}.tmp",
        std::process::id()
    ))
}
fn write_shim_file_atomic_with(
    target: &Path,
    write_temp: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let temp = shim_temp_path(target);
    let result = write_temp(&temp).and_then(|()| replace_shim_file(&temp, target));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
fn write_shim_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    write_shim_file_atomic_with(target, |temp| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    })
    .map_err(|e| format!("SHIM_WRITE_FAILED: write {} failed: {e}", target.display()))
}
#[cfg(not(windows))]
fn replace_shim_file(temp: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(temp, target)
}
#[cfg(windows)]
fn replace_shim_file(temp: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }
    let temp = wide(temp);
    let target = wide(target);
    // nosemgrep
    let moved = unsafe {
        MoveFileExW(
            temp.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn remove_owned_shim(bin_dir: &Path, name: &str) -> Result<bool, String> {
    let target = bin_dir.join(name);
    if is_dangling_symlink(&target) {
        let ownership = super::super::ownership::read_ownership(bin_dir);
        if !ownership.shims.contains_key(name) {
            super::super::ownership::record_diff(
                bin_dir,
                format!(
                    "{} is a dangling symlink without a DSH ownership record; left untouched",
                    target.display()
                ),
            );
            return Ok(false);
        }
        fs::remove_file(&target).map_err(|e| {
            format!(
                "SHIM_REMOVE_FAILED: remove dangling symlink {} failed: {e}",
                target.display()
            )
        })?;
        super::super::ownership::clear_shim_record(bin_dir, name)?;
        return Ok(true);
    }
    if !target.is_file() || is_foreign_file(&target) {
        return Ok(false);
    }
    if !is_generated_shim(&target) {
        return Ok(false);
    }
    let ownership = super::super::ownership::read_ownership(bin_dir);
    if let Some(record) = ownership.shims.get(name)
        && let Ok(bytes) = fs::read(&target)
        && super::super::ownership::sha256_hex(&bytes) != record.sha256
    {
        super::super::ownership::record_diff(
            bin_dir,
            format!(
                "{} was modified after DSH created it; left untouched",
                target.display()
            ),
        );
        return Ok(false);
    }
    fs::remove_file(&target)
        .map_err(|e| format!("SHIM_REMOVE_FAILED: remove {} failed: {e}", target.display()))?;
    super::super::ownership::clear_shim_record(bin_dir, name)?;
    Ok(true)
}
/// 写入 shim 并提交 ownership 记录：写入前核对已登记哈希以保留真实用户修改；
/// ownership 提交失败时把文件恢复为写入前的字节，避免残留半提交内容。
fn write_registered_shim(
    bin_dir: &Path,
    target: &Path,
    content: &str,
    name: &str,
    tool: &str,
    recorded_target: Option<&Path>,
) -> Result<bool, String> {
    if is_dangling_symlink(target) {
        let ownership = super::super::ownership::read_ownership(bin_dir);
        if !ownership.shims.contains_key(name) {
            super::super::ownership::record_diff(
                bin_dir,
                format!(
                    "{} is a dangling symlink without a DSH ownership record; left untouched",
                    target.display()
                ),
            );
            return Ok(false);
        }
    }
    if target.exists() && is_foreign_file(target) {
        super::super::ownership::record_diff(
            bin_dir,
            format!(
                "{} is owned by another program; DSH did not overwrite it",
                target.display()
            ),
        );
        return Ok(false);
    }
    if target.exists() {
        let ownership = super::super::ownership::read_ownership(bin_dir);
        if let Some(record) = ownership.shims.get(name)
            && let Ok(bytes) = fs::read(target)
            && super::super::ownership::sha256_hex(&bytes) != record.sha256
        {
            super::super::ownership::record_diff(
                bin_dir,
                format!(
                    "{} was modified after DSH created it; DSH did not overwrite it",
                    target.display()
                ),
            );
            return Ok(false);
        }
    }
    let previous = if target.is_file() && !is_dangling_symlink(target) {
        Some(
            fs::read(target)
                .map_err(|e| format!("SHIM_READ_FAILED: read {} failed: {e}", target.display()))?,
        )
    } else {
        None
    };
    match write_shim_file(target, content) {
        Ok(true) => {}
        Ok(false) => {
            super::super::ownership::record_diff(
                bin_dir,
                format!(
                    "{} is owned by another program; DSH did not overwrite it",
                    target.display()
                ),
            );
            return Ok(false);
        }
        Err(error) => {
            restore_previous_shim(target, &previous);
            return Err(error);
        }
    }
    let bytes = encode_shim(target, content);
    if let Err(error) =
        super::super::ownership::record_shim(bin_dir, name, tool, recorded_target, &bytes)
    {
        restore_previous_shim(target, &previous);
        return Err(error);
    }
    Ok(true)
}
fn restore_previous_shim(target: &Path, previous: &Option<Vec<u8>>) {
    let restore = match previous {
        Some(previous) => fs::write(target, previous),
        None => match fs::remove_file(target) {
            Ok(()) => Ok(()),
            Err(remove_error) if remove_error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(remove_error) => Err(remove_error),
        },
    };
    if let Err(restore_error) = restore {
        log::error!(
            "failed to restore shim {} after write/ownership failure: {restore_error}",
            target.display()
        );
    }
}
/// 主 `dsh` shim 路径下是否保留了用户自行安装的同名文件（用于状态展示）。
pub fn user_dsh_preserved(bin_dir: &Path) -> bool {
    let path = {
        #[cfg(windows)]
        {
            bin_dir.join(SHIM_CMD_NAME)
        }
        #[cfg(not(windows))]
        {
            bin_dir.join(SHIM_SH_NAME)
        }
    };
    path.is_file() && is_foreign_file(&path)
}
/// shim 生成时烘焙的依赖路径：按依赖映射表解析，可能指向 AppData 之外的任意
/// 位置（如安装目录的 `resources/*` 捆绑副本）。
pub fn shim_paths<R: Runtime>(
    app_handle: &AppHandle<R>,
    bin_dir: &Path,
) -> Result<ShimPaths, String> {
    // 运行时只有一个：随包 Electron（Node 模式）。若取不到就整体失败——
    // 烘焙一个不存在的路径只会让 shim 在用户终端里静默失效。
    let node_bin = config::node_executable(app_handle)?;
    // issue #1530 / #1731：系统信任库开关只下发给认识它的运行时（不认识会让 node
    // 以 bad option 拒绝启动），并且只落在各 shim 自己 node 的 argv 上，不经
    // NODE_OPTIONS 泄漏给 pnpm 派生的 lifecycle 子进程。
    let system_ca = config::proxy::node_path_supports_system_ca(
        &ensure_services(app_handle).caches,
        &node_bin,
    );
    // 本机有版本兼容的原生 Node 时优先用它（issue #1739）：Electron 是 GUI 镜像、
    // 没有控制台，工具树不该落在它上面。
    #[cfg(windows)]
    let user_node = super::super::path::find_user_node(bin_dir);
    #[cfg(not(windows))]
    let user_node: Option<PathBuf> = {
        let _ = bin_dir;
        None
    };
    let toolchain = crate::service::toolchain::resolve(app_handle, None);
    let tool_node = toolchain
        .node
        .path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let npm_cli = toolchain
        .npm
        .path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let pnpm_cli = toolchain
        .pnpm
        .path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let pnpm_native = toolchain.pnpm.native && pnpm_cli.is_some();
    let tool_node_electron = toolchain.node.source == crate::service::toolchain::ToolSource::Bundled;
    Ok(ShimPaths {
        node_bin,
        tool_node,
        tool_node_electron,
        npm_cli,
        pnpm_cli,
        pnpm_native,
        npm_candidates: toolchain
            .npm
            .candidates_checked
            .iter()
            .map(|candidate| candidate.path.clone())
            .collect(),
        pnpm_candidates: toolchain
            .pnpm
            .candidates_checked
            .iter()
            .map(|candidate| candidate.path.clone())
            .collect(),
        node_takeover: toolchain.node.takeover_enabled,
        npm_takeover: toolchain.npm.takeover_enabled,
        pnpm_takeover: toolchain.pnpm.takeover_enabled,
        dsh_bin: config::get_dsh_binary_path(app_handle),
        pnpm_bin: config::get_pnpm_binary_path(app_handle),
        bundled_git_dir: bundled_git_dir(app_handle),
        system_ca,
        user_node,
        hide_console: false,
    })
}
/// 捆绑 MinGit 的 `cmd` 目录（系统 Git 缺 HTTPS helper 时由 shim 注入 PATH）。
#[cfg(windows)]
fn bundled_git_dir<R: Runtime>(app_handle: &AppHandle<R>) -> Option<PathBuf> {
    config::get_mingit_binary_path(app_handle)
        .parent()
        .map(Path::to_path_buf)
}
#[cfg(not(windows))]
fn bundled_git_dir<R: Runtime>(_app_handle: &AppHandle<R>) -> Option<PathBuf> {
    None
}
/// 将 shim 文件写入 bin 目录；目标已存在但非本应用生成的同名文件时跳过（保留）。
/// 目标为悬空符号链接时先移除链接再写入（链接目标已失效，保留只会让写入
/// 报 ENOENT）。
///
/// 覆盖式仅针对本应用生成的 shim（自愈时内容与当前安装一致）；用户手动放置的
/// 同名 `dsh`/`pnpm` 一律保留不动，避免覆盖用户自己的安装与配置。
pub fn write_shims<R: Runtime>(
    app_handle: &AppHandle<R>,
    bin_dir: &Path,
) -> Result<Vec<String>, String> {
    let paths = shim_paths(app_handle, bin_dir)?;
    write_shims_at(bin_dir, &paths, &config::get_dsh_data_path(app_handle))
}
/// [`write_shims`] 的可注入版本：路径由调用方给定。
///
/// 生产入口从 `ElectronClient` 解析运行时，而单元测试没有该状态；测试需要验证
/// 「落盘编排是否接线」，因此把路径解析与落盘拆开。
pub fn write_shims_at(
    bin_dir: &Path,
    paths: &ShimPaths,
    dsh_home: &Path,
) -> Result<Vec<String>, String> {
    fs::create_dir_all(bin_dir)
        .map_err(|e| format!("SHIM_MKDIR_FAILED: create bin dir failed: {e}"))?;
    super::super::ownership::clear_diffs(bin_dir);
    let mut written = Vec::new();

    if config::asar_ancestor(&paths.dsh_bin).is_some() {
        crate::service::core::prepare_native_bridge(bin_dir)?;
    }

    // Electron 是 GUI 镜像、进程没有控制台（issue #1739）：给它的进程补一条隐藏
    // 控制台，pnpm 的 shell 调用与 .cmd 垫片逐级继承，不再各建可见窗口。
    #[allow(unused_mut)]
    let mut owned_paths = paths.clone();
    #[cfg(windows)]
    {
        let preload_content = build_console_preload(&owned_paths);
        let preload_path = bin_dir.join(CONSOLE_PRELOAD_NAME);
        if write_registered_shim(
            bin_dir,
            &preload_path,
            &preload_content,
            CONSOLE_PRELOAD_NAME,
            "dsh",
            None,
        )? {
            owned_paths.hide_console = true;
        }
    }
    let paths = &owned_paths;

    #[allow(unused_macros)]
    macro_rules! write_owned {
        ($name:expr, $tool:expr, $target:expr, $content:expr) => {{
            let name = $name;
            let content = $content;
            let target_path = bin_dir.join(name);
            if write_registered_shim(
                bin_dir,
                &target_path,
                &content,
                name,
                $tool,
                Some($target),
            )? {
                written.push(name.to_string());
            }
        }};
    }

    macro_rules! write_tool_shim {
        ($enabled:expr, $name:expr, $tool:expr, $target:expr, $content:expr) => {{
            let name = $name;
            let path = bin_dir.join(name);
            if $enabled {
                let content = $content;
                if write_registered_shim(
                    bin_dir,
                    &path,
                    &content,
                    name,
                    $tool,
                    Some($target),
                )? {
                    written.push(name.to_string());
                }
            } else if remove_owned_shim(bin_dir, name)? {
                log::info!("removed DSH-owned shim {} (takeover inactive)", path.display());
            }
        }};
    }

    #[cfg(not(debug_assertions))]
    {
        #[cfg(windows)]
        {
            write_owned!(
                SHIM_CMD_NAME,
                "dsh",
                paths.dsh_bin.as_path(),
                build_cmd_shim(paths, dsh_home)
            );
            write_owned!(
                SHIM_PS1_NAME,
                "dsh",
                paths.dsh_bin.as_path(),
                build_ps1_shim(paths, dsh_home)
            );
        }
        #[cfg(not(windows))]
        {
            write_owned!(
                SHIM_SH_NAME,
                "dsh",
                paths.dsh_bin.as_path(),
                build_sh_shim(paths, dsh_home)
            );
        }
    }
    #[cfg(debug_assertions)]
    {
        let _ = dsh_home;
        log::debug!("debug build: skip dsh shim write (shared user state kept for release)");
    }

    #[cfg(windows)]
    {
        write_tool_shim!(
            paths.node_takeover,
            NODE_SHIM_CMD_NAME,
            "node",
            paths.tool_node_bin(),
            build_node_cmd_shim(paths)
        );
        write_tool_shim!(
            paths.pnpm_takeover,
            PNPM_SHIM_CMD_NAME,
            "pnpm",
            paths.pnpm_cli.as_deref().unwrap_or(&paths.pnpm_bin),
            build_pnpm_cmd_shim(paths)
        );
        write_tool_shim!(
            paths.pnpm_takeover,
            PNPM_SHIM_PS1_NAME,
            "pnpm",
            paths.pnpm_cli.as_deref().unwrap_or(&paths.pnpm_bin),
            build_pnpm_ps1_shim(paths)
        );
        write_tool_shim!(
            paths.npm_takeover,
            NPX_SHIM_CMD_NAME,
            "npm",
            paths.npm_cli.as_deref().unwrap_or(&paths.node_bin),
            build_npx_cmd_shim(paths)
        );
        write_tool_shim!(
            paths.npm_takeover,
            NPX_SHIM_PS1_NAME,
            "npm",
            paths.npm_cli.as_deref().unwrap_or(&paths.node_bin),
            build_npx_ps1_shim(paths)
        );
        write_tool_shim!(
            paths.npm_takeover,
            NPM_SHIM_CMD_NAME,
            "npm",
            paths.npm_cli.as_deref().unwrap_or(&paths.node_bin),
            build_npm_cmd_shim(paths)
        );
        write_tool_shim!(
            paths.npm_takeover,
            NPM_SHIM_PS1_NAME,
            "npm",
            paths.npm_cli.as_deref().unwrap_or(&paths.node_bin),
            build_npm_ps1_shim(paths)
        );
    }
    #[cfg(not(windows))]
    {
        write_tool_shim!(
            paths.node_takeover,
            NODE_SHIM_SH_NAME,
            "node",
            paths.tool_node_bin(),
            build_node_sh_shim(paths)
        );
        write_tool_shim!(
            paths.pnpm_takeover,
            PNPM_SHIM_SH_NAME,
            "pnpm",
            paths.pnpm_cli.as_deref().unwrap_or(&paths.pnpm_bin),
            build_pnpm_sh_shim(paths)
        );
    }
    Ok(written)
}
/// 内部插件安装专用 pnpm shim 的路径：固定落在应用 bin 目录下的独立子目录，
/// 因此不依赖用户是否开启 pnpm takeover，也不会把 pnpm 抢到用户终端里。
pub fn internal_pnpm_shim_dir<R: Runtime>(app_handle: &AppHandle<R>) -> PathBuf {
    super::super::get_bin_dir(app_handle).join(super::INTERNAL_PNPM_SHIM_DIR_NAME)
}
/// 内部插件安装专用 pnpm shim 的路径表：始终直指随包 Electron 与 bundled pnpm，
/// 不经过工具链探测结果，避免用户 pnpm 目录/环境把实际安装带回代理。
fn internal_pnpm_shim_paths<R: Runtime>(app_handle: &AppHandle<R>) -> Result<ShimPaths, String> {
    let node_bin = config::node_executable(app_handle)?;
    let system_ca = config::proxy::node_path_supports_system_ca(
        &ensure_services(app_handle).caches,
        &node_bin,
    );
    Ok(ShimPaths {
        node_bin,
        tool_node: None,
        tool_node_electron: false,
        npm_cli: None,
        pnpm_cli: None,
        pnpm_native: false,
        npm_candidates: Vec::new(),
        pnpm_candidates: Vec::new(),
        node_takeover: false,
        npm_takeover: false,
        pnpm_takeover: false,
        dsh_bin: config::get_dsh_binary_path(app_handle),
        pnpm_bin: config::get_pnpm_binary_path(app_handle),
        bundled_git_dir: bundled_git_dir(app_handle),
        system_ca,
        user_node: None,
        hide_console: false,
    })
}
/// 写入内部插件安装专用 pnpm shim；返回实际生成的文件名。
pub fn write_internal_pnpm_shim_at(
    shim_dir: &Path,
    paths: &ShimPaths,
) -> Result<Vec<String>, String> {
    fs::create_dir_all(shim_dir)
        .map_err(|e| format!("INTERNAL_SHIM_MKDIR_FAILED: create shim dir failed: {e}"))?;
    let mut written = Vec::new();

    #[cfg(windows)]
    let owned_paths = {
        let mut owned = paths.clone();
        let preload_path = shim_dir.join(CONSOLE_PRELOAD_NAME);
        if write_shim_file(&preload_path, &build_console_preload(&owned))? {
            owned.hide_console = true;
        }
        owned
    };
    #[cfg(not(windows))]
    let owned_paths = paths.clone();

    #[cfg(windows)]
    {
        for (name, content) in [
            (PNPM_SHIM_CMD_NAME, build_pnpm_cmd_shim(&owned_paths)),
            (PNPM_SHIM_PS1_NAME, build_pnpm_ps1_shim(&owned_paths)),
        ] {
            let target = shim_dir.join(name);
            if !write_shim_file(&target, &content)? {
                return Err(format!(
                    "INTERNAL_SHIM_FOREIGN_FILE: {} exists and is not generated by DSH",
                    target.display()
                ));
            }
            written.push(name.to_string());
        }
    }
    #[cfg(not(windows))]
    {
        let target = shim_dir.join(PNPM_SHIM_SH_NAME);
        if !write_shim_file(&target, &build_pnpm_sh_shim(&owned_paths))? {
            return Err(format!(
                "INTERNAL_SHIM_FOREIGN_FILE: {} exists and is not generated by DSH",
                target.display()
            ));
        }
        written.push(PNPM_SHIM_SH_NAME.to_string());
    }
    Ok(written)
}
/// 确保内部插件安装专用 pnpm shim 存在并与当前 bundled pnpm / Electron 路径一致。
pub fn ensure_internal_pnpm_shims<R: Runtime>(
    app_handle: &AppHandle<R>,
) -> Result<(PathBuf, Vec<String>), String> {
    let shim_dir = internal_pnpm_shim_dir(app_handle);
    let paths = internal_pnpm_shim_paths(app_handle)?;
    let written = write_internal_pnpm_shim_at(&shim_dir, &paths)?;
    Ok((shim_dir, written))
}
/// 公共 bin 目录中由 DSH 生成且可执行的 pnpm shim 所在目录；外来文件不可信。
pub fn trusted_public_pnpm_shim_dir<R: Runtime>(app_handle: &AppHandle<R>) -> Option<PathBuf> {
    let bin_dir = super::super::get_bin_dir(app_handle);
    trusted_pnpm_shim_dir(&bin_dir).then_some(bin_dir)
}
fn trusted_pnpm_shim_dir(bin_dir: &Path) -> bool {
    #[cfg(windows)]
    {
        [PNPM_SHIM_CMD_NAME, PNPM_SHIM_PS1_NAME].iter().all(|name| {
            let path = bin_dir.join(name);
            path.is_file() && is_generated_shim(&path)
        })
    }
    #[cfg(not(windows))]
    {
        let path = bin_dir.join(PNPM_SHIM_SH_NAME);
        path.is_file()
            && is_generated_shim(&path)
            && path
                .metadata()
                .map(|metadata| {
                    use std::os::unix::fs::PermissionsExt;
                    metadata.permissions().mode() & 0o111 != 0
                })
                .unwrap_or(false)
    }
}
/// [`write_shims_at`] 的逆操作：删除本应用写入 bin 目录的全部 shim。
///
/// 关闭命令行集成后必须连 `node` 启动器一起删（issue #1486）：残留的 `node.cmd`
/// 仍会让用户终端与其它应用解析到随包 Electron。文件清单两边共用同一组常量，
/// 写入/删除始终成对。
///
/// 只删除本应用生成的文件：`~/.local/bin/node` 也可能是用户自装的运行时，
/// 写入侧既然会保留它们，删除侧就必须同样跳过。
pub fn remove_shims(bin_dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let names: &[&str] = &[
        SHIM_CMD_NAME,
        SHIM_PS1_NAME,
        CONSOLE_PRELOAD_NAME,
        NODE_SHIM_CMD_NAME,
        PNPM_SHIM_CMD_NAME,
        PNPM_SHIM_PS1_NAME,
        NPX_SHIM_CMD_NAME,
        NPX_SHIM_PS1_NAME,
        NPM_SHIM_CMD_NAME,
        NPM_SHIM_PS1_NAME,
    ];
    #[cfg(not(windows))]
    let names: &[&str] = &[SHIM_SH_NAME, NODE_SHIM_SH_NAME, PNPM_SHIM_SH_NAME];
    let mut failure = None;
    for name in names {
        if let Err(error) = remove_owned_shim(bin_dir, name)
            && failure.is_none()
        {
            failure = Some(error);
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
