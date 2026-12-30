use crate::bridge::error::IpcError;
use super::*;

#[derive(Clone, Default, serde::Serialize, specta::Type)]
pub(crate) struct HarnessDocument {
    pub(super) label: String,
    pub(super) loaded: bool,
    pub(super) alive: bool,
    pub(super) crashed: bool,
    #[serde(skip)]
    pub(super) owner: String,
    #[serde(skip)]
    pub(super) revision: u64,
    #[serde(skip)]
    pub(crate) closed: bool,
}

/// `harness-webview-state` 事件载荷；ts 类型与 Rust 侧同名导出（specta）。
#[derive(Clone, serde::Serialize, specta::Type, tauri_specta::Event)]
pub(crate) struct HarnessWebviewState(pub HarnessDocument);

/// `update_harness_webview` 上次已应用参数（x/y/w/h/visible/zoom），按窗口会话存放。
pub(crate) type HarnessViewParams = (f64, f64, f64, f64, bool, f64);

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebviewLoadState {
    Started,
    Finished,
    Failed,
    ProcessGone,
}

impl HarnessDocument {
    pub(crate) fn new(label: String, owner: String) -> Self {
        Self {
            label,
            owner,
            ..Default::default()
        }
    }

    pub(super) fn advance(&mut self, event: WebviewLoadState) -> u64 {
        self.revision += 1;
        self.loaded = event == WebviewLoadState::Finished;
        self.alive = false;
        self.crashed = matches!(
            event,
            WebviewLoadState::Failed | WebviewLoadState::ProcessGone
        );
        self.revision
    }

    pub(super) fn confirm(&mut self, revision: u64, alive: bool) -> bool {
        if self.closed || self.revision != revision || !self.loaded {
            return false;
        }
        self.alive = alive;
        true
    }

