use crate::bridge::error::IpcError;
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BrowserGuestReservation {
    pub lease: String,
    pub partition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowserGuestError {
    pub(super) code: i32,
    pub(super) description: String,
}

#[derive(Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowserGuestStatus {
    pub(super) lease: String,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) loading: bool,
    pub(super) can_go_back: bool,
    pub(super) can_go_forward: bool,
    pub(super) error: Option<BrowserGuestError>,
}

/// `dsh-browser-guest-state` 事件载荷。
#[derive(Clone, serde::Serialize, specta::Type, tauri_specta::Event)]
pub(crate) struct DshBrowserGuestState(pub BrowserGuestStatus);

pub(crate) struct BrowserGuestEntry {
    pub(super) owner: String,
    pub(super) label: String,
    pub(super) history: Vec<String>,
    pub(super) cursor: usize,
    pub(super) title: String,
    pub(super) loading: bool,
    pub(super) error: Option<BrowserGuestError>,
    pub(crate) data_directory: std::path::PathBuf,
    pub(crate) last_bounds: Option<(f64, f64, f64, f64, bool)>,
}

impl BrowserGuestEntry {
    pub(crate) fn new(
        owner: String,
        label: String,
        data_directory: std::path::PathBuf,
    ) -> Self {
        Self {
            owner,
            label,
            history: Vec::default(),
            cursor: 0,
            title: String::default(),
            loading: false,
            error: None,
            data_directory,
            last_bounds: None,
        }
    }

    pub(super) fn status(&self, lease: &str) -> BrowserGuestStatus {
        BrowserGuestStatus {
            lease: lease.to_owned(),
            url: self.history.get(self.cursor).cloned().unwrap_or_default(),
            title: self.title.clone(),
            loading: self.loading,
            can_go_back: self.cursor > 0,
            can_go_forward: self.cursor + 1 < self.history.len(),
            error: self.error.clone(),
        }
    }

    /// 后退/前进按自持栈重导航，不依赖 WebView2 自身的会话历史（tauri 没有 goBack API）。
    pub(super) fn commit(&mut self, url: String) {
        if url.is_empty() || self.history.get(self.cursor) == Some(&url) {
            return;
        }
        if self.cursor > 0 && self.history.get(self.cursor - 1) == Some(&url) {
            self.cursor -= 1;
        } else if self.history.get(self.cursor + 1) == Some(&url) {
            self.cursor += 1;
        } else {
            self.history.truncate(self.cursor + 1);
            self.history.push(url);
            self.cursor = self.history.len() - 1;
        }
    }
}

#[cfg(any(windows, test))]
pub(super) fn browser_guest_error(status: i32) -> Option<BrowserGuestError> {
    let (code, description) = match status {
        1 => (-200, "ERR_CERT_COMMON_NAME_INVALID"),
        2 => (-201, "ERR_CERT_DATE_INVALID"),
        3 => (-203, "ERR_CERT_CONTAINS_ERRORS"),
        4 => (-206, "ERR_CERT_REVOKED"),
        5 => (-207, "ERR_CERT_INVALID"),
        6 => (-109, "ERR_ADDRESS_UNREACHABLE"),
        7 => (-7, "ERR_TIMED_OUT"),
        8 => (-320, "ERR_INVALID_RESPONSE"),
        9 => (-103, "ERR_CONNECTION_ABORTED"),
        10 => (-101, "ERR_CONNECTION_RESET"),
        11 => (-106, "ERR_INTERNET_DISCONNECTED"),
        12 => (-102, "ERR_CONNECTION_REFUSED"),
        13 => (-105, "ERR_NAME_NOT_RESOLVED"),
        15 => (-310, "ERR_TOO_MANY_REDIRECTS"),
        17 => (-338, "ERR_INVALID_AUTH_CREDENTIALS"),
        18 => (-127, "ERR_PROXY_AUTH_REQUESTED"),
        0 | 14 => return None,
        _ => (-2, "ERR_FAILED"),
    };
    Some(BrowserGuestError {
        code,
        description: description.to_owned(),
    })
}

