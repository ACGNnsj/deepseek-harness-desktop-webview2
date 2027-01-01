use crate::bridge::error::IpcError;
use super::super::*;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
pub struct HarnessRestartOperation {
    pub(in crate::desktop::window) id: String,
    pub(in crate::desktop::window) phase: HarnessRestartPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub(in crate::desktop::window) enum HarnessRestartPhase {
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

pub(in crate::desktop::window) struct HarnessRestart {
    pub(in crate::desktop::window) operation: HarnessRestartOperation,
    pub(in crate::desktop::window) profile: String,
    pub(in crate::desktop::window) source_url: Url,
    pub(in crate::desktop::window) bootstrap_url: Option<Url>,
    pub(in crate::desktop::window) target_url: Option<Url>,
    pub(in crate::desktop::window) stop_guard: Arc<tokio::sync::Mutex<()>>,
    pub(in crate::desktop::window) stop_error: Option<String>,
}

pub(in crate::desktop::window) static HARNESS_RESTART_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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

    pub(in crate::desktop::window) fn current(&mut self, profile: &str) -> Option<&mut HarnessRestart> {
        if self.0.as_ref().is_some_and(|restart| restart.profile != profile) {
            self.0 = None;
        }
        self.0.as_mut()
    }

    /// 携带操作 id 的路径专用：档案已切换时，仅当槽位正是调用方自己的操作才顺带清掉；
    /// 槽位是更新的操作（id 不同）则直接返回 None，不误删。
    pub(in crate::desktop::window) fn current_for(&mut self, profile: &str, id: &str) -> Option<&mut HarnessRestart> {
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

    pub(in crate::desktop::window) fn prepare(&mut self, profile: &str, id: &str, source: &Url, bootstrap: Url) -> bool {
        let Some(restart) = self.current_for(profile, id) else { return false; };
        if restart.operation.id != id || restart.source_url != *source
            || restart.operation.phase != HarnessRestartPhase::Leaving
        {
            return false;
        }
        restart.bootstrap_url = Some(bootstrap);
        true
    }

    pub(in crate::desktop::window) fn claim_stop(&mut self, profile: &str, id: &str, url: &Url) -> Result<bool, String> {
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

    pub(in crate::desktop::window) fn complete_stop(&mut self, profile: &str, id: &str, result: Result<(), String>) -> bool {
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

    pub(in crate::desktop::window) fn bind_target(&mut self, profile: &str, id: &str, url: &Url) {
        if let Some(restart) = self.current_for(profile, id)
            && restart.operation.id == id
            && restart.operation.phase == HarnessRestartPhase::Loading
        {
            restart.target_url = Some(url.clone());
        }
    }

    pub(in crate::desktop::window) fn finish(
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

pub(in crate::desktop::window) fn harness_bootstrap_origin(url: &Url) -> Result<String, String> {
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

pub(in crate::desktop::window) fn remember_harness_bootstrap(app: &AppHandle, webview: &Webview) -> Result<(), String> {
    let url = webview.url().map_err(|error| format!("HARNESS_RESTART_URL_FAILED: {error}"))?;
    let packaged = (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost"));
    let dev = cfg!(debug_assertions) && app.config().build.dev_url.as_ref()
        .is_some_and(|dev| dev.origin() == url.origin());
    if packaged || dev {
        let session = crate::desktop::window_session::ensure_registry(app)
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
        .try_state::<crate::desktop::window_session::WindowRegistry>()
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
    let session = crate::desktop::window_session::ensure_registry(&app).get_or_create(window.label());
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
        .try_state::<crate::desktop::window_session::WindowRegistry>()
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
        .try_state::<crate::desktop::window_session::WindowRegistry>()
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
    let registry = crate::desktop::window_session::ensure_registry(&app);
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
        .try_state::<crate::desktop::window_session::WindowRegistry>()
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
