use crate::bridge::error::IpcError;
use tauri_specta::Event as _;
use super::*;

pub fn on_new_window(app_handle: crate::AppHandle, url: Url) {
    if matches!(url.scheme(), "http" | "https") {
        if let Err(error) = app_handle.opener().open_url(url.to_string(), None::<&str>) {
            log::warn!("[new-window] open in browser failed {error}");
        }
    } else {
        log::debug!("[new-window] denied {url}");
    }
}

/// 接管下载：Requested 时先弹另存对话框（#112），取消或无对话框环境回落
/// 系统下载目录自动落盘（重名加 " (n)"）(#1338 历史)，完成后 emit
/// `harness-download-finished`。blocking_save_file 须非主线程，故在线程里等结果
/// 再回填 destination（on_download 返回 true 仅表示本次已接管，文件在对话框
/// 返回后才由原路径写出，与原先写 destination 的时序一致）。
/// Tauri 2 的 DownloadEvent 只有 Requested/Finished，无进度与取消接口。
/// ponytail: 每下载起一线程等对话框，用户取消回落自动落盘；进度/取消待 Tauri 新增变体后再补。
pub fn on_download<R: Runtime>(webview: Webview<R>, event: DownloadEvent<'_>) -> bool {
    match event {
        DownloadEvent::Requested { url, destination } => {
            let downloads = webview
                .path()
                .download_dir()
                .ok()
                .or_else(|| webview.path().home_dir().ok().map(|home| home.join("Downloads")));
            let file_name = destination
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download")
                .to_owned();
            let handle = webview.app_handle().clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let picked = handle
                    .dialog()
                    .file()
                    .set_file_name(file_name)
                    .blocking_save_file()
                    .and_then(|p| p.into_path().ok());
                let _ = tx.send(picked);
            });
            let picked = rx.recv().ok().flatten();
            let chosen = picked.unwrap_or_else(|| {
                config::unique_download_path(destination, downloads.as_deref())
                    .unwrap_or_else(|_| destination.clone())
            });
            *destination = chosen;
            log::info!("[download] requested {} -> {}", url, destination.display());
            true
        }
        DownloadEvent::Finished { url, path, success } => {
            let path_str = path.as_ref().map(|p| p.to_string_lossy().to_string());
            let payload = DownloadFinishedPayload {
                url: url.to_string(),
                path: path_str,
                success,
            };
            let _ = crate::bridge::events::emit(&webview.clone(), crate::bridge::events::HarnessDownloadFinished(payload));
            log::info!(
                "[download] finished {} success={} path={:?}",
                url,
                success,
                path
            );
            true
        }
        // DownloadEvent 为 #[non_exhaustive]，预留未来变体
        _ => true,
    }
}

/// 跳转信息全局名（与 `packages/dsh-tauri/src/client/register/navigation.ts` 逐字一致）。
pub(super) const NAVIGATION_GLOBAL: &str = "__DSH_NAVIGATION__";

pub(super) fn harness_guest_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|error| error.to_string())?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("HARNESS_WEBVIEW_INVALID_URL".into());
    }
    Ok(url)
}

/// 把当前窗口提到前台（通知点击激活）。
///
/// 只组合官方窗口 API：最小化先还原，再 show + set_focus。前端做同样几步会因为拿不到
/// 窗口状态而漏掉还原，也可能在文档切换中途被丢弃（issue #1462）。
#[tauri::command]
#[specta::specta]
pub fn activate_window(webview: Webview) -> Result<(), IpcError> {
    require_shell(&webview)?;
    crate::desktop::activation::bring_to_front(&webview.window());
    Ok(())
}