/// 一键清理扫描到的 browser guest 缓存候选（删除包含登录数据，只在用户手动确认时执行）。
pub(crate) struct BrowserGuestCleanupScan {
    /// 无活跃 lease 的 `dsh-browser-*` 数据目录与体积，待删除。
    pub candidates: Vec<(std::path::PathBuf, u64)>,
    /// 仍有活跃 lease、跳过的目录数量。
    pub in_use_dirs: usize,
}

/// `browser/` 根下的全部 `dsh-browser-*` 数据目录（不含符号链接），按路径排序。
pub(super) fn browser_guest_dirs(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<_> = entries
        .flatten()
        .filter(|entry| {
            entry.file_name().to_string_lossy().starts_with("dsh-browser-")
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs
}

/// 无 lease 的 guest 数据目录（进程退出后残留或已关闭面板的闲置缓存）。
#[cfg(test)]
pub(super) fn orphan_browser_guest_dirs(
    root: &std::path::Path,
    live: &std::collections::HashSet<std::path::PathBuf>,
) -> Vec<std::path::PathBuf> {
    browser_guest_dirs(root)
        .into_iter()
        .filter(|dir| !live.contains(dir))
        .collect()
}

pub(super) fn live_browser_guest_dirs(app: &AppHandle) -> std::collections::HashSet<std::path::PathBuf> {
    super::super::window_session::ensure_registry(app).live_browser_guest_dirs()
}

/// 扫描可清理的 guest 缓存目录并统计体积（同步遍历，调用方应放进 `spawn_blocking`）。
pub(crate) fn scan_browser_guest_cleanup(app: &AppHandle) -> Result<BrowserGuestCleanupScan, String> {
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("browser");
    let live = live_browser_guest_dirs(app);
    let mut in_use_dirs = 0usize;
    let mut candidates = Vec::new();
    for dir in browser_guest_dirs(&root) {
        if live.contains(&dir) {
            in_use_dirs += 1;
        } else {
            let bytes = crate::service::download::dir_size_bytes(&dir);
            candidates.push((dir, bytes));
        }
    }
    Ok(BrowserGuestCleanupScan {
        candidates,
        in_use_dirs,
    })
}

/// 删除闲置 guest 数据目录的结果。
pub(crate) enum BrowserGuestDirDelete {
    Removed,
    /// 执行期间有 lease 开始使用该目录，放弃删除。
    InUse,
    Failed,
}

/// 尝试为 guest 目录登记删除保留：已有 lease 或已被保留时返回 `false`。
/// 登记成功后 `acquire_browser_guest` 不会再为同目录登记新 lease（见其插入点复查），
/// 删除期间目录不会被新打开的面板占用。
pub(super) fn try_reserve_browser_guest_dir(app: &AppHandle, dir: &std::path::Path) -> bool {
    super::super::window_session::ensure_registry(app).try_reserve_browser_guest_dir(dir)
}

pub(super) fn release_browser_guest_dir_reservation(app: &AppHandle, dir: &std::path::Path) {
    super::super::window_session::ensure_registry(app).release_browser_guest_dir_reservation(dir);
}

/// 删除保留的 Drop 守卫：任务被取消（future 析构）时也释放保留，避免进程内泄漏。
pub(super) struct BrowserGuestDirReservation<'a> {
    pub(super) app: &'a AppHandle,
    pub(super) dir: std::path::PathBuf,
}

impl Drop for BrowserGuestDirReservation<'_> {
    fn drop(&mut self) {
        release_browser_guest_dir_reservation(self.app, &self.dir);
    }
}

/// 删除无 lease 的 guest 数据目录：先登记删除保留（阻止同目录新 lease），
/// 再按与 `remove_dir_with_retry` 相同的锁等待语义重试删除（最长 40×250ms 让句柄释放），
/// 结束（成功或失败）释放保留。
pub(crate) async fn delete_browser_guest_dir_if_idle(
    app: &AppHandle,
    dir: &std::path::Path,
) -> BrowserGuestDirDelete {
    if !try_reserve_browser_guest_dir(app, dir) {
        return BrowserGuestDirDelete::InUse;
    }
    let _reservation = BrowserGuestDirReservation {
        app,
        dir: dir.to_path_buf(),
    };
    const MAX_ATTEMPTS: u32 = 40;
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(250);
    let mut outcome = BrowserGuestDirDelete::Failed;
    for attempt in 1..=MAX_ATTEMPTS {
        match tokio::fs::remove_dir_all(dir).await {
            Ok(()) => {
                outcome = BrowserGuestDirDelete::Removed;
                break;
            }
            // 目录已不存在（外部删除/竞态）即清理目标达成，不再无谓重试。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                outcome = BrowserGuestDirDelete::Removed;
                break;
            }
            Err(_) if attempt == MAX_ATTEMPTS => break,
            Err(_) => tokio::time::sleep(RETRY_DELAY).await,
        }
    }
    outcome
}

