//! 系统浏览器唤起、剪贴板链接复制、前台放权与文件管理器定位。

use crate::bridge::error::IpcError;
use crate::config;
use crate::AppHandle;
use tauri_plugin_opener::OpenerExt;

/// 在系统浏览器中打开带当前有效登录令牌的 Harness 界面
#[tauri::command]
#[specta::specta]
pub async fn open_in_browser(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    ensure_local_login_document(&app_handle, window.label())?;
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    let url = crate::service::workflow::auth::login_url(&ctx, &app_handle)?;
    app_handle
        .opener()
        .open_url(url, None::<&str>)
        .map_err(|error| IpcError::from(error.to_string()))
}

/// 把当前有效的 Harness 登录链接复制到剪贴板，令牌不经过页面脚本
#[tauri::command]
#[specta::specta]
pub async fn copy_login_link(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    copy_login_link_for_window(&app_handle, window.label())
        .await
        .map_err(IpcError::from_legacy)
}

pub(super) fn local_document_allowed(remote: bool) -> Result<(), String> {
    if remote {
        return Err(
            "LOGIN_LINK_LOCAL_ONLY: the login link belongs to the local desktop document".into(),
        );
    }
    Ok(())
}

pub(super) fn ensure_local_login_document<R: tauri::Runtime>(
    app_handle: &crate::AppHandle<R>,
    window_label: &str,
) -> Result<(), String> {
    local_document_allowed(
        crate::desktop::window::remote_shell_state(app_handle, window_label).is_some(),
    )
}

pub(crate) async fn copy_login_link_for_window<R: tauri::Runtime>(
    app_handle: &crate::AppHandle<R>,
    window_label: &str,
) -> Result<(), String> {
    ensure_local_login_document(app_handle, window_label)?;
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(app_handle, window_label);
    let url = crate::service::workflow::auth::login_url(&ctx, app_handle)?;
    crate::desktop::clipboard::write_protected_clipboard_text(url, app_handle).await
}

/// 复制 Harness 服务地址到剪贴板
///
/// 走 `bridge::clipboard::write_clipboard_text`（原生 X11 由持久所有者持有，
/// 其它环境使用惰性短期句柄），规避 Wayland 合成器不支持 data-control 时
/// 长生命周期单例剪贴板导致的崩溃/挂死（同「复制日志」）。
#[tauri::command]
#[specta::specta]
pub async fn copy_service_url(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    let url = config::get_dsh_service_url(ctx.port(&app_handle));
    crate::bridge::write_clipboard_text(app_handle.clone(), url).await
}


/// 「打开方式」请求发出前让出前台激活权（issue #1346 的前置一半）。
///
/// 时机关键：必须在页面发 `POST /api/open-in-app/open` 之前调用——此时 DSH 正是
/// 前台进程，`AllowSetForegroundWindow(ASFW_ANY)` 合法地把激活权移交给接下来由
/// Core spawn 的目标应用（VS Code/Cursor/终端等），它们随即能合法置顶，不再被
/// DSH 窗口压住、也不必等请求返回。非 Windows 平台为空操作。
/// 放权故意无条件且短时：目标进程此时尚未知晓（Core 还没 spawn），只能先行移交；
/// 系统在下一个窗口成为前台时自然失效，不会长期敞开。
///
/// 调用方守卫与 `open_in_app` 相同：只接受壳内嵌的本地 Harness guest
/// （label 形如 `harness-N`）或已认证的 hosted shell。
#[tauri::command]
#[specta::specta]
pub fn allow_foreground_window(
    webview: crate::Webview,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let is_remote = crate::desktop::window::remote_shell_state(
        &app_handle,
        webview.window().label(),
    )
    .is_some();
    let shell_or_guest = webview.label().starts_with("harness-")
        || crate::desktop::window::require_shell(&webview).is_ok();
    if !open_in_app_source_allowed(shell_or_guest, is_remote) {
        return Err(format!("OPEN_IN_APP_REJECTED: {}", webview.label()).into());
    }
    allow_any_foreground();
    Ok(())
}

#[cfg(windows)]
fn allow_any_foreground() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: 仅移交一次前台激活许可（单参数整数常量调用），不涉及内存/句柄所有权。
    // nosemgrep
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

#[cfg(not(windows))]
fn allow_any_foreground() {}