pub(crate) fn require_shell(webview: &Webview) -> Result<(), String> {
    let url = webview.url().map_err(|error| error.to_string())?;
    let packaged = (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost"));
    let dev = cfg!(debug_assertions)
        && webview
            .config()
            .build
            .dev_url
            .as_ref()
            .is_some_and(|dev| dev.origin() == url.origin());
    let hosted = webview.label() == webview.window().label()
        && matches!(url.scheme(), "http" | "https")
        && (crate::service::workflow::instances::dsh_service_origin(webview)
            .is_some_and(|service| service.origin() == url.origin())
            || webview
                .app_handle()
                .try_state::<super::super::window_session::WindowRegistry>()
                .and_then(|registry| registry.get(webview.label()))
                .is_some_and(|session| {
                    let origin = url.origin().ascii_serialization();
                    session
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .hosted_origin
                        .as_deref()
                        == Some(origin.as_str())
                }));
    let remote = webview.label() == webview.window().label()
        && remote_shell_state(webview.app_handle(), webview.window().label())
            .is_some_and(|state| state.trusted_origin == url.origin().ascii_serialization());
    if webview.label() != webview.window().label() || !(packaged || dev || hosted || remote) {
        return Err("HARNESS_WEBVIEW_SHELL_REQUIRED".into());
    }
    Ok(())
}

#[derive(Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteShellState {
    pub machine_id: String,
    pub trusted_origin: String,
}

/// 壳层远端目标状态变更事件；状态写入后推给对应窗口，前端挂载时先拉初值。
#[derive(Clone, serde::Serialize, specta::Type, tauri_specta::Event)]
pub(crate) struct RemoteShellStateChanged(pub Option<RemoteShellState>);