/// acquire 失败回滚：目录是本次刚建的、且没有其它 lease 正在使用（并发 acquire
/// 同一 key 时对方已登记 lease）时才删这个空目录；目录非空时 remove_dir 自然失败。
pub(super) async fn rollback_created_guest_dir(app: &AppHandle, dir: &std::path::Path, created_fresh: bool) {
    if !created_fresh
        || super::super::window_session::ensure_registry(app).has_live_browser_guest_dir(dir)
    {
        return;
    }
    let failed_dir = dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir(failed_dir)).await;
}

pub(super) fn browser_guest_update(
    app: &AppHandle,
    window_label: &str,
    session_id: u64,
    lease: &str,
    change: impl FnOnce(&mut BrowserGuestEntry),
) {
    let registry = super::super::window_session::ensure_registry(app);
    let Some(session) = registry.get(window_label) else {
        return;
    };
    if session.id != session_id {
        return;
    }
    let (owner, status) = {
        let mut state = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(entry) = state.browser_guests.get_mut(lease) else {
            return;
        };
        change(entry);
        (entry.owner.clone(), entry.status(lease))
    };
    if !registry.is_current(window_label, session_id) {
        return;
    }
    let _ = DshBrowserGuestState(status).emit_to(app, tauri::EventTarget::webview(owner));
}

pub(super) fn browser_guest_label(
    app: &AppHandle,
    window_label: &str,
    owner: &str,
    lease: &str,
) -> Result<(String, u64), String> {
    let registry = super::super::window_session::ensure_registry(app);
    let session = registry.get(window_label).ok_or("BROWSER_GUEST_NOT_FOUND")?;
    let guard = session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match guard.browser_guests.get(lease) {
        Some(entry) if entry.owner == owner => Ok((entry.label.clone(), session.id)),
        _ => Err("BROWSER_GUEST_NOT_FOUND".into()),
    }
}

pub(super) fn require_browser_guest_caller(webview: &Webview) -> Result<(), String> {
    if webview.label() == webview.window().label() || webview.label().starts_with("harness-") {
        Ok(())
    } else {
        Err("BROWSER_GUEST_FORBIDDEN".into())
    }
}

// WebView2 只在 NavigationCompleted 上暴露导航错误；wry 的 on_page_load 丢掉了它，
// 所以这里自己挂 COM 事件，把失败原因转成前端认识的 Chromium 错误码。

#[cfg(windows)]
pub(super) fn watch_browser_guest_navigation(
    app: AppHandle,
    guest: &tauri::Webview,
    lease: String,
    window_label: String,
    session_id: u64,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_ERROR_STATUS;
    use webview2_com::NavigationCompletedEventHandler;
    let _ = guest.with_webview(move |platform| {
        // nosemgrep
        let core = unsafe { platform.controller().CoreWebView2() };
        let Ok(core) = core else {
            return;
        };
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
            // nosemgrep
            if unsafe { args.WebErrorStatus(&mut status) }.is_err() {
                return Ok(());
            }
            let code = status.0;
            browser_guest_update(&app, &window_label, session_id, &lease, move |entry| {
                entry.error = browser_guest_error(code);
            });
            Ok(())
        }));
        let mut token = 0;
        // nosemgrep
        unsafe {
            let _ = core.add_NavigationCompleted(&handler, &mut token);
        }
    });
}