/// 「打开方式」受理成功后的守卫端点（issue #1346 的后置一半）。
///
/// 目标程序由 Core 按用户选择的 appId 拉起；前台放权已在请求发出前由
/// `allow_foreground_window` 完成，目标窗口能合法置顶到 DSH 之上，壳不再
/// 做任何动作（旧实现同步 `open_path` 重开默认程序、再无条件 `minimize()`
/// 收起主窗口，既误开程序又破坏分屏对照场景，均已删除）。只有 Core 受理
/// 成功才会调到本命令，失败时页面保留窗口与错误。
///
/// 只接受壳内嵌的本地 Harness guest（label 形如 `harness-N`）或已认证的 hosted shell。
/// 远程窗口的 webview label 与所属窗口同名，注入脚本在远端也没有可调的 IPC。
#[tauri::command]
#[specta::specta]
pub async fn open_in_app(
    webview: crate::Webview,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let is_remote = crate::desktop::window::remote_shell_state(
        &app_handle,
        webview.window().label(),
    )
    .is_some();
    let shell_or_guest = webview.label().starts_with("harness-")
        || crate::desktop::window::require_shell(&webview).is_ok();
    if !open_in_app_source_allowed(shell_or_guest, is_remote) {
        return Err(format!("OPEN_IN_APP_REJECTED: {}", webview.label()).into());
    }
    Ok(())
}

pub(super) fn open_in_app_source_allowed(shell_or_guest_allowed: bool, is_remote: bool) -> bool {
    !is_remote && shell_or_guest_allowed
}
/// 在系统文件管理器中定位指定文件（Session 日志下载完成后的"在文件夹中显示"）
#[tauri::command]
#[specta::specta]
pub async fn reveal_in_folder(app_handle: AppHandle, path: String) -> Result<(), IpcError> {
    tauri::async_runtime::spawn_blocking(move || {
        // 安全边界：只允许定位允许根目录（下载目录/数据目录/$DSH_HOME）内的文件，
        // 防止第三方插件通过 IPC 驱动宿主打开任意路径。
        let Some(real_path) =
            crate::bridge::guard::resolve_allowed_path(&app_handle, std::path::Path::new(&path))
        else {
            return Err(format!("REVEAL_PATH_REJECTED: {path}"));
        };
        tauri_plugin_opener::reveal_item_in_dir(&real_path).map_err(|e| format!("REVEAL_FAILED: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(IpcError::from_legacy)
}

/// 在系统文件管理器中打开指定目录（核心版本「打开目录」按钮；目录用 open 而非
/// reveal——reveal 是定位父目录，open 是直接打开该目录本身）。
#[tauri::command]
#[specta::specta]
pub async fn open_dir(app_handle: AppHandle, path: String) -> Result<(), IpcError> {
    tauri::async_runtime::spawn_blocking(move || {
        // 安全边界同 reveal_in_folder：仅允许打开允许根目录内的目录
        let Some(real_path) =
            crate::bridge::guard::resolve_allowed_path(&app_handle, std::path::Path::new(&path))
        else {
            return Err(format!("OPEN_DIR_REJECTED: {path}"));
        };
        tauri_plugin_opener::open_path(&real_path, None::<&str>)
            .map_err(|e| format!("OPEN_DIR_FAILED: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(IpcError::from_legacy)
}

/// 在系统文件管理器中打开数据目录（官方 $DSH_HOME，即 ~/.dsh）
#[tauri::command]
#[specta::specta]
pub async fn reveal_data_dir(app_handle: AppHandle) -> Result<(), IpcError> {
    let dsh_home = config::get_dsh_data_path(&app_handle);
    tauri::async_runtime::spawn_blocking(move || {
        // 目录可能尚未创建（全新安装），先建好再打开，避免资源管理器报路径不存在
        std::fs::create_dir_all(&dsh_home).map_err(|e| e.to_string())?;
        tauri_plugin_opener::open_path(&dsh_home, None::<&str>).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(IpcError::from_legacy)
}

/// 在系统浏览器中打开任意 http(s) 链接（更新说明 / 关于对话框仓库链接等）。
///
/// 交接前台发生在交给系统之前：浏览器被拉起时前台处置权已在它手上，窗口才会真的
/// 顶到最前，而不是被壳窗口挡住（issue #1462）。
#[tauri::command]
#[specta::specta]
pub async fn open_external_url(app_handle: AppHandle, url: String) -> Result<(), IpcError> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("EXTERNAL_URL_INVALID: {url}").into());
    }
    app_handle
        .opener()
        .open_url(url, None::<&str>)
        .map_err(|error| IpcError::from(error.to_string()))
}
