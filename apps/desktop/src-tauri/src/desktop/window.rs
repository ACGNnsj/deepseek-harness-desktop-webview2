use crate::{AppHandle, Webview};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}},
};
use tauri::Manager;
use tauri::{Emitter, Runtime, Url, webview::DownloadEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::config;
use crate::desktop::payload::DownloadFinishedPayload;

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
            let _ = webview.emit("harness-download-finished", payload);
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
const NAVIGATION_GLOBAL: &str = "__DSH_NAVIGATION__";

fn harness_guest_url(value: &str) -> Result<Url, String> {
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
pub fn activate_window(webview: Webview) -> Result<(), String> {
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
                .try_state::<super::window_session::WindowRegistry>()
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

#[derive(Clone, Default, serde::Serialize)]
struct HarnessDocument {
    label: String,
    loaded: bool,
    alive: bool,
    crashed: bool,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    revision: u64,
    #[serde(skip)]
    closed: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebviewLoadState {
    Started,
    Finished,
    Failed,
    ProcessGone,
}

impl HarnessDocument {
    fn advance(&mut self, event: WebviewLoadState) -> u64 {
        self.revision += 1;
        self.loaded = event == WebviewLoadState::Finished;
        self.alive = false;
        self.crashed = matches!(
            event,
            WebviewLoadState::Failed | WebviewLoadState::ProcessGone
        );
        self.revision
    }

    fn confirm(&mut self, revision: u64, alive: bool) -> bool {
        if self.closed || self.revision != revision || !self.loaded {
            return false;
        }
        self.alive = alive;
        true
    }

    fn emit(&self, app: &AppHandle) {
        if !self.closed {
            let _ = app.emit_to(
                tauri::EventTarget::window(&self.owner),
                "harness-webview-state",
                self,
            );
        }
    }
}

#[derive(Default)]
struct HarnessDocuments(Mutex<HashMap<String, Arc<Mutex<HarnessDocument>>>>);

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteShellState {
    pub machine_id: String,
    pub trusted_origin: String,
}

/// 壳层远端目标状态变更事件；状态写入后推给对应窗口。
const REMOTE_SHELL_STATE_EVENT: &str = "remote-shell-state-changed";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct HarnessRestartOperation {
    id: String,
    phase: HarnessRestartPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum HarnessRestartPhase {
    Leaving,
    Stopping,
    Loading,
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessRestartOutcome {
    Success,
    Error,
}

struct HarnessRestart {
    operation: HarnessRestartOperation,
    profile: String,
    source_url: Url,
    session_id: Option<u64>,
    bootstrap_url: Option<Url>,
    target_url: Option<Url>,
    stop_guard: Arc<tokio::sync::Mutex<()>>,
    stop_error: Option<String>,
}

static HARNESS_RESTART_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct HarnessRestarts(HashMap<String, HarnessRestart>);

impl HarnessRestarts {
    #[cfg_attr(not(test), allow(dead_code))]
    fn begin(&mut self, window: &str, profile: String, source_url: Url) -> HarnessRestartOperation {
        self.begin_with_session(window, profile, source_url, None)
    }

    fn begin_for_session(
        &mut self,
        window: &str,
        profile: String,
        source_url: Url,
        session_id: u64,
    ) -> HarnessRestartOperation {
        self.begin_with_session(window, profile, source_url, Some(session_id))
    }

    fn begin_with_session(
        &mut self,
        window: &str,
        profile: String,
        source_url: Url,
        session_id: Option<u64>,
    ) -> HarnessRestartOperation {
        let operation = HarnessRestartOperation {
            id: format!("restart-{}", HARNESS_RESTART_SEQUENCE.fetch_add(1, Ordering::Relaxed)),
            phase: HarnessRestartPhase::Leaving,
        };
        self.0.insert(window.to_owned(), HarnessRestart {
            operation: operation.clone(), profile, source_url, session_id,
            bootstrap_url: None, target_url: None,
            stop_guard: Arc::default(), stop_error: None,
        });
        operation
    }

    fn forget(&mut self, window: &str) {
        self.0.remove(window);
    }

    fn forget_session(&mut self, window: &str, session_id: u64) {
        if self.0.get(window).is_some_and(|restart| restart.session_id == Some(session_id)) {
            self.0.remove(window);
        }
    }

    fn current(&mut self, window: &str, profile: &str) -> Option<&mut HarnessRestart> {
        if self.0.get(window).is_some_and(|restart| restart.profile != profile) {
            self.0.remove(window);
        }
        self.0.get_mut(window)
    }

    fn get(&mut self, window: &str, profile: &str) -> Option<HarnessRestartOperation> {
        self.current(window, profile).map(|restart| restart.operation.clone())
    }

    fn prepare(&mut self, window: &str, profile: &str, id: &str, source: &Url, bootstrap: Url) -> bool {
        let Some(restart) = self.current(window, profile) else { return false; };
        if restart.operation.id != id || restart.source_url != *source
            || restart.operation.phase != HarnessRestartPhase::Leaving
        {
            return false;
        }
        restart.bootstrap_url = Some(bootstrap);
        true
    }

    fn claim_stop(&mut self, window: &str, profile: &str, id: &str, url: &Url) -> Result<bool, String> {
        let restart = self.current(window, profile).ok_or("HARNESS_RESTART_STALE")?;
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

    fn complete_stop(&mut self, window: &str, profile: &str, id: &str, result: Result<(), String>) -> bool {
        let Some(restart) = self.current(window, profile) else { return false; };
        if restart.operation.id != id || restart.operation.phase != HarnessRestartPhase::Stopping {
            return false;
        }
        match result {
            Ok(()) => restart.operation.phase = HarnessRestartPhase::Loading,
            Err(error) => restart.stop_error = Some(error),
        }
        true
    }

    fn bind_target(&mut self, window: &str, profile: &str, id: &str, url: &Url) {
        if let Some(restart) = self.current(window, profile)
            && restart.operation.id == id
            && restart.operation.phase == HarnessRestartPhase::Loading
        {
            restart.target_url = Some(url.clone());
        }
    }

    fn finish(
        &mut self,
        window: &str,
        profile: &str,
        id: &str,
        outcome: HarnessRestartOutcome,
        url: &Url,
    ) -> bool {
        let Some(restart) = self.current(window, profile) else { return false; };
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
        self.0.remove(window);
        true
    }
}

#[derive(Default)]
struct HarnessRestartState(Mutex<HarnessRestarts>);

fn harness_bootstrap_origin(url: &Url) -> Result<String, String> {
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

fn remember_harness_bootstrap(app: &AppHandle, webview: &Webview) -> Result<(), String> {
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let packaged = (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost"));
    let dev = cfg!(debug_assertions) && app.config().build.dev_url.as_ref()
        .is_some_and(|dev| dev.origin() == url.origin());
    if packaged || dev {
        let session = super::window_session::ensure_registry(app)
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
    if let Some(state) = app.try_state::<HarnessRestartState>() {
        state.0.lock().unwrap_or_else(|error| error.into_inner()).forget(window);
    }
}

pub(crate) fn forget_harness_restart_for_session<R: Runtime>(
    app: &crate::AppHandle<R>,
    window: &str,
    session_id: u64,
) {
    if let Some(state) = app.try_state::<HarnessRestartState>() {
        state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .forget_session(window, session_id);
    }
}

#[tauri::command]
pub fn begin_harness_restart(app: AppHandle, webview: Webview) -> Result<HarnessRestartOperation, String> {
    require_shell(&webview)?;
    let source_url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let session_id = super::window_session::ensure_registry(&app)
        .get_or_create(window.label())
        .id;
    app.manage(HarnessRestartState::default());
    let state = app.state::<HarnessRestartState>();
    Ok(state.0.lock().unwrap_or_else(|error| error.into_inner())
        .begin_for_session(window.label(), profile, source_url, session_id))
}

#[tauri::command]
pub fn get_harness_restart(app: AppHandle, webview: Webview) -> Result<Option<HarnessRestartOperation>, String> {
    require_shell(&webview)?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let Some(state) = app.try_state::<HarnessRestartState>() else { return Ok(None); };
    Ok(state.0.lock().unwrap_or_else(|error| error.into_inner()).get(window.label(), &profile))
}

#[tauri::command]
pub async fn prepare_harness_restart(app: AppHandle, webview: Webview, id: String) -> Result<bool, String> {
    require_shell(&webview)?;
    remember_harness_bootstrap(&app, &webview)?;
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let bootstrap = app
        .try_state::<super::window_session::WindowRegistry>()
        .and_then(|registry| registry.get(window.label()))
        .and_then(|session| {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .bootstrap_url
                .clone()
        })
        .ok_or("HARNESS_RESTART_BOOTSTRAP_MISSING")?;
    let Some(state) = app.try_state::<HarnessRestartState>() else { return Ok(false); };
    if !state.0.lock().unwrap_or_else(|error| error.into_inner())
        .prepare(window.label(), &profile, &id, &url, bootstrap.clone())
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
pub async fn resume_harness_restart(app: AppHandle, webview: Webview, id: String) -> Result<bool, String> {
    require_shell(&webview)?;
    let label = webview.window().label().to_owned();
    let profile = crate::service::workflow::instances::window_profile(&app, &label);
    let state = app.try_state::<HarnessRestartState>().ok_or("HARNESS_RESTART_STALE")?;
    let guard = {
        let mut restarts = state.0.lock().unwrap_or_else(|error| error.into_inner());
        let restart = restarts.current(&label, &profile).ok_or("HARNESS_RESTART_STALE")?;
        if restart.operation.id != id {
            return Err("HARNESS_RESTART_STALE".into());
        }
        Arc::clone(&restart.stop_guard)
    };
    let _stop = guard.lock().await;
    if crate::service::workflow::instances::window_profile(&app, &label) != profile {
        forget_harness_restart(&app, &label);
        return Err("HARNESS_RESTART_PROFILE_CHANGED".into());
    }
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let claimed = state.0.lock().unwrap_or_else(|error| error.into_inner())
        .claim_stop(&label, &profile, &id, &url)?;
    if !claimed {
        return Ok(true);
    }
    let result = crate::service::workflow::instances::scope(profile.clone(),
        crate::service::workflow::stop(app.clone()),
    ).await;
    if crate::service::workflow::instances::window_profile(&app, &label) != profile {
        forget_harness_restart(&app, &label);
        return Err("HARNESS_RESTART_PROFILE_CHANGED".into());
    }
    if !state.0.lock().unwrap_or_else(|error| error.into_inner())
        .complete_stop(&label, &profile, &id, result.clone())
    {
        return Err("HARNESS_RESTART_STALE".into());
    }
    result?;
    Ok(true)
}

#[tauri::command]
pub fn finish_harness_restart(
    app: AppHandle,
    webview: Webview,
    id: String,
    outcome: HarnessRestartOutcome,
) -> Result<bool, String> {
    require_shell(&webview)?;
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let window = webview.window();
    let profile = crate::service::workflow::instances::window_profile(&app, window.label());
    let Some(state) = app.try_state::<HarnessRestartState>() else { return Ok(false); };
    Ok(state.0.lock().unwrap_or_else(|error| error.into_inner())
        .finish(window.label(), &profile, &id, outcome, &url))
}

pub(crate) fn remote_shell_state<R: Runtime>(
    app: &crate::AppHandle<R>,
    label: &str,
) -> Option<RemoteShellState> {
    app.try_state::<super::window_session::WindowRegistry>()?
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
    forget_harness_restart(app, label);
    let registry = super::window_session::ensure_registry(app);
    let session = match state {
        Some(_) => Some(registry.get_or_create(label)),
        // 置空不新建会话，防止销毁后误建空壳 WindowSession。
        None => registry.get(label),
    };
    if let Some(session) = session {
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remote_shell = state;
    }
    // 状态变更即时推给该窗口的壳层；前端挂载时先拉一次初值，之后不再轮询。
    let snapshot = remote_shell_state(app, label);
    let _ = app.emit_to(label, REMOTE_SHELL_STATE_EVENT, snapshot);
}

/// 旧窗口实例的异步导航只能写回仍属于它的会话，避免销毁重建同 label 后被旧请求覆盖。
pub(crate) fn set_remote_shell_if_current<R: Runtime>(
    app: &crate::AppHandle<R>,
    label: &str,
    session_id: u64,
    state: Option<RemoteShellState>,
) -> bool {
    let registry = super::window_session::ensure_registry(app);
    if !registry.set_remote_shell_if_current(label, session_id, state) {
        return false;
    }
    forget_harness_restart_for_session(app, label, session_id);
    let snapshot = remote_shell_state(app, label);
    let _ = app.emit_to(label, REMOTE_SHELL_STATE_EVENT, snapshot);
    true
}

/// 宿主窗口没了，挂在它上面的 browser guest 也要一起收：登记还在而窗口已销毁时，
/// 下次 acquire 拿到的 lease 会指向一个永远不显示、也无法关闭的孤儿 webview。
pub(super) fn forget_browser_guests(app: &AppHandle, owner: &str) {
    close_browser_guests(app, |entry| entry.owner == owner);
}

pub(super) fn forget_window_browser_guests(app: &AppHandle, window_label: &str) {
    close_browser_guests(app, |entry| entry.window_label == window_label);
}

fn close_browser_guests(app: &AppHandle, matches: impl Fn(&BrowserGuestEntry) -> bool) {
    let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() else {
        return;
    };
    let entries = {
        let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
        guard.take_matching(matches)
    };
    for entry in &entries {
        if let Some(guest) = app.get_webview(&entry.label) {
            let _ = guest.close();
        }
    }
}

pub(super) fn forget_harness_documents(app: &AppHandle, owner: &str) {
    forget_harness_restart(app, owner);
    if let Some(documents) = app.try_state::<HarnessDocuments>() {
        let stale_labels: Vec<String> = documents
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, document)| document.lock().unwrap().owner == owner)
            .map(|(label, _)| label.clone())
            .collect();
        documents.0.lock().unwrap().retain(|_, document| {
            let mut document = document.lock().unwrap();
            if document.owner != owner {
                return true;
            }
            document.closed = true;
            false
        });
        // 窗口直接销毁（不走 release_harness_webview）时同步清视图参数缓存，避免残留。
        if !stale_labels.is_empty() {
            let mut cache = last_harness_view_params().lock().unwrap_or_else(|error| error.into_inner());
            cache.retain(|label, _| !stale_labels.contains(label));
        }
    }
}

#[tauri::command]
pub async fn host_harness_document(
    app: AppHandle,
    webview: Webview,
    url: String,
) -> Result<(), String> {
    host_harness_document_unless(&app, webview, url, || true, None)
        .await
        .map(|_| ())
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
    let registry = super::window_session::ensure_registry(app);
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
    let restart = app.try_state::<HarnessRestartState>().and_then(|state| {
        state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(webview.window().label(), &profile)
    });
    let host = authenticate_harness_host(app, &webview, &url).await;
    if !still_current() || !registry.is_current(webview.label(), session_id) {
        return Ok(false);
    }
    let host = host?;
    if crate::service::workflow::instances::window_profile(app, webview.window().label())
        != profile
    {
        forget_harness_restart_for_session(app, webview.window().label(), session_id);
        return Err("HARNESS_DOCUMENT_PROFILE_CHANGED".into());
    }
    let launch_url = Url::parse(host.launch_url())
        .map_err(|error| format!("HARNESS_AUTH_BIND_FAILED: {error}"))?;
    session
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .hosted_origin = Some(url.origin().ascii_serialization());
    if let Some(operation) = restart
        && let Some(state) = app.try_state::<HarnessRestartState>()
    {
        state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .bind_target(webview.window().label(), &profile, &operation.id, &url);
    }
    webview.navigate(launch_url).map_err(|error| error.to_string())?;
    Ok(true)
}

async fn authenticate_harness_host(
    app: &AppHandle,
    webview: &Webview,
    url: &Url,
) -> Result<crate::service::workflow::auth::AuthenticatedWebHost, String> {
    let profile = crate::service::workflow::instances::window_profile(app, webview.window().label());
    let port = crate::service::workflow::instances::scope_sync(profile.clone(), || {
        crate::service::workflow::instances::port(app)
    });
    if url.port() != Some(port) {
        return Err("HARNESS_DOCUMENT_ORIGIN_MISMATCH".into());
    }
    crate::service::workflow::instances::scope(profile,
        crate::service::workflow::auth::authenticated_host(app, port),
    ).await
}

fn register_harness_document(
    app: &AppHandle,
    label: &str,
    owner: &str,
    url: &Url,
) -> (Arc<Mutex<HarnessDocument>>, String) {
    app.manage(HarnessDocuments::default());
    let document = Arc::new(Mutex::new(HarnessDocument {
        label: label.to_owned(),
        owner: owner.to_owned(),
        ..Default::default()
    }));
    app.state::<HarnessDocuments>()
        .0
        .lock()
        .unwrap()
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
) -> Result<(), String> {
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
    // 脏检查：窗口缩放期间前端高频调用本命令，无变化的参数不重复打原生层
    // （set_bounds/set_zoom/show 都会放大 WebView2 重排），快照也只在首次
    // 就绪或可见性变化时广播。
    let params = (x, y, width, height, visible, zoom_factor);
    let prev = {
        let cache = last_harness_view_params().lock().unwrap_or_else(|error| error.into_inner());
        cache.get(&label).copied()
    };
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
    {
        let mut cache = last_harness_view_params().lock().unwrap_or_else(|error| error.into_inner());
        cache.insert(label.clone(), params);
    }
    if prev.is_none() || visibility_changed {
        let snapshot = app.try_state::<HarnessDocuments>().and_then(|documents| {
            documents
                .0
                .lock()
                .unwrap()
                .get(&label)
                .map(|document| document.lock().unwrap().clone())
        });
        if let Some(snapshot) = snapshot {
            snapshot.emit(&app);
        }
    }
    Ok(())
}

/// `update_harness_webview` 上次已应用参数的进程内缓存（label → x/y/w/h/visible/zoom）。
static LAST_HARNESS_VIEW_PARAMS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (f64, f64, f64, f64, bool, f64)>>,
> = std::sync::OnceLock::new();

fn last_harness_view_params(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (f64, f64, f64, f64, bool, f64)>> {
    LAST_HARNESS_VIEW_PARAMS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[tauri::command]
pub async fn prepare_harness_webview(
    app: AppHandle,
    webview: Webview,
    url: String,
    navigation: Option<serde_json::Value>,
) -> Result<String, String> {
    require_shell(&webview)?;
    let url = harness_guest_url(&url)?;
    let remote = webview.label().starts_with("remote-");
    let host = if remote {
        None
    } else {
        Some(authenticate_harness_host(&app, &webview, &url).await?)
    };
    static NEXT_GUEST: AtomicU64 = AtomicU64::new(1);
    let label = format!("harness-{}", NEXT_GUEST.fetch_add(1, Ordering::Relaxed));
    let initial_url = match host.as_ref() {
        Some(host) => Url::parse(host.launch_url()).map_err(|error| error.to_string())?,
        None => url.clone(),
    };
    let (document, proof) = register_harness_document(&app, &label, webview.window().label(), &url);
    let origin = url.origin();
    let app_handle = app.clone();
    let load_app = app.clone();
    let browser_script = super::builder::injected_script(super::builder::InjectedScript::Browser)
        .map_err(|error| error.to_string())?;
    let open_in_app_script = if remote {
        String::new()
    } else {
        super::builder::injected_script(super::builder::InjectedScript::OpenInApp)
            .map_err(|error| error.to_string())?
    };
    let plugin_boot_script = if remote {
        String::new()
    } else {
        super::builder::injected_script(super::builder::InjectedScript::PluginBoot)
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
        .initialization_script(super::builder::native_notifications_script(&app))
        .initialization_script(super::builder::page_locale_script(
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
            if let Some(documents) = app.try_state::<HarnessDocuments>() {
                documents.0.lock().unwrap().remove(&label);
            }
            return Err(error.to_string());
        }
    };
    if let Err(error) = guest.hide() {
        let _ = release_harness_webview(app.clone(), webview, label.clone()).await;
        return Err(error.to_string());
    }
    Ok(label)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserGuestReservation {
    pub lease: String,
    pub partition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserGuestError {
    code: i32,
    description: String,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserGuestStatus {
    lease: String,
    url: String,
    title: String,
    loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    error: Option<BrowserGuestError>,
}

struct BrowserGuestEntry {
    owner: String,
    window_label: String,
    label: String,
    history: Vec<String>,
    cursor: usize,
    title: String,
    loading: bool,
    error: Option<BrowserGuestError>,
    data_directory: std::path::PathBuf,
    last_bounds: Option<(f64, f64, f64, f64, bool)>,
}

impl BrowserGuestEntry {
    fn status(&self, lease: &str) -> BrowserGuestStatus {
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
    fn commit(&mut self, url: String) {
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

fn browser_guest_error(status: i32) -> Option<BrowserGuestError> {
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

#[derive(Default)]
struct BrowserGuestState {
    leases: HashMap<String, BrowserGuestEntry>,
    /// 正在被一键清理删除的 guest 数据目录：acquire 在此期间不得为同目录登记 lease。
    reserved_dirs: HashSet<std::path::PathBuf>,
}

impl BrowserGuestState {
    fn take_matching(&mut self, matches: impl Fn(&BrowserGuestEntry) -> bool) -> Vec<BrowserGuestEntry> {
        let leases: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, entry)| matches(entry))
            .map(|(lease, _)| lease.clone())
            .collect();
        leases
            .into_iter()
            .filter_map(|lease| self.leases.remove(&lease))
            .collect()
    }
}

/// 一键清理扫描到的 browser guest 缓存候选（删除包含登录数据，只在用户手动确认时执行）。
pub(crate) struct BrowserGuestCleanupScan {
    /// 无活跃 lease 的 `dsh-browser-*` 数据目录与体积，待删除。
    pub candidates: Vec<(std::path::PathBuf, u64)>,
    /// 仍有活跃 lease、跳过的目录数量。
    pub in_use_dirs: usize,
}

/// `browser/` 根下的全部 `dsh-browser-*` 数据目录（不含符号链接），按路径排序。
fn browser_guest_dirs(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("dsh-browser-"))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !path.is_symlink())
        .collect();
    dirs.sort();
    dirs
}

/// 无 lease 的 guest 数据目录（进程退出后残留或已关闭面板的闲置缓存）。
fn orphan_browser_guest_dirs(
    root: &std::path::Path,
    live: &std::collections::HashSet<std::path::PathBuf>,
) -> Vec<std::path::PathBuf> {
    browser_guest_dirs(root)
        .into_iter()
        .filter(|dir| !live.contains(dir))
        .collect()
}

fn live_browser_guest_dirs(app: &AppHandle) -> std::collections::HashSet<std::path::PathBuf> {
    let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() else {
        return std::collections::HashSet::new();
    };
    let guard = state.lock().unwrap_or_else(|error| error.into_inner());
    guard
        .leases
        .values()
        .map(|entry| entry.data_directory.clone())
        .chain(guard.reserved_dirs.iter().cloned())
        .collect()
}

/// 该 guest 数据目录是否仍有活跃 lease（正在打开的浏览器面板）。
pub(crate) fn browser_guest_dir_in_use(app: &AppHandle, dir: &std::path::Path) -> bool {
    live_browser_guest_dirs(app).contains(dir)
}

/// 扫描可清理的 guest 缓存目录并统计体积（同步遍历，调用方应放进 `spawn_blocking`）。
pub(crate) fn scan_browser_guest_cleanup(app: &AppHandle) -> Result<BrowserGuestCleanupScan, String> {
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("browser");
    let live = live_browser_guest_dirs(app);
    let in_use_dirs = browser_guest_dirs(&root)
        .iter()
        .filter(|dir| live.contains(*dir))
        .count();
    let candidates = orphan_browser_guest_dirs(&root, &live)
        .into_iter()
        .map(|dir| {
            let bytes = crate::service::download::dir_size_bytes(&dir);
            (dir, bytes)
        })
        .collect();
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
fn try_reserve_browser_guest_dir(app: &AppHandle, dir: &std::path::Path) -> bool {
    if app.try_state::<Mutex<BrowserGuestState>>().is_none() {
        app.manage(Mutex::new(BrowserGuestState::default()));
    }
    let state = app.state::<Mutex<BrowserGuestState>>();
    let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
    if guard.reserved_dirs.contains(dir)
        || guard
            .leases
            .values()
            .any(|entry| entry.data_directory == dir)
    {
        return false;
    }
    guard.reserved_dirs.insert(dir.to_path_buf());
    true
}

fn release_browser_guest_dir_reservation(app: &AppHandle, dir: &std::path::Path) {
    let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() else {
        return;
    };
    let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
    guard.reserved_dirs.remove(dir);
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
    release_browser_guest_dir_reservation(app, dir);
    outcome
}

/// acquire 失败回滚：目录是本次刚建的、且没有其它 lease 正在使用（并发 acquire
/// 同一 key 时对方已登记 lease）时才删这个空目录；目录非空时 remove_dir 自然失败。
async fn rollback_created_guest_dir(app: &AppHandle, dir: &std::path::Path, created_fresh: bool) {
    if !created_fresh || browser_guest_dir_in_use(app, dir) {
        return;
    }
    let failed_dir = dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir(failed_dir)).await;
}

fn browser_guest_update(app: &AppHandle, lease: &str, change: impl FnOnce(&mut BrowserGuestEntry)) {
    let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() else {
        return;
    };
    let (owner, status) = {
        let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
        let Some(entry) = guard.leases.get_mut(lease) else {
            return;
        };
        change(entry);
        (entry.owner.clone(), entry.status(lease))
    };
    let _ = app.emit_to(
        tauri::EventTarget::webview(owner),
        "dsh-browser-guest-state",
        status,
    );
}

fn browser_guest_label(app: &AppHandle, owner: &str, lease: &str) -> Result<String, String> {
    let state = app
        .try_state::<Mutex<BrowserGuestState>>()
        .ok_or("BROWSER_GUEST_NOT_FOUND")?;
    let guard = state.lock().unwrap_or_else(|error| error.into_inner());
    match guard.leases.get(lease) {
        Some(entry) if entry.owner == owner => Ok(entry.label.clone()),
        _ => Err("BROWSER_GUEST_NOT_FOUND".into()),
    }
}

fn require_browser_guest_caller(webview: &Webview) -> Result<(), String> {
    if webview.label() == webview.window().label() || webview.label().starts_with("harness-") {
        Ok(())
    } else {
        Err("BROWSER_GUEST_FORBIDDEN".into())
    }
}

// WebView2 只在 NavigationCompleted 上暴露导航错误；wry 的 on_page_load 丢掉了它，
// 所以这里自己挂 COM 事件，把失败原因转成前端认识的 Chromium 错误码。
#[cfg(windows)]
fn watch_browser_guest_navigation(app: AppHandle, guest: &tauri::Webview, lease: String) {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_ERROR_STATUS;
    use webview2_com::NavigationCompletedEventHandler;
    let _ = guest.with_webview(move |platform| {
        let core = unsafe { platform.controller().CoreWebView2() };
        let Ok(core) = core else {
            return;
        };
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
            if unsafe { args.WebErrorStatus(&mut status) }.is_err() {
                return Ok(());
            }
            let code = status.0;
            browser_guest_update(&app, &lease, move |entry| {
                entry.error = browser_guest_error(code);
            });
            Ok(())
        }));
        let mut token = 0;
        unsafe {
            let _ = core.add_NavigationCompleted(&handler, &mut token);
        }
    });
}

#[tauri::command]
pub async fn acquire_browser_guest(
    webview: Webview,
    workspace: String,
) -> Result<BrowserGuestReservation, String> {
    require_browser_guest_caller(&webview)?;
    let trimmed = workspace.trim();
    if trimmed.is_empty() {
        return Err("BROWSER_GUEST_INVALID_WORKSPACE: workspace must not be empty".into());
    }
    let key = super::session_key::authenticated_session_key(webview.label(), trimmed);
    // 契约里保留 Electron 的分区名（前端只转发）；WebView2 的隔离靠下面的 data_directory。
    let partition = format!("persist:dsh-browser-{key}");
    let app = webview.app_handle().clone();
    if app.try_state::<Mutex<BrowserGuestState>>().is_none() {
        app.manage(Mutex::new(BrowserGuestState::default()));
    }
    static NEXT_GUEST: AtomicU64 = AtomicU64::new(1);
    let lease = format!("browser-{}", NEXT_GUEST.fetch_add(1, Ordering::Relaxed));
    let data_directory = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("browser")
        .join(format!("dsh-browser-{key}"));
    // 建目录前先快速预检：一键清理正在删除该目录时直接拒绝，避免先建空壳再被拒。
    {
        let state = app.state::<Mutex<BrowserGuestState>>();
        let guard = state.lock().unwrap_or_else(|error| error.into_inner());
        if guard.reserved_dirs.contains(&data_directory) {
            return Err("BROWSER_GUEST_CLEANUP_IN_PROGRESS: guest cache is being cleaned up, please retry".into());
        }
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
    let owner = webview.label().to_owned();
    // 一键清理正在删除这个目录时拒绝登记，等清理结束由前端重试即可。
    // 预检之后目录可能被清理预留抢占：锁外回滚本次刚建的空壳，别留空目录。
    let cleanup_in_progress = {
        let state = app.state::<Mutex<BrowserGuestState>>();
        let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
        if guard.reserved_dirs.contains(&data_directory) {
            true
        } else {
            guard.leases.insert(
                lease.clone(),
                BrowserGuestEntry {
                    owner: owner.clone(),
                    window_label: webview.window().label().to_owned(),
                    label: lease.clone(),
                    history: Vec::default(),
                    cursor: 0,
                    title: String::default(),
                    loading: false,
                    error: None,
                    data_directory: data_directory.clone(),
                    last_bounds: None,
                },
            );
            false
        }
    };
    if cleanup_in_progress {
        rollback_created_guest_dir(&app, &data_directory, created_fresh).await;
        return Err("BROWSER_GUEST_CLEANUP_IN_PROGRESS: guest cache is being cleaned up, please retry".into());
    }
    let blank = Url::parse("about:blank").map_err(|error| error.to_string())?;
    let load_app = app.clone();
    let load_lease = lease.clone();
    let title_app = app.clone();
    let title_lease = lease.clone();
    let window_app = app.clone();
    let window_lease = lease.clone();
    let window_owner = owner.clone();
    let mut builder = tauri::WebviewBuilder::new(&lease, tauri::WebviewUrl::External(blank))
        .data_directory(data_directory.clone())
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .on_navigation(move |url| browser_guest_navigation_allowed(url))
        .on_new_window(move |url, _| {
            if matches!(url.scheme(), "http" | "https") {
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
            browser_guest_update(&load_app, &load_lease, move |entry| {
                entry.loading = loading;
                if loading {
                    entry.error = None;
                } else {
                    entry.commit(url);
                }
            });
        })
        .on_document_title_changed(move |_view, title| {
            browser_guest_update(&title_app, &title_lease, move |entry| {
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
            if let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() {
                state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .leases
                    .remove(&lease);
            }
            rollback_created_guest_dir(&app, &data_directory, created_fresh).await;
            return Err(error.to_string());
        }
    };
    if let Err(error) = guest.hide() {
        let _ = guest.close();
        if let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() {
            state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .leases
                .remove(&lease);
        }
        rollback_created_guest_dir(&app, &data_directory, created_fresh).await;
        return Err(error.to_string());
    }
    #[cfg(windows)]
    watch_browser_guest_navigation(app.clone(), &guest, lease.clone());
    crate::desktop::deep_link::drain_pending_oauth(&app, webview.label());
    Ok(BrowserGuestReservation { lease, partition })
}

fn browser_guest_navigation_allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none()
}

#[tauri::command]
pub async fn navigate_browser_guest(
    webview: Webview,
    lease: String,
    url: String,
) -> Result<(), String> {
    let app = webview.app_handle().clone();
    let label = browser_guest_label(&app, webview.label(), &lease)?;
    let parsed = Url::parse(&url).map_err(|error| format!("BROWSER_GUEST_INVALID_URL: {error}"))?;
    if !browser_guest_navigation_allowed(&parsed) {
        return Err("BROWSER_GUEST_INVALID_URL: only http(s) without credentials is allowed".into());
    }
    let guest = app.get_webview(&label).ok_or("BROWSER_GUEST_NOT_FOUND")?;
    guest.navigate(parsed).map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn browser_guest_history(
    webview: Webview,
    lease: String,
    action: String,
) -> Result<(), String> {
    let app = webview.app_handle().clone();
    let label = browser_guest_label(&app, webview.label(), &lease)?;
    if action == "clear" {
        browser_guest_update(&app, &lease, |entry| {
            if let Some(current) = entry.history.get(entry.cursor).cloned() {
                entry.history = vec![current];
            }
            entry.cursor = 0;
        });
        return Ok(());
    }
    let target = {
        let state = app
            .try_state::<Mutex<BrowserGuestState>>()
            .ok_or("BROWSER_GUEST_NOT_FOUND")?;
        let guard = state.lock().unwrap_or_else(|error| error.into_inner());
        let entry = guard.leases.get(&lease).ok_or("BROWSER_GUEST_NOT_FOUND")?;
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
            guest.navigate(parsed).map_err(|error| error.to_string())
        }
        None => guest.reload().map_err(|error| error.to_string()),
    }
}

#[tauri::command]
pub async fn update_browser_guest(
    webview: Webview,
    lease: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    visible: bool,
) -> Result<(), String> {
    if ![x, y, width, height].iter().all(|value| value.is_finite()) || width < 0. || height < 0. {
        return Err("BROWSER_GUEST_INVALID_BOUNDS".into());
    }
    let app = webview.app_handle().clone();
    let label = browser_guest_label(&app, webview.label(), &lease)?;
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
    let already_applied = app.try_state::<Mutex<BrowserGuestState>>().is_some_and(|state| {
        let guard = state.lock().unwrap_or_else(|error| error.into_inner());
        guard
            .leases
            .get(&lease)
            .is_some_and(|entry| entry.last_bounds == Some(bounds_key))
    });
    if already_applied {
        return Ok(());
    }
    let record_bounds = |app: &AppHandle| {
        if let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() {
            let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(entry) = guard.leases.get_mut(&lease) {
                entry.last_bounds = Some(bounds_key);
            }
        }
    };
    if !visible || width == 0. || height == 0. {
        guest.hide().map_err(|error| error.to_string())?;
        record_bounds(&app);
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
    record_bounds(&app);
    Ok(())
}

/// 界面缩放变更后使全部 guest 的 bounds 缓存失效，下一次 `update_browser_guest`
/// 必定按新 zoom 重算逻辑矩形（JS 侧 ResizeObserver/scroll 会自然补推一次）。
pub(crate) fn clear_browser_guest_bounds_cache(app: &AppHandle) {
    if let Some(state) = app.try_state::<Mutex<BrowserGuestState>>() {
        let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
        for entry in guard.leases.values_mut() {
            entry.last_bounds = None;
        }
    }
}

#[tauri::command]
pub async fn release_browser_guest(webview: Webview, lease: String) -> Result<(), String> {
    let app = webview.app_handle().clone();
    let removed = app.try_state::<Mutex<BrowserGuestState>>().and_then(|state| {
        let mut guard = state.lock().unwrap_or_else(|error| error.into_inner());
        let owned = guard
            .leases
            .get(&lease)
            .is_some_and(|entry| entry.owner == webview.label());
        if !owned {
            return None;
        }
        // 分区目录按 #78 保留登录态，释放只关 webview 不删目录；手动一键清理时另行删除。
        let entry = guard.leases.remove(&lease)?;
        Some(entry)
    });
    if let Some(entry) = removed {
        if let Some(guest) = app.get_webview(&entry.label) {
            let _ = guest.close();
        }
    }
    Ok(())
}

fn harness_capability(label: &str, url: &Url) -> Result<serde_json::Value, String> {
    let mut capability: serde_json::Value =
        serde_json::from_str(include_str!("../../capabilities/default.json"))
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

fn loopback_origin(url: &Url) -> Option<String> {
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

pub(super) fn grant_shell_origin_capability(app: &crate::AppHandle, label: &str, url: &Url) {
    let Some(origin) = loopback_origin(url) else {
        return;
    };
    let Ok(mut capability) =
        serde_json::from_str::<serde_json::Value>(include_str!("../../capabilities/default.json"))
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
pub async fn release_harness_webview(
    app: AppHandle,
    webview: Webview,
    label: String,
) -> Result<(), String> {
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
    if let Some(documents) = app.try_state::<HarnessDocuments>()
        && let Some(document) = documents.0.lock().unwrap().remove(&label)
    {
        document.lock().unwrap().closed = true;
    }
    forget_browser_guests(&app, &label);
    {
        let mut cache = last_harness_view_params().lock().unwrap_or_else(|error| error.into_inner());
        cache.remove(&label);
    }
    Ok(())
}

#[cfg(test)]
mod harness_restart_tests {
    use super::HarnessRestartOutcome::{Error, Success};
    use super::{
        HarnessRestartOperation, HarnessRestartPhase, HarnessRestarts, Url,
        harness_bootstrap_origin,
    };

    fn source() -> Url {
        Url::parse("http://127.0.0.1:3080/?startup=1").unwrap()
    }

    fn target() -> Url {
        Url::parse("http://127.0.0.1:3080/?startup=2").unwrap()
    }

    fn bootstrap() -> Url {
        Url::parse("http://localhost:1420/?shell=initial").unwrap()
    }

    fn pending() -> (HarnessRestarts, HarnessRestartOperation) {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(state.prepare("main", "profile-a", &operation.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(state.complete_stop("main", "profile-a", &operation.id, Ok(())));
        state.bind_target("main", "profile-a", &operation.id, &target());
        let operation = state.get("main", "profile-a").unwrap();
        (state, operation)
    }

    #[test]
    fn session_scoped_forget_preserves_recreated_window_restart() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin_for_session("main", "profile-a".into(), source(), 7);
        state.forget_session("main", 8);
        assert_eq!(state.get("main", "profile-a"), Some(operation.clone()));
        state.forget_session("main", 7);
        assert!(state.get("main", "profile-a").is_none());
    }

    #[test]
    fn bootstrap_origin_preserves_custom_scheme_host_and_port_without_document_path() {
        for (document, expected) in [
            ("tauri://localhost/index.html?boot=1#shell", "tauri://localhost"),
            ("app-shell://desktop:2345/nested/index.html?boot=1#shell", "app-shell://desktop:2345"),
            ("http://localhost:1420/nested/?boot=1#shell", "http://localhost:1420"),
            ("http://tauri.localhost/index.html?boot=1", "http://tauri.localhost"),
            ("https://shell.example:8443/index.html#shell", "https://shell.example:8443"),
        ] {
            assert_eq!(harness_bootstrap_origin(&Url::parse(document).unwrap()), Ok(expected.into()));
        }
    }

    #[test]
    fn stale_id_cannot_finish_or_replace_new_operation_target() {
        let (mut state, old) = pending();
        let current = state.begin("main", "profile-a".into(), source());
        state.bind_target("main", "profile-a", &old.id, &target());
        assert!(!state.finish("main", "profile-a", &old.id, Error, &source()));
        assert!(!state.finish("main", "profile-a", &current.id, Success, &target()));
        assert_eq!(state.get("main", "profile-a"), Some(current));
    }

    #[test]
    fn profile_mismatch_drops_operation_even_after_switching_back() {
        let (mut state, operation) = pending();
        assert!(!state.finish("main", "profile-b", &operation.id, Success, &target()));
        assert_eq!(state.get("main", "profile-a"), None);
    }

    #[test]
    fn wrong_window_cannot_finish_owned_operation() {
        let (mut state, operation) = pending();
        assert!(!state.finish("extra", "profile-a", &operation.id, Success, &target()));
        assert_eq!(state.get("main", "profile-a"), Some(operation));
    }

    #[test]
    fn old_source_document_cannot_finish_success() {
        let (mut state, operation) = pending();
        assert!(!state.finish("main", "profile-a", &operation.id, Success, &source()));
        assert_eq!(state.get("main", "profile-a"), Some(operation));
    }

    #[test]
    fn success_requires_exact_target_url() {
        let (mut state, operation) = pending();
        let other = Url::parse("http://127.0.0.1:3080/?startup=3").unwrap();
        assert!(!state.finish("main", "profile-a", &operation.id, Success, &other));
        assert!(state.finish("main", "profile-a", &operation.id, Success, &target()));
    }

    #[test]
    fn source_url_reused_as_target_cannot_finish_success() {
        let (mut state, operation) = pending();
        state.bind_target("main", "profile-a", &operation.id, &source());
        assert!(!state.finish("main", "profile-a", &operation.id, Success, &source()));
    }

    #[test]
    fn success_consumes_operation_exactly_once() {
        let (mut state, operation) = pending();
        assert!(state.finish("main", "profile-a", &operation.id, Success, &target()));
        assert!(!state.finish("main", "profile-a", &operation.id, Success, &target()));
        assert_eq!(state.get("main", "profile-a"), None);
    }

    #[test]
    fn error_can_finish_only_owned_source_or_target_once() {
        for url in [source(), target()] {
            let (mut state, operation) = pending();
            assert!(state.finish("main", "profile-a", &operation.id, Error, &url));
            assert!(!state.finish("main", "profile-a", &operation.id, Error, &url));
        }
    }

    #[test]
    fn error_from_another_document_cannot_consume_operation() {
        let (mut state, operation) = pending();
        let other = Url::parse("http://127.0.0.1:3080/?startup=3").unwrap();
        assert!(!state.finish("main", "profile-a", &operation.id, Error, &other));
        assert_eq!(state.get("main", "profile-a"), Some(operation));
    }

    #[test]
    fn error_before_navigation_can_finish_from_source() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(state.finish("main", "profile-a", &operation.id, Error, &source()));
    }

    #[test]
    fn forget_drops_only_owned_window_operation() {
        let (mut state, operation) = pending();
        let extra = state.begin("extra", "profile-a".into(), source());
        state.forget("main");
        assert!(!state.finish("main", "profile-a", &operation.id, Success, &target()));
        assert_eq!(state.get("extra", "profile-a"), Some(extra));
    }

    #[test]
    fn operation_response_serializes_only_id_and_phase() {
        let (_, operation) = pending();
        assert_eq!(serde_json::to_value(&operation).unwrap(), serde_json::json!({ "id": operation.id, "phase": "loading" }));
    }

    #[test]
    fn prepare_requires_matching_source_id_window_and_profile() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(!state.prepare("main", "profile-a", "stale", &source(), bootstrap()));
        assert!(!state.prepare("other", "profile-a", &operation.id, &source(), bootstrap()));
        assert!(!state.prepare("main", "profile-a", &operation.id, &target(), bootstrap()));
        assert!(!state.prepare("main", "profile-b", &operation.id, &source(), bootstrap()));
        assert_eq!(state.get("main", "profile-a"), None);
    }

    #[test]
    fn restart_already_in_bootstrap_can_prepare_and_resume_without_document_change() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), bootstrap());
        assert!(state.prepare("main", "profile-a", &operation.id, &bootstrap(), bootstrap()));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(state.complete_stop("main", "profile-a", &operation.id, Ok(())));
        assert_eq!(state.get("main", "profile-a").unwrap().phase, HarnessRestartPhase::Loading);
    }

    #[test]
    fn stop_can_be_claimed_only_from_prepared_bootstrap() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()).is_err());
        assert!(state.prepare("main", "profile-a", &operation.id, &source(), bootstrap()));
        for url in [source(), target()] {
            assert!(state.claim_stop("main", "profile-a", &operation.id, &url).is_err());
        }
        assert_eq!(state.get("main", "profile-a").unwrap().phase, HarnessRestartPhase::Leaving);
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(true));
        assert_eq!(state.get("main", "profile-a").unwrap().phase, HarnessRestartPhase::Stopping);
    }

    #[test]
    fn duplicate_claim_cannot_stop_twice_before_or_after_completion() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(state.prepare("main", "profile-a", &operation.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(true));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Err("HARNESS_RESTART_STOP_IN_PROGRESS".into()));
        assert!(state.complete_stop("main", "profile-a", &operation.id, Ok(())));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(false));
    }

    #[test]
    fn failed_stop_is_replayed_without_another_claim() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(state.prepare("main", "profile-a", &operation.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(state.complete_stop("main", "profile-a", &operation.id, Err("STOP_FAILED: fixture".into())));
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Err("STOP_FAILED: fixture".into()));
        assert!(state.finish("main", "profile-a", &operation.id, Error, &bootstrap()));
    }

    #[test]
    fn stale_stop_completion_does_not_mutate_replacement_operation() {
        let mut state = HarnessRestarts::default();
        let old = state.begin("main", "profile-a".into(), source());
        assert!(state.prepare("main", "profile-a", &old.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("main", "profile-a", &old.id, &bootstrap()), Ok(true));
        let current = state.begin("main", "profile-a".into(), source());
        assert!(!state.complete_stop("main", "profile-a", &old.id, Ok(())));
        assert_eq!(state.get("main", "profile-a"), Some(current));
    }

    #[test]
    fn target_cannot_be_bound_before_successful_stop() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        state.bind_target("main", "profile-a", &operation.id, &target());
        assert!(!state.finish("main", "profile-a", &operation.id, Success, &target()));
    }

    #[tokio::test]
    async fn duplicate_resume_guards_wait_until_first_stop_completes() {
        let mut state = HarnessRestarts::default();
        let operation = state.begin("main", "profile-a".into(), source());
        assert!(state.prepare("main", "profile-a", &operation.id, &source(), bootstrap()));
        let first = state.current("main", "profile-a").unwrap().stop_guard.clone();
        let duplicate = state.current("main", "profile-a").unwrap().stop_guard.clone();
        let first_lock = first.lock().await;
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(duplicate.try_lock().is_err());
        assert!(state.complete_stop("main", "profile-a", &operation.id, Ok(())));
        drop(first_lock);
        let _duplicate_lock = duplicate.lock().await;
        assert_eq!(state.claim_stop("main", "profile-a", &operation.id, &bootstrap()), Ok(false));
    }
}

#[cfg(test)]
#[test]
fn harness_document_discards_proof_after_navigation_crash_and_release() {
    use WebviewLoadState::{Started, Finished, Failed, ProcessGone};
    let mut document = HarnessDocument::default();
    let first = document.advance(Finished);
    assert!(document.confirm(first, true));
    assert!(document.alive);
    document.advance(Started);
    assert!(!document.loaded && !document.alive && !document.crashed);
    assert!(!document.confirm(first, true));
    for failure in [Failed, ProcessGone] {
        let revision = document.advance(Finished);
        document.advance(failure);
        assert!(document.crashed && !document.alive);
        assert!(!document.confirm(revision, true));
    }
    let current = document.advance(Finished);
    assert!(document.confirm(current, false));
    assert!(!document.alive);
    assert!(document.confirm(current, true));
    document.closed = true;
    assert!(!document.confirm(current, true));
}

#[cfg(test)]
#[test]
fn application_capabilities_separate_shell_and_harness_commands() {
    use tauri::ipc::Origin;

    let mut context = crate::application_context();
    let authority = context.runtime_authority_mut();
    let url = harness_guest_url("http://127.0.0.1:3080/?token=x").unwrap();
    authority
        .add_capability(harness_capability("harness-1", &url).unwrap().to_string())
        .unwrap();
    let allowed = |command: &str, webview: &str, origin: &Origin| {
        authority.resolve_access(command, "main", webview, origin).is_some()
    };
    let guest = Origin::Remote { url };
    let wrong_origin = Origin::Remote { url: Url::parse("http://127.0.0.1:3081/").unwrap() };
    for command in ["host_harness_document", "begin_harness_restart", "get_harness_restart", "prepare_harness_restart", "resume_harness_restart", "finish_harness_restart", "get_dsh_theme", "get_runtime_info", "read_service_logs", "quit_app", "update_app_config", "prepare_harness_webview", "update_harness_webview", "release_harness_webview"] {
        assert!(allowed(command, "main", &Origin::Local), "{command}");
        assert!(!allowed(command, "harness-1", &guest), "{command}");
    }
    for command in ["acquire_browser_guest", "navigate_browser_guest", "browser_guest_history", "update_browser_guest", "release_browser_guest", "open_external_url", "get_force_xwayland", "set_force_xwayland", "read_clipboard_text", "read_clipboard_native_image_state", "read_clipboard_paste_image", "write_clipboard_text"] {
        assert!(allowed(command, "harness-1", &guest), "{command}");
        assert!(!allowed(command, "harness-2", &guest), "{command}");
        assert!(!allowed(command, "harness-1", &wrong_origin), "{command}");
    }
}
#[cfg(test)]
#[test]
fn harness_guest_urls_require_an_explicit_loopback_port() {
    assert!(harness_guest_url("http://127.0.0.1:3080/?token=x").is_ok());
    for url in [
        "https://example.com/",
        "http://127.0.0.1/",
        "http://localhost:3080/",
        "http://user@127.0.0.1:3080/",
        "file:///tmp/index.html",
    ] {
        assert!(harness_guest_url(url).is_err(), "{url}");
    }
}

/// 「全屏右栏」窗口形态：壳层换用 `full-sidebar-navbar`，页面把右栏展开并切进全屏。
/// 载荷值同样与插件 `sidebar-fullwindow.ts` 逐字一致。
const PRESENTATION_FULL_SIDEBAR: &str = "full-sidebar";

/// 壳层导航栏「文件 → 新建窗口」：以同一 `index.html` 再开一个独立 webview 窗口。
///
/// 传入 `profile` 时新窗口绑定到该档案（档案面板「在新窗口打开」），由新窗口自己拉起
/// 该档案的服务；缺省沿用发起窗口的档案。
///
/// 异步命令（不占用主线程）是唯一安全的调用侧：`WebviewWindowBuilder::build()`
/// 需要主线程事件循环回包，主线程调用会死锁（与窗口创建路径同约束）。
#[tauri::command]
pub async fn create_app_window(
    app_handle: AppHandle,
    webview: Webview,
    session_id: Option<String>,
    presentation: Option<String>,
    sidebar_layout: Option<String>,
    profile: Option<String>,
) -> Result<(), String> {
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
    let _transition = crate::service::workflow::acquire_core_transition().await?;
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
    .map_err(|error| format!("WINDOW_CREATE_FAILED: {error}"))
}

/// 校验会话 id 与窗口形态并生成跳转脚本；JSON 序列化负责转义，避免把用户输入拼成可执行代码。
fn session_navigation_script(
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

fn sidebar_layout_script(origin: &str, layout: &str) -> String {
    let origin = serde_json::json!(origin);
    let layout = serde_json::json!(layout);
    format!("if (location.origin === {origin}) globalThis.{NAVIGATION_GLOBAL}.sidebarLayout = {layout};")
}

#[cfg(test)]
mod session_navigation_tests {
    use super::{NAVIGATION_GLOBAL, PRESENTATION_FULL_SIDEBAR, session_navigation_script, sidebar_layout_script};

    #[test]
    fn sidebar_layout_is_quoted_and_restricted_to_the_source_origin() {
        assert_eq!(
            sidebar_layout_script("http://127.0.0.1:3081", r#"{"title":"PR changes"}"#),
            r#"if (location.origin === "http://127.0.0.1:3081") globalThis.__DSH_NAVIGATION__.sidebarLayout = "{\"title\":\"PR changes\"}";"#
        );
    }

    fn payload_of(script: &str) -> serde_json::Value {
        let assignment = format!("globalThis.{NAVIGATION_GLOBAL} = ");
        let payload = script
            .strip_prefix(assignment.as_str())
            .and_then(|rest| rest.strip_suffix(';'))
            .expect("script is one global assignment");
        serde_json::from_str(payload).expect("payload is json")
    }

    #[test]
    fn session_navigation_script_assigns_the_session_target_to_the_shared_global() {
        assert_eq!(
            session_navigation_script("session &/?#", None).unwrap(),
            r#"globalThis.__DSH_NAVIGATION__ = {"sessionId":"session &/?#"};"#
        );
    }

    #[test]
    fn session_navigation_script_escapes_values_through_json_serialization() {
        assert_eq!(
            session_navigation_script("a\"b\\c\nd", None).unwrap(),
            r#"globalThis.__DSH_NAVIGATION__ = {"sessionId":"a\"b\\c\nd"};"#
        );
    }

    #[test]
    fn session_navigation_script_carries_the_full_sidebar_presentation() {
        let payload = payload_of(
            &session_navigation_script("session-1", Some(PRESENTATION_FULL_SIDEBAR)).unwrap(),
        );
        assert_eq!(payload["sessionId"], "session-1");
        assert_eq!(payload["presentation"], PRESENTATION_FULL_SIDEBAR);
    }

    #[test]
    fn session_navigation_script_rejects_unknown_presentations() {
        assert_eq!(
            session_navigation_script("session-1", Some("detached")),
            Err("WINDOW_CREATE_FAILED: unsupported presentation".into())
        );
    }

    #[test]
    fn session_navigation_script_rejects_empty_blank_or_oversized_identifiers() {
        for id in ["", " ", " \t\n", &"s".repeat(513)] {
            assert_eq!(
                session_navigation_script(id, None),
                Err("WINDOW_CREATE_FAILED: invalid sessionId".into())
            );
        }
        assert!(session_navigation_script(&"s".repeat(512), None).is_ok());
    }
}

/// 壳层导航栏「文件 → 退出」：与托盘「退出」同语义，走 `exit(0)` 完整退出
/// （触发 `RunEvent::ExitRequested` 的主窗口几何保存与 `RunEvent::Exit` 的进程回收）。

#[cfg(test)]
mod browser_guest_tests {
    use super::{BrowserGuestEntry, BrowserGuestState, BrowserGuestStatus, orphan_browser_guest_dirs};

    fn entry() -> BrowserGuestEntry {
        BrowserGuestEntry {
            owner: "harness-1".into(),
            window_label: "main".into(),
            label: "browser-1".into(),
            history: Vec::default(),
            cursor: 0,
            title: String::default(),
            loading: false,
            error: None,
            data_directory: std::path::PathBuf::from("guest-data"),
            last_bounds: None,
        }
    }

    fn status(entry: &BrowserGuestEntry) -> BrowserGuestStatus {
        entry.status("browser-1")
    }

    #[test]
    fn orphan_browser_guest_dirs_skips_live_and_unrelated_directories() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("browser");
        let live = root.join("dsh-browser-live");
        let orphan = root.join("dsh-browser-orphan");
        let unrelated = root.join("something-else");
        for dir in [&live, &orphan, &unrelated] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(root.join("dsh-browser-file"), b"not a dir").unwrap();
        let live_set: std::collections::HashSet<std::path::PathBuf> = [live].into_iter().collect();
        assert_eq!(orphan_browser_guest_dirs(&root, &live_set), vec![orphan]);
        assert!(orphan_browser_guest_dirs(&root.join("missing"), &live_set).is_empty());
    }

    #[test]
    fn first_document_becomes_the_only_history_entry() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        assert_eq!(guest.history, vec!["https://a.example"]);
        assert_eq!(status(&guest).url, "https://a.example");
        assert!(!status(&guest).can_go_back);
        assert!(!status(&guest).can_go_forward);
    }

    #[test]
    fn repeated_url_does_not_grow_history() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        guest.commit("https://a.example".into());
        assert_eq!(guest.history.len(), 1);
        guest.commit(String::default());
        assert_eq!(guest.history.len(), 1);
    }

    #[test]
    fn navigating_back_then_forward_moves_the_cursor_without_duplicating() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        guest.commit("https://b.example".into());
        guest.commit("https://c.example".into());
        assert_eq!(guest.cursor, 2);
        assert!(status(&guest).can_go_back);
        guest.commit("https://b.example".into());
        assert_eq!(guest.cursor, 1);
        assert_eq!(guest.history.len(), 3);
        assert!(status(&guest).can_go_forward);
        guest.commit("https://c.example".into());
        assert_eq!(guest.cursor, 2);
        assert_eq!(guest.history.len(), 3);
    }

    #[test]
    fn navigating_from_the_middle_drops_the_forward_branch() {
        let mut guest = entry();
        for url in ["a", "b", "c"] {
            guest.commit(format!("https://{url}.example"));
        }
        guest.commit("https://b.example".into());
        guest.commit("https://d.example".into());
        assert_eq!(
            guest.history,
            vec![
                "https://a.example".to_string(),
                "https://b.example".to_string(),
                "https://d.example".to_string(),
            ]
        );
        assert_eq!(guest.cursor, 2);
        assert!(!status(&guest).can_go_forward);
    }

    #[test]
    fn reclaim_takes_guests_by_owner_or_window() {
        let mut state = BrowserGuestState::default();
        state.leases.insert("browser-1".into(), entry());
        state.leases.insert(
            "browser-2".into(),
            BrowserGuestEntry {
                owner: "harness-2".into(),
                window_label: "other".into(),
                label: "browser-2".into(),
                ..entry()
            },
        );
        let taken = state.take_matching(|entry| entry.owner == "harness-2");
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].label, "browser-2");
        let taken_main = state.take_matching(|entry| entry.window_label == "main");
        assert_eq!(taken_main.len(), 1);
        assert_eq!(taken_main[0].label, "browser-1");
        assert!(state.leases.is_empty());
    }

    #[test]
    fn status_reports_loading_and_title_of_the_current_entry() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        guest.loading = true;
        guest.title = "A".into();
        let status = status(&guest);
        assert!(status.loading);
        assert_eq!(status.title, "A");
        assert_eq!(status.lease, "browser-1");
    }

    #[test]
    fn web_error_status_maps_to_chromium_style_failures() {
        assert_eq!(
            super::browser_guest_error(13),
            Some(super::BrowserGuestError {
                code: -105,
                description: "ERR_NAME_NOT_RESOLVED".into(),
            })
        );
        assert_eq!(
            super::browser_guest_error(12),
            Some(super::BrowserGuestError {
                code: -102,
                description: "ERR_CONNECTION_REFUSED".into(),
            })
        );
        assert_eq!(
            super::browser_guest_error(2),
            Some(super::BrowserGuestError {
                code: -201,
                description: "ERR_CERT_DATE_INVALID".into(),
            })
        );
    }

    #[test]
    fn completed_and_cancelled_navigation_are_not_failures() {
        assert_eq!(super::browser_guest_error(0), None);
        assert_eq!(super::browser_guest_error(14), None);
    }

    #[test]
    fn unrecognised_web_error_status_falls_back_to_a_generic_failure() {
        assert_eq!(
            super::browser_guest_error(99),
            Some(super::BrowserGuestError {
                code: -2,
                description: "ERR_FAILED".into(),
            })
        );
    }

    #[test]
    fn status_reports_the_current_load_failure() {
        let mut guest = entry();
        guest.error = super::browser_guest_error(7);
        assert_eq!(status(&guest).error.map(|error| error.code), Some(-7));
        guest.error = super::browser_guest_error(0);
        assert_eq!(status(&guest).error, None);
    }
}

#[tauri::command]
pub fn quit_app(app_handle: AppHandle) {
    app_handle.exit(0);
}

#[tauri::command]
pub fn toggle_devtools(window: Webview) {
    if window.is_devtools_open() {
        window.close_devtools();
    } else {
        window.open_devtools();
    }
}