#[tauri::command]
#[specta::specta]
pub async fn acquire_browser_guest(
    webview: Webview,
    workspace: String,
) -> Result<BrowserGuestReservation, IpcError> {
    require_browser_guest_caller(&webview)?;
    let trimmed = workspace.trim();
    if trimmed.is_empty() {
        return Err("BROWSER_GUEST_INVALID_WORKSPACE: workspace must not be empty".into());
    }
    let key = super::super::session_key::authenticated_session_key(webview.label(), trimmed);
    // 契约里保留 Electron 的分区名（前端只转发）；WebView2 的隔离靠下面的 data_directory。
    let partition = format!("persist:dsh-browser-{key}");
    let app = webview.app_handle().clone();
    let window_label = webview.window().label().to_owned();
    let owner = webview.label().to_owned();
    let registry = super::super::window_session::ensure_registry(&app);
    let session = match registry.get(&window_label) {
        Some(session) => session,
        // 会话尚未建立但窗口确实存在（首次 acquire）时才创建；窗口已被销毁的
        // 迟到 IPC 不得复活僵尸会话（Destroyed 已不会再为这个实例触发）。
        None if app.get_window(&window_label).is_some() => registry.get_or_create(&window_label),
        None => return Err("BROWSER_GUEST_WINDOW_DESTROYED".into()),
    };
    let session_id = session.id;
    static NEXT_GUEST: AtomicU64 = AtomicU64::new(1);
    let lease = format!("browser-{}", NEXT_GUEST.fetch_add(1, Ordering::Relaxed));
    let data_directory = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("browser")
        .join(format!("dsh-browser-{key}"));
    // 建目录前先快速预检：一键清理正在删除该目录时直接拒绝，避免先建空壳再被拒。
    if registry.is_browser_guest_dir_reserved(&data_directory) {
        return Err("BROWSER_GUEST_CLEANUP_IN_PROGRESS: guest cache is being cleaned up, please retry".into());
    }
    let dir_for_create = data_directory.clone();
    let created_fresh = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        let existed = dir_for_create.exists();
        std::fs::create_dir_all(&dir_for_create)?;
        Ok(!existed)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    // 登记时在 registry 内复查目录未被清理保留、且窗口实例未被销毁/重建；
    // 任一失败都回滚本次刚建的空壳，别留空目录。
    let entry = BrowserGuestEntry::new(
        owner.clone(),
        lease.clone(),
        data_directory.clone(),
    );
    if let Err(error) =
        registry.register_browser_guest_lease(&window_label, session_id, lease.clone(), entry)
    {
        rollback_created_guest_dir(&app, &data_directory, created_fresh).await;
        return Err(error.to_string().into());
    }
    let blank = Url::parse("about:blank").map_err(|error| error.to_string())?;
    let load_app = app.clone();
    let load_lease = lease.clone();
    let title_app = app.clone();
    let title_lease = lease.clone();
    let window_app = app.clone();
    let window_lease = lease.clone();
    let window_owner = owner.clone();
    let new_window_label = window_label.clone();
    let load_window_label = window_label.clone();
    let title_window_label = window_label.clone();
    let mut builder = tauri::WebviewBuilder::new(&lease, tauri::WebviewUrl::External(blank))
        .data_directory(data_directory.clone())
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .on_navigation(move |url| browser_guest_navigation_allowed(url))
        .on_new_window(move |url, _| {
            if matches!(url.scheme(), "http" | "https")
                && super::super::window_session::ensure_registry(&window_app)
                    .is_current(&new_window_label, session_id)
            {
                let _ = window_app.emit_to(
                    tauri::EventTarget::webview(window_owner.clone()),
                    "dsh-browser-open-requested",
                    serde_json::json!({ "lease": window_lease, "url": url.as_str() }),
                );
            }
            tauri::webview::NewWindowResponse::Deny
        })
        .on_page_load(move |view, payload| {
            let loading = payload.event() == tauri::webview::PageLoadEvent::Started;
            let url = view.url().map(|url| url.to_string()).unwrap_or_default();
            browser_guest_update(&load_app, &load_window_label, session_id, &load_lease, move |entry| {
                entry.loading = loading;
                if loading {
                    entry.error = None;
                } else {
                    entry.commit(url);
                }
            });
        })
        .on_document_title_changed(move |_view, title| {
            browser_guest_update(&title_app, &title_window_label, session_id, &title_lease, move |entry| {
                entry.title = title;
            });
        })
        .on_download(on_download)
        // guest 承载任意外部站点，权限一律交给 WebView2 自己的提示，不自动授权。
        .on_permission_request(|_, _| tauri::webview::PermissionResponse::Default);
    if let Some(args) = crate::desktop::webview_args::from_env() {
        builder = builder.additional_browser_args(&args);
    }
    let guest = match webview.window().add_child(
        builder,
        tauri::LogicalPosition::new(-1., -1.),
        tauri::LogicalSize::new(1., 1.),
    ) {
        Ok(guest) => guest,
        Err(error) => {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .browser_guests
                .remove(&lease);
            rollback_created_guest_dir(&app, &data_directory, created_fresh).await;
            return Err(error.to_string().into());
        }
    };
    if let Err(error) = guest.hide() {
        let _ = guest.close();
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .browser_guests
            .remove(&lease);
        rollback_created_guest_dir(&app, &data_directory, created_fresh).await;
        return Err(error.to_string().into());
    }
    #[cfg(windows)]
    watch_browser_guest_navigation(app.clone(), &guest, lease.clone(), window_label, session_id);
    crate::desktop::deep_link::drain_pending_oauth(&app, webview.label());
    Ok(BrowserGuestReservation { lease, partition })
}