    pub(super) fn emit(&self, app: &AppHandle) {
        if !self.closed {
            let _ = HarnessWebviewState(self.clone()).emit_to(
                app,
                tauri::EventTarget::window(&self.owner),
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
pub struct HarnessRestartOperation {
    pub(super) id: String,
    pub(super) phase: HarnessRestartPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub(super) enum HarnessRestartPhase {
    Leaving,
    Stopping,
    Loading,
}

#[derive(Clone, Copy, serde::Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum HarnessRestartOutcome {
    Success,
    Error,
}

pub(super) struct HarnessRestart {
    pub(super) operation: HarnessRestartOperation,
    pub(super) profile: String,
    pub(super) source_url: Url,
    pub(super) bootstrap_url: Option<Url>,
    pub(super) target_url: Option<Url>,
    pub(super) stop_guard: Arc<tokio::sync::Mutex<()>>,
    pub(super) stop_error: Option<String>,
}

pub(super) static HARNESS_RESTART_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct HarnessRestartSlot(Option<HarnessRestart>);

impl HarnessRestartSlot {
    pub(crate) fn begin(
        &mut self,
        profile: String,
        source_url: Url,
    ) -> HarnessRestartOperation {
        let operation = HarnessRestartOperation {
            id: format!("restart-{}", HARNESS_RESTART_SEQUENCE.fetch_add(1, Ordering::Relaxed)),
            phase: HarnessRestartPhase::Leaving,
        };
        self.0 = Some(HarnessRestart {
            operation: operation.clone(), profile, source_url,
            bootstrap_url: None, target_url: None,
            stop_guard: Arc::default(), stop_error: None,
        });
        operation
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    /// 只清掉属于调用方的那次操作，避免旧异步任务误删同会话里更新的操作。
    pub(crate) fn clear_if(&mut self, id: &str) {
        if self
            .0
            .as_ref()
            .is_some_and(|restart| restart.operation.id == id)
        {
            self.0 = None;
        }
    }

    pub(super) fn current(&mut self, profile: &str) -> Option<&mut HarnessRestart> {
        if self.0.as_ref().is_some_and(|restart| restart.profile != profile) {
            self.0 = None;
        }
        self.0.as_mut()
    }

    /// 携带操作 id 的路径专用：档案已切换时，仅当槽位正是调用方自己的操作才顺带清掉；
    /// 槽位是更新的操作（id 不同）则直接返回 None，不误删。
    pub(super) fn current_for(&mut self, profile: &str, id: &str) -> Option<&mut HarnessRestart> {
        if self.0.as_ref().is_some_and(|restart| restart.profile != profile) {
            if self
                .0
                .as_ref()
                .is_some_and(|restart| restart.operation.id == id)
            {
                self.0 = None;
            }
            return None;
        }
        self.0.as_mut()
    }

    pub(crate) fn get(&mut self, profile: &str) -> Option<HarnessRestartOperation> {
        self.current(profile).map(|restart| restart.operation.clone())
    }

    pub(crate) fn stop_guard(
        &mut self,
        profile: &str,
        id: &str,
    ) -> Option<Arc<tokio::sync::Mutex<()>>> {
        let restart = self.current_for(profile, id)?;
        (restart.operation.id == id).then(|| Arc::clone(&restart.stop_guard))
    }

    pub(super) fn prepare(&mut self, profile: &str, id: &str, source: &Url, bootstrap: Url) -> bool {
        let Some(restart) = self.current_for(profile, id) else { return false; };
        if restart.operation.id != id || restart.source_url != *source
            || restart.operation.phase != HarnessRestartPhase::Leaving
        {
            return false;
        }
        restart.bootstrap_url = Some(bootstrap);
        true
    }

    pub(super) fn claim_stop(&mut self, profile: &str, id: &str, url: &Url) -> Result<bool, String> {
        let restart = self.current_for(profile, id).ok_or("HARNESS_RESTART_STALE")?;
        if restart.operation.id != id || restart.bootstrap_url.as_ref() != Some(url) {
            return Err("HARNESS_RESTART_DOCUMENT_MISMATCH".into());
        }
        if let Some(error) = &restart.stop_error {
            return Err(error.clone());
        }
        match restart.operation.phase {
            HarnessRestartPhase::Leaving => {
                restart.operation.phase = HarnessRestartPhase::Stopping;
                Ok(true)
            }
            HarnessRestartPhase::Loading => Ok(false),
            HarnessRestartPhase::Stopping => Err("HARNESS_RESTART_STOP_IN_PROGRESS".into()),
        }
    }

    pub(super) fn complete_stop(&mut self, profile: &str, id: &str, result: Result<(), String>) -> bool {
        let Some(restart) = self.current_for(profile, id) else { return false; };
        if restart.operation.id != id || restart.operation.phase != HarnessRestartPhase::Stopping {
            return false;
        }
        match result {
            Ok(()) => restart.operation.phase = HarnessRestartPhase::Loading,
            Err(error) => restart.stop_error = Some(error),
        }
        true
    }

    pub(super) fn bind_target(&mut self, profile: &str, id: &str, url: &Url) {
        if let Some(restart) = self.current_for(profile, id)
            && restart.operation.id == id
            && restart.operation.phase == HarnessRestartPhase::Loading
        {
            restart.target_url = Some(url.clone());
        }
    }

    pub(super) fn finish(
        &mut self,
        profile: &str,
        id: &str,
        outcome: HarnessRestartOutcome,
        url: &Url,
    ) -> bool {
        let Some(restart) = self.current_for(profile, id) else { return false; };
        if restart.operation.id != id {
            return false;
        }
        let target = restart.target_url.as_ref() == Some(url);
        let owned = match outcome {
            HarnessRestartOutcome::Success => target && restart.source_url != *url
                && restart.operation.phase == HarnessRestartPhase::Loading,
            HarnessRestartOutcome::Error => target || restart.source_url == *url
                || restart.bootstrap_url.as_ref() == Some(url),
        };
        if !owned {
            return false;
        }
        self.0 = None;
        true
    }
}

pub(super) fn harness_bootstrap_origin(url: &Url) -> Result<String, String> {
    if matches!(url.scheme(), "http" | "https") {
        return Ok(url.origin().ascii_serialization());
    }
    let host = url.host_str().ok_or("HARNESS_RESTART_BOOTSTRAP_ORIGIN_INVALID")?;
    let mut origin = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

pub(super) fn remember_harness_bootstrap(app: &AppHandle, webview: &Webview) -> Result<(), String> {
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let packaged = (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost"));
    let dev = cfg!(debug_assertions) && app.config().build.dev_url.as_ref()
        .is_some_and(|dev| dev.origin() == url.origin());
    if packaged || dev {
        let session = super::super::window_session::ensure_registry(app)
            .get_or_create(webview.window().label());
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .bootstrap_url
            .get_or_insert(url);
    }
    Ok(())
}

pub(crate) fn forget_harness_restart<R: Runtime>(
    app: &crate::AppHandle<R>,
    window: &str,
) {
    if let Some(session) = app
        .try_state::<super::super::window_session::WindowRegistry>()
        .and_then(|registry| registry.get(window))
    {
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .restart
            .clear();
    }
}

#[tauri::command]
#[specta::specta]
pub fn begin_harness_restart(app: AppHandle, webview: Webview) -> Result<HarnessRestartOperation, IpcError> {
    require_shell(&webview)?;
    let source_url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let session = super::super::window_session::ensure_registry(&app).get_or_create(window.label());
    Ok(session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .begin(profile, source_url))
}

#[tauri::command]
#[specta::specta]
pub fn get_harness_restart(app: AppHandle, webview: Webview) -> Result<Option<HarnessRestartOperation>, IpcError> {
    require_shell(&webview)?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let Some(session) = app
        .try_state::<super::super::window_session::WindowRegistry>()
        .and_then(|registry| registry.get(window.label()))
    else {
        return Ok(None);
    };
    Ok(session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .get(&profile))
}

#[tauri::command]
#[specta::specta]
pub async fn prepare_harness_restart(app: AppHandle, webview: Webview, id: String) -> Result<bool, IpcError> {
    require_shell(&webview)?;
    remember_harness_bootstrap(&app, &webview)?;
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let Some(session) = app
        .try_state::<super::super::window_session::WindowRegistry>()
        .and_then(|registry| registry.get(window.label()))
    else {
        return Err("HARNESS_RESTART_BOOTSTRAP_MISSING".into());
    };
    let bootstrap = session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .bootstrap_url
        .clone()
        .ok_or("HARNESS_RESTART_BOOTSTRAP_MISSING")?;
    if !session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .prepare(&profile, &id, &url, bootstrap.clone())
    {
        return Ok(false);
    }
    if url == bootstrap {
        return Ok(true);
    }
    let _ = harness_bootstrap_origin(&bootstrap)?;
    webview
        .navigate(bootstrap)
        .map_err(|error| format!("HARNESS_RESTART_NAVIGATE_FAILED: {error}"))?;
    Ok(true)
}

#[tauri::command]
#[specta::specta]
pub async fn resume_harness_restart(app: AppHandle, webview: Webview, id: String) -> Result<bool, IpcError> {
    require_shell(&webview)?;
    let label = webview.window().label().to_owned();
    let profile = crate::service::workflow::instances::window_profile(&app, &label);
    let registry = super::super::window_session::ensure_registry(&app);
    let session = registry.get(&label).ok_or("HARNESS_RESTART_STALE")?;
    let guard = {
        let mut state = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state
            .restart
            .stop_guard(&profile, &id)
            .ok_or("HARNESS_RESTART_STALE")?
    };
    let _stop = guard.lock().await;
    if !registry.is_current(&label, session.id) {
        return Err("HARNESS_RESTART_STALE".into());
    }
    if crate::service::workflow::instances::window_profile(&app, &label) != profile {
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .restart
            .clear_if(&id);
        return Err("HARNESS_RESTART_PROFILE_CHANGED".into());
    }
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let claimed = session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .claim_stop(&profile, &id, &url)?;
    if !claimed {
        return Ok(true);
    }
    let ctx = crate::service::workflow::instances::ProfileCtx::for_profile(profile.clone());
    let result = crate::service::workflow::stop(&ctx, app.clone()).await;
    if !registry.is_current(&label, session.id) {
        return Err("HARNESS_RESTART_STALE".into());
    }
    if crate::service::workflow::instances::window_profile(&app, &label) != profile {
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .restart
            .clear_if(&id);
        return Err("HARNESS_RESTART_PROFILE_CHANGED".into());
    }
    if !session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .complete_stop(&profile, &id, result.clone())
    {
        return Err("HARNESS_RESTART_STALE".into());
    }
    result?;
    Ok(true)
}

#[tauri::command]
#[specta::specta]
pub fn finish_harness_restart(
    app: AppHandle,
    webview: Webview,
    id: String,
    outcome: HarnessRestartOutcome,
) -> Result<bool, IpcError> {
    require_shell(&webview)?;
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let Some(session) = app
        .try_state::<super::super::window_session::WindowRegistry>()
        .and_then(|registry| registry.get(window.label()))
    else {
        return Ok(false);
    };
    Ok(session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .finish(&profile, &id, outcome, &url))
}

pub(crate) fn close_browser_guest_entries(
    app: &AppHandle,
    entries: &[BrowserGuestEntry],
) {
    for entry in entries {
        if let Some(guest) = app.get_webview(&entry.label) {
            let _ = guest.close();
        }
    }
}

#[tauri::command]
#[specta::specta]
pub async fn host_harness_document(
    app: AppHandle,
    webview: Webview,
    url: String,
) -> Result<(), IpcError> {
    host_harness_document_unless(&app, webview, url, || true, None)
        .await
        .map(|_| ())
        .map_err(IpcError::from_legacy)
}

/// 与 `host_harness_document` 相同，但在认证等待前后调用 `still_current` 复核导航票据；
/// 已过期的请求返回 `Ok(false)`：不写 hosted_origin、不绑定重启目标、不导航。
/// 会话身份在入口（任何校验和 `.await` 之前）绑定，导航路径直接传入票据所属 `session_id`。
pub(crate) async fn host_harness_document_unless<F: Fn() -> bool + Send + Sync>(
    app: &AppHandle,
    webview: Webview,
    url: String,
    still_current: F,
    bound_session_id: Option<u64>,
) -> Result<bool, String> {
    let registry = super::super::window_session::ensure_registry(app);
    let session = match bound_session_id {
        Some(session_id) => {
            let Some(session) = registry.get(webview.label()) else {
                return Ok(false);
            };
            if session.id != session_id {
                return Ok(false);
            }
            session
        }
        None => registry.get_or_create(webview.label()),
    };
    let session_id = session.id;
    require_shell(&webview)?;
    let url = harness_guest_url(&url)?;
    if !still_current() {
        return Ok(false);
    }
    remember_harness_bootstrap(app, &webview)?;
    let profile =
        crate::service::workflow::instances::window_profile(app, webview.window().label());
    let restart = session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .restart
        .get(&profile);
    let host = authenticate_harness_host(app, &webview, &url).await;
    if !still_current() || !registry.is_current(webview.label(), session_id) {
        return Ok(false);
    }
    let host = host?;
    if crate::service::workflow::instances::window_profile(app, webview.window().label())
        != profile
    {
        if let Some(operation) = &restart {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .restart
                .clear_if(&operation.id);
        }
        return Err("HARNESS_DOCUMENT_PROFILE_CHANGED".into());
    }
    let launch_url = Url::parse(host.launch_url())
        .map_err(|error| format!("HARNESS_AUTH_BIND_FAILED: {error}"))?;
    session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .hosted_origin = Some(url.origin().ascii_serialization());
    if let Some(operation) = restart {
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .restart
            .bind_target(&profile, &operation.id, &url);
    }
    webview.navigate(launch_url).map_err(|error| error.to_string())?;
    Ok(true)
}

pub(super) async fn authenticate_harness_host(
    app: &AppHandle,
    webview: &Webview,
    url: &Url,
) -> Result<crate::service::workflow::auth::AuthenticatedWebHost, String> {
    let ctx = crate::service::workflow::instances::ProfileCtx::for_window(
        app,
        webview.window().label(),
    );
    let port = ctx.port(app);
    if url.port() != Some(port) {
        return Err("HARNESS_DOCUMENT_ORIGIN_MISMATCH".into());
    }
    crate::service::workflow::auth::authenticated_host(&ctx, port).await
}

pub(super) fn register_harness_document(
    session: &super::super::window_session::WindowSession,
    label: &str,
    url: &Url,
) -> (Arc<Mutex<HarnessDocument>>, String) {
    let document = Arc::new(Mutex::new(HarnessDocument::new(
        label.to_owned(),
        session.label.clone(),
    )));
    session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .harness_docs
        .insert(label.to_owned(), document.clone());
    let proof = format!(
        "Boolean(location.origin === {} && Array.isArray(window.__DSH_BOOT__?.entries) && window.__TAURI_INTERNALS__?.metadata?.currentWebview?.label === {})",
        serde_json::to_string(&url.origin().ascii_serialization()).unwrap(),
        serde_json::to_string(label).unwrap()
    );
    (document, proof)
}

/// 同步命令：命令体没有 await，直接在主线程按 IPC 到达顺序执行；改成异步任务后
/// 连续派发的窗口缩放/拖拽更新可能乱序完成，旧矩形晚到会把子视图写回旧坐标。
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "the arguments mirror the documented invoke payload, so folding them into a struct would only add a mirror type"
)]

pub fn update_harness_webview(
    app: AppHandle,
    webview: Webview,
    label: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    visible: bool,
    zoom_factor: f64,
) -> Result<(), IpcError> {
    require_shell(&webview)?;
    if ![x, y, width, height, zoom_factor]
        .iter()
        .all(|value| value.is_finite())
        || width < 0.
        || height < 0.
        || zoom_factor <= 0.
    {
        return Err("HARNESS_WEBVIEW_INVALID_BOUNDS".into());
    }
    if !label.starts_with("harness-") {
        return Err("HARNESS_WEBVIEW_INVALID_LABEL".into());
    }
    let guest = app.get_webview(&label).ok_or("HARNESS_WEBVIEW_NOT_FOUND")?;
    if guest.window().label() != webview.window().label() {
        return Err("HARNESS_WEBVIEW_WINDOW_MISMATCH".into());
    }
    let owner = webview.window().label().to_owned();
    let session = super::super::window_session::ensure_registry(&app).get(&owner);
    // 脏检查：窗口缩放期间前端高频调用本命令，无变化的参数不重复打原生层
    // （set_bounds/set_zoom/show 都会放大 WebView2 重排），快照也只在首次
    // 就绪或可见性变化时广播。
    let params = (x, y, width, height, visible, zoom_factor);
    let prev = session.as_ref().and_then(|session| {
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .view_params
            .get(&label)
            .copied()
    });
    if prev == Some(params) {
        return Ok(());
    }
    let bounds_changed = prev.is_none_or(|p| p.0 != x || p.1 != y || p.2 != width || p.3 != height);
    let zoom_changed = prev.is_none_or(|p| p.5 != zoom_factor);
    // 可见性按有效值比较：visible=true 但尺寸塌为 0 也必须 hide，否则 1x1 子视图会留着拦点击。
    let effective_visible = visible && width > 0. && height > 0.;
    let visibility_changed =
        prev.is_none_or(|p| (p.4 && p.2 > 0. && p.3 > 0.) != effective_visible);
    if !effective_visible {
        if visibility_changed {
            guest.hide().map_err(|error| error.to_string())?;
        }
    }
    if bounds_changed {
        guest
            .set_bounds(tauri::Rect {
                position: tauri::LogicalPosition::new(x, y).into(),
                size: tauri::LogicalSize::new(width.max(1.), height.max(1.)).into(),
            })
            .map_err(|error| error.to_string())?;
    }
    if zoom_changed {
        guest
            .set_zoom(config::normalize_zoom_factor(zoom_factor))
            .map_err(|error| error.to_string())?;
    }
    if effective_visible && visibility_changed {
        guest.show().map_err(|error| error.to_string())?;
    }
    if let Some(session) = &session {
        let mut state = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.view_params.insert(label.clone(), params);
    }
    if prev.is_none() || visibility_changed {
        let document = session.as_ref().and_then(|session| {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .harness_docs
                .get(&label)
                .cloned()
        });
        if let Some(document) = document {
            document.lock().unwrap().clone().emit(&app);
        }
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn prepare_harness_webview(
    app: AppHandle,
    webview: Webview,
    url: String,
    navigation: Option<serde_json::Value>,
) -> Result<String, IpcError> {
    require_shell(&webview)?;
    let url = harness_guest_url(&url)?;
    let remote = webview.label().starts_with("remote-");
    let registry = super::super::window_session::ensure_registry(&app);
    let session = registry.get_or_create(webview.window().label());
    let host = if remote {
        None
    } else {
        Some(authenticate_harness_host(&app, &webview, &url).await?)
    };
    if !registry.is_current(webview.window().label(), session.id) {
        return Err("HARNESS_WEBVIEW_WINDOW_DESTROYED".into());
    }
    static NEXT_GUEST: AtomicU64 = AtomicU64::new(1);
    let label = format!("harness-{}", NEXT_GUEST.fetch_add(1, Ordering::Relaxed));
    let initial_url = match host.as_ref() {
        Some(host) => Url::parse(host.launch_url()).map_err(|error| error.to_string())?,
        None => url.clone(),
    };
    let (document, proof) = register_harness_document(&session, &label, &url);
    let origin = url.origin();
    let app_handle = app.clone();
    let load_app = app.clone();
    let browser_script = super::super::builder::injected_script(super::super::builder::InjectedScript::Browser)
        .map_err(|error| error.to_string())?;
    let open_in_app_script = if remote {
        String::new()
    } else {
        super::super::builder::injected_script(super::super::builder::InjectedScript::OpenInApp)
            .map_err(|error| error.to_string())?
    };
    let plugin_boot_script = if remote {
        String::new()
    } else {
        super::super::builder::injected_script(super::super::builder::InjectedScript::PluginBoot)
            .map_err(|error| error.to_string())?
    };
    let mut builder = tauri::WebviewBuilder::new(&label, tauri::WebviewUrl::External(initial_url))
        .on_new_window(move |url, _| {
            on_new_window(app_handle.clone(), url);
            tauri::webview::NewWindowResponse::Deny
        })
        .on_page_load(move |view, payload| {
            let state = match payload.event() {
                tauri::webview::PageLoadEvent::Started => WebviewLoadState::Started,
                tauri::webview::PageLoadEvent::Finished => WebviewLoadState::Finished,
            };
            let (revision, snapshot) = {
                let mut document = document.lock().unwrap();
                let revision = document.advance(state);
                (revision, document.clone())
            };
            snapshot.emit(&load_app);
            if state == WebviewLoadState::Finished {
                let document = document.clone();
                let app = load_app.clone();
                if let Err(error) = view.eval_with_callback(proof.clone(), move |value| {
                    let snapshot = {
                        let mut document = document.lock().unwrap();
                        document
                            .confirm(revision, value == "true")
                            .then(|| document.clone())
                    };
                    if let Some(snapshot) = snapshot {
                        snapshot.emit(&app);
                    }
                }) {
                    log::warn!("[Webview] document verification failed: {error}");
                }
            }
        })
        .transparent(true)
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .initialization_script(browser_script)
        .initialization_script(super::super::builder::native_notifications_script(&app))
        .initialization_script(super::super::builder::page_locale_script(
            &crate::config::get_store_dat_setting(&app),
        ))
        .initialization_script(open_in_app_script)
        .on_navigation(move |next| next.origin() == origin)
        .on_download(on_download)
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        });
    if let Some(args) = crate::desktop::webview_args::from_env() {
        builder = builder.additional_browser_args(&args);
    }
    if let Some(navigation) = navigation {
        let session = navigation
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .ok_or("WINDOW_CREATE_FAILED: invalid sessionId")?;
        let presentation = navigation
            .get("presentation")
            .and_then(serde_json::Value::as_str);
        builder = builder.initialization_script(session_navigation_script(session, presentation)?);
    }
    if !remote {
        builder = builder
            .initialization_script(format!(
                "globalThis.__DSH_SHELL__ = {};",
                serde_json::json!({ "window": webview.window().label(), "guest": label })
            ))
            .initialization_script(plugin_boot_script);
    }
    let capability = harness_capability(&label, &url)?;
    app.add_capability(capability.to_string())
        .map_err(|error| error.to_string())?;
    let guest = match webview.window().add_child(
        builder,
        tauri::LogicalPosition::new(-1., -1.),
        tauri::LogicalSize::new(1., 1.),
    ) {
        Ok(guest) => guest,
        Err(error) => {
            if let Some(session) = app
                .try_state::<super::super::window_session::WindowRegistry>()
                .and_then(|registry| registry.get(webview.window().label()))
            {
                session
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .harness_docs
                    .remove(&label);
            }
            return Err(error.to_string().into());
        }
    };
    if let Err(error) = guest.hide() {
        let _ = release_harness_webview(app.clone(), webview, label.clone()).await;
        return Err(error.to_string().into());
    }
    Ok(label)
}

pub(super) fn harness_capability(label: &str, url: &Url) -> Result<serde_json::Value, String> {
    let mut capability: serde_json::Value =
        serde_json::from_str(include_str!("../../../capabilities/default.json"))
            .map_err(|error| error.to_string())?;
    capability["identifier"] = label.into();
    capability["local"] = false.into();
    capability["windows"] = serde_json::json!([]);
    capability["webviews"] = serde_json::json!([label]);
    capability["remote"] =
        serde_json::json!({"urls": [format!("{}/*", url.origin().ascii_serialization())]});
    for permission in capability["permissions"]
        .as_array_mut()
        .ok_or("HARNESS_CAPABILITY_INVALID")?
    {
        if permission.as_str() == Some("allow-shell-commands") {
            *permission = "allow-harness-commands".into();
        }
    }
    Ok(capability)
}

pub(super) fn loopback_origin(url: &Url) -> Option<String> {
    if url.scheme() != "http" {
        return None;
    }
    let host = url.host_str()?;
    let loopback = host == "localhost"
        || host == "[::1]"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    loopback.then(|| url.origin().ascii_serialization())
}

pub(in crate::desktop) fn grant_shell_origin_capability(app: &crate::AppHandle, label: &str, url: &Url) {
    let Some(origin) = loopback_origin(url) else {
        return;
    };
    let Ok(mut capability) =
        serde_json::from_str::<serde_json::Value>(include_str!("../../../capabilities/default.json"))
    else {
        return;
    };
    let identifier: String = format!("shell-origin-{label}-{origin}")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect();
    capability["identifier"] = identifier.into();
    capability["local"] = false.into();
    capability["windows"] = serde_json::json!([label]);
    capability["webviews"] = serde_json::json!([]);
    capability["remote"] = serde_json::json!({ "urls": [format!("{origin}/*")] });
    if let Err(error) = app.add_capability(capability.to_string()) {
        log::debug!("[capability] shell origin grant skipped for {origin}: {error}");
    }
}

#[tauri::command]
#[specta::specta]
pub async fn release_harness_webview(
    app: AppHandle,
    webview: Webview,
    label: String,
) -> Result<(), IpcError> {
    require_shell(&webview)?;
    if !label.starts_with("harness-") {
        return Err("HARNESS_WEBVIEW_INVALID_LABEL".into());
    }
    if let Some(guest) = app.get_webview(&label) {
        if guest.window().label() != webview.window().label() {
            return Err("HARNESS_WEBVIEW_WINDOW_MISMATCH".into());
        }
        guest.close().map_err(|error| error.to_string())?;
    }
    let owner = webview.window().label().to_owned();
    let document = app
        .try_state::<super::super::window_session::WindowRegistry>()
        .and_then(|registry| registry.get(&owner))
        .map(|session| {
            let mut state = session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.view_params.remove(&label);
            state.harness_docs.remove(&label)
        });
    if let Some(document) = document.flatten() {
        document.lock().unwrap().closed = true;
    }
    forget_browser_guests(&app, &owner, &label);
    Ok(())
}