pub(crate) fn remote_shell_state<R: Runtime>(
    app: &crate::AppHandle<R>,
    label: &str,
) -> Option<RemoteShellState> {
    app.try_state::<super::super::window_session::WindowRegistry>()?
        .get(label)?
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remote_shell
        .clone()
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn set_remote_shell<R: Runtime>(
    app: &crate::AppHandle<R>,
    label: &str,
    state: Option<RemoteShellState>,
) {
    let registry = super::super::window_session::ensure_registry(app);
    let session = match state {
        Some(_) => Some(registry.get_or_create(label)),
        // 置空不新建会话，防止销毁后误建空壳 WindowSession。
        None => registry.get(label),
    };
    if let Some(session) = session {
        let mut guard = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        guard.restart.clear();
        guard.remote_shell = state;
    }
    // 状态变更即时推给该窗口的壳层；前端挂载时先拉一次初值，之后不再轮询。
    let snapshot = remote_shell_state(app, label);
    let _ = RemoteShellStateChanged(snapshot).emit_to(app, label);
}

/// 旧窗口实例的异步导航只能写回仍属于它的会话，避免销毁重建同 label 后被旧请求覆盖。
pub(crate) fn set_remote_shell_if_current<R: Runtime>(
    app: &crate::AppHandle<R>,
    label: &str,
    session_id: u64,
    state: Option<RemoteShellState>,
) -> bool {
    let registry = super::super::window_session::ensure_registry(app);
    if !registry.set_remote_shell_if_current(label, session_id, state) {
        return false;
    }
    let snapshot = remote_shell_state(app, label);
    let _ = RemoteShellStateChanged(snapshot).emit_to(app, label);
    true
}

/// 宿主文档释放时收掉它名下的 browser guest：登记还在而文档已释放时，
/// 下次 acquire 拿到的 lease 会指向一个永远不显示、也无法关闭的孤儿 webview。
pub(in crate::desktop) fn forget_browser_guests(app: &AppHandle, window_label: &str, owner: &str) {
    let Some(session) = super::super::window_session::ensure_registry(app).get(window_label) else {
        return;
    };
    let entries = session.take_browser_guests(|entry| entry.owner == owner);
    close_browser_guest_entries(app, &entries);
}

/// 「全屏右栏」窗口形态：壳层换用 `full-sidebar-navbar`，页面把右栏展开并切进全屏。
/// 载荷值同样与插件 `sidebar-fullwindow.ts` 逐字一致。
pub(super) const PRESENTATION_FULL_SIDEBAR: &str = "full-sidebar";

/// 壳层导航栏「文件 → 新建窗口」：以同一 `index.html` 再开一个独立 webview 窗口。
///
/// 传入 `profile` 时新窗口绑定到该档案（档案面板「在新窗口打开」），由新窗口自己拉起
/// 该档案的服务；缺省沿用发起窗口的档案。
///
/// 异步命令（不占用主线程）是唯一安全的调用侧：`WebviewWindowBuilder::build()`
/// 需要主线程事件循环回包，主线程调用会死锁（与窗口创建路径同约束）。
#[tauri::command]
#[specta::specta]
pub async fn create_app_window(
    app_handle: AppHandle,
    webview: Webview,
    session_id: Option<String>,
    presentation: Option<String>,
    sidebar_layout: Option<String>,
    profile: Option<String>,
) -> Result<(), IpcError> {
    let window = webview.window();
    if let Some(value) = presentation.as_deref() {
        if value != PRESENTATION_FULL_SIDEBAR {
            return Err("WINDOW_CREATE_FAILED: unsupported presentation".into());
        }
        if session_id.is_none() {
            return Err("WINDOW_CREATE_FAILED: presentation requires sessionId".into());
        }
    }
    log::info!(
        "[window] create_app_window from {}: profile={profile:?} session={session_id:?} presentation={presentation:?}",
        window.label()
    );
    let mut navigation = session_id
        .as_deref()
        .map(|session_id| session_navigation_script(session_id, presentation.as_deref()))
        .transpose()?;
    if let (Some(script), Some(layout), Some(PRESENTATION_FULL_SIDEBAR), None) =
        (&mut navigation, sidebar_layout, presentation.as_deref(), &profile)
    {
        let origin = webview.url().map_err(|error| format!("WINDOW_CREATE_FAILED: {error}"))?.origin();
        script.push_str(&sidebar_layout_script(&origin.ascii_serialization(), &layout));
    }
    let services = ensure_services(&app_handle);
    let _transition =
        crate::service::workflow::acquire_core_transition(&services.workflow).await?;
    // 档案存在性必须在锁内复查：等锁期间别的窗口可能已经把它删掉，锁外校验通过后
    // 再绑定就会把新窗口挂到一个不存在的档案上。
    let target = match profile {
        Some(id) => {
            crate::service::profile::select(&app_handle, &id)
                .map_err(|error| format!("WINDOW_CREATE_FAILED: {error}"))?;
            id
        }
        None => crate::service::workflow::instances::window_profile(&app_handle, window.label()),
    };
    crate::desktop::builder::build_extra_window(
        &app_handle,
        "index.html".into(),
        &target,
        navigation.as_deref(),
    )
    .map(|_| ())
    .map_err(|error| IpcError::from_legacy(format!("WINDOW_CREATE_FAILED: {error}")))
}

/// 校验会话 id 与窗口形态并生成跳转脚本；JSON 序列化负责转义，避免把用户输入拼成可执行代码。
pub(super) fn session_navigation_script(
    session_id: &str,
    presentation: Option<&str>,
) -> Result<String, String> {
    if session_id.trim().is_empty() || session_id.len() > 512 {
        return Err("WINDOW_CREATE_FAILED: invalid sessionId".into());
    }
    let payload = match presentation {
        None => serde_json::json!({ "sessionId": session_id }),
        Some(PRESENTATION_FULL_SIDEBAR) => serde_json::json!({
            "sessionId": session_id,
            "presentation": PRESENTATION_FULL_SIDEBAR,
        }),
        Some(_) => return Err("WINDOW_CREATE_FAILED: unsupported presentation".into()),
    };
    Ok(format!("globalThis.{NAVIGATION_GLOBAL} = {payload};"))
}

pub(super) fn sidebar_layout_script(origin: &str, layout: &str) -> String {
    let origin = serde_json::json!(origin);
    let layout = serde_json::json!(layout);
    format!("if (location.origin === {origin}) globalThis.{NAVIGATION_GLOBAL}.sidebarLayout = {layout};")
}

/// 壳层导航栏「文件 → 退出」：与托盘「退出」同语义，走 `exit(0)` 完整退出
/// （触发 `RunEvent::ExitRequested` 的主窗口几何保存与 `RunEvent::Exit` 的进程回收）。
#[tauri::command]
#[specta::specta]
pub fn quit_app(app_handle: AppHandle) {
    app_handle.exit(0);
}

#[tauri::command]
#[specta::specta]
pub fn toggle_devtools(window: Webview) {
    if window.is_devtools_open() {
        window.close_devtools();
    } else {
        window.open_devtools();
    }
}