pub(super) fn browser_guest_navigation_allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none()
}

#[tauri::command]
#[specta::specta]
pub async fn navigate_browser_guest(
    webview: Webview,
    lease: String,
    url: String,
) -> Result<(), IpcError> {
    let app = webview.app_handle().clone();
    let window_label = webview.window().label().to_owned();
    let (label, _session_id) = browser_guest_label(&app, &window_label, webview.label(), &lease)?;
    let parsed = Url::parse(&url).map_err(|error| format!("BROWSER_GUEST_INVALID_URL: {error}"))?;
    if !browser_guest_navigation_allowed(&parsed) {
        return Err("BROWSER_GUEST_INVALID_URL: only http(s) without credentials is allowed".into());
    }
    let guest = app.get_webview(&label).ok_or("BROWSER_GUEST_NOT_FOUND")?;
    guest
        .navigate(parsed)
        .map_err(|error| IpcError::from_legacy(error.to_string()))
}

#[tauri::command]
#[specta::specta]
pub async fn browser_guest_history(
    webview: Webview,
    lease: String,
    action: String,
) -> Result<(), IpcError> {
    let app = webview.app_handle().clone();
    let window_label = webview.window().label().to_owned();
    let (label, session_id) = browser_guest_label(&app, &window_label, webview.label(), &lease)?;
    if action == "clear" {
        browser_guest_update(&app, &window_label, session_id, &lease, |entry| {
            if let Some(current) = entry.history.get(entry.cursor).cloned() {
                entry.history = vec![current];
            }
            entry.cursor = 0;
        });
        return Ok(());
    }
    let target = {
        let session = super::super::window_session::ensure_registry(&app)
            .get(&window_label)
            .ok_or("BROWSER_GUEST_NOT_FOUND")?;
        let guard = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = guard.browser_guests.get(&lease).ok_or("BROWSER_GUEST_NOT_FOUND")?;
        match action.as_str() {
            "back" if entry.cursor > 0 => Some(entry.history[entry.cursor - 1].clone()),
            "forward" if entry.cursor + 1 < entry.history.len() => {
                Some(entry.history[entry.cursor + 1].clone())
            }
            "reload" => None,
            _ => return Ok(()),
        }
    };
    let guest = app.get_webview(&label).ok_or("BROWSER_GUEST_NOT_FOUND")?;
    match target {
        Some(url) => {
            let parsed =
                Url::parse(&url).map_err(|error| format!("BROWSER_GUEST_INVALID_URL: {error}"))?;
            guest
                .navigate(parsed)
                .map_err(|error| IpcError::from_legacy(error.to_string()))
        }
        None => guest
            .reload()
            .map_err(|error| IpcError::from_legacy(error.to_string())),
    }
}

#[tauri::command]
#[specta::specta]
pub async fn update_browser_guest(
    webview: Webview,
    lease: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    visible: bool,
) -> Result<(), IpcError> {
    if ![x, y, width, height].iter().all(|value| value.is_finite()) || width < 0. || height < 0. {
        return Err("BROWSER_GUEST_INVALID_BOUNDS".into());
    }
    let app = webview.app_handle().clone();
    let window_label = webview.window().label().to_owned();
    let (label, _session_id) = browser_guest_label(&app, &window_label, webview.label(), &lease)?;
    let session = super::super::window_session::ensure_registry(&app)
        .get(&window_label)
        .ok_or("BROWSER_GUEST_NOT_FOUND")?;
    // 不做 CSS 矩形预检：CSS 未变但窗口跨 DPI/跨屏时逻辑矩形已变，预检会把
    // JS 侧（键含 screenX/screenY/DPR）放行过来的更新提前挡掉。JS 脏检查已滤
    // 掉绝大多数冗余推送，直接走下面的逻辑矩形脏检查即可。
    let guest = app.get_webview(&label).ok_or("BROWSER_GUEST_NOT_FOUND")?;
    // 页面给的是 CSS 像素：宿主的缩放会放大它，子 webview 的子元素又相对窗口而不是宿主视口。
    let zoom = crate::config::get_store_dat_setting(&app)
        .zoom_factor
        .max(f64::EPSILON);
    let (offset_x, offset_y) = match webview.position() {
        Ok(position) => {
            let scale = webview
                .window()
                .scale_factor()
                .unwrap_or(1.)
                .max(f64::EPSILON);
            (f64::from(position.x) / scale, f64::from(position.y) / scale)
        }
        Err(_) => (0., 0.),
    };
    // 脏检查按实际下发的逻辑矩形比较（含 zoom 与宿主偏移）：只比 CSS 矩形会在
    // Ctrl+/− 改缩放、跨 DPI 移动窗口时误判无变化而跳过 set_bounds。
    // 只查不写：原生调用全部成功后才记录，失败的重试不能被假缓存挡住。
    let bounds_key = (
        x * zoom + offset_x,
        y * zoom + offset_y,
        (width * zoom).max(1.),
        (height * zoom).max(1.),
        visible,
    );
    let already_applied = session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .browser_guests
        .get(&lease)
        .is_some_and(|entry| entry.last_bounds == Some(bounds_key));
    if already_applied {
        return Ok(());
    }
    let record_bounds = || {
        let mut guard = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = guard.browser_guests.get_mut(&lease) {
            entry.last_bounds = Some(bounds_key);
        }
    };
    if !visible || width == 0. || height == 0. {
        guest.hide().map_err(|error| error.to_string())?;
        record_bounds();
        return Ok(());
    }
    guest
        .set_bounds(tauri::Rect {
            position: tauri::LogicalPosition::new(bounds_key.0, bounds_key.1).into(),
            size: tauri::LogicalSize::new(bounds_key.2, bounds_key.3).into(),
        })
        .map_err(|error| error.to_string())?;
    // 子视图自身缩放与宿主 zoom_factor 同步：此前只有逻辑矩形按 zoom 放大、
    // 内容却停在 100%，改缩放比例后画面错位/留白。
    guest
        .set_zoom(config::normalize_zoom_factor(zoom))
        .map_err(|error| error.to_string())?;
    guest.show().map_err(|error| error.to_string())?;
    record_bounds();
    Ok(())
}

/// 界面缩放变更后使全部 guest 的 bounds 缓存失效，下一次 `update_browser_guest`
/// 必定按新 zoom 重算逻辑矩形（JS 侧 ResizeObserver/scroll 会自然补推一次）。
pub(crate) fn clear_browser_guest_bounds_cache(app: &AppHandle) {
    super::super::window_session::ensure_registry(app).clear_browser_guest_bounds_cache();
}

#[tauri::command]
#[specta::specta]
pub async fn release_browser_guest(webview: Webview, lease: String) -> Result<(), IpcError> {
    let app = webview.app_handle().clone();
    let window_label = webview.window().label().to_owned();
    let removed = super::super::window_session::ensure_registry(&app)
        .get(&window_label)
        .and_then(|session| {
            let mut guard = session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let owned = guard
                .browser_guests
                .get(&lease)
                .is_some_and(|entry| entry.owner == webview.label());
            if !owned {
                return None;
            }
            // 分区目录按 #78 保留登录态，释放只关 webview 不删目录；手动一键清理时另行删除。
            guard.browser_guests.remove(&lease)
        });
    if let Some(entry) = removed {
        if let Some(guest) = app.get_webview(&entry.label) {
            let _ = guest.close();
        }
    }
    Ok(())
}
