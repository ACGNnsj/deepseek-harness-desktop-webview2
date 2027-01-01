use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;

use super::status::Status;

#[derive(Default)]
struct Registry {
    windows: HashMap<String, String>,
    instances: HashMap<String, Arc<Instance>>,
}

pub(super) type LaunchUrl = Arc<Mutex<Option<(u16, String)>>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProcessExit {
    pub pid: u32,
    pub exit_code: Option<i64>,
}

pub(super) struct Instance {
    pub process: Mutex<Option<super::process::OwnedProcess>>,
    pub launch_url: Mutex<LaunchUrl>,
    pub authenticated_host:
        tokio::sync::Mutex<Option<(String, super::auth::AuthenticatedWebHost)>>,
    pub launching: Arc<std::sync::atomic::AtomicBool>,
    pub status: Mutex<Status>,
    pub port: Mutex<Option<u16>>,
    pub output_progress: Mutex<Arc<std::sync::atomic::AtomicU64>>,
    pub last_exit: Mutex<Option<ProcessExit>>,
}

impl Instance {
    pub fn reset_launch_url(&self) {
        *self
            .launch_url
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Arc::default();
        if let Ok(mut host) = self.authenticated_host.try_lock() {
            *host = None;
        }
        *self
            .output_progress
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Arc::new(std::sync::atomic::AtomicU64::new(0));
    }
}

impl Default for Instance {
    fn default() -> Self {
        Self {
            process: Mutex::new(None),
            launch_url: Mutex::new(Arc::default()),
            authenticated_host: tokio::sync::Mutex::new(None),
            launching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: Mutex::new(Status::Initial),
            port: Mutex::new(None),
            output_progress: Mutex::new(Arc::new(std::sync::atomic::AtomicU64::new(0))),
            last_exit: Mutex::new(None),
        }
    }
}

pub(crate) fn record_process_exit(ctx: &ProfileCtx, exit: ProcessExit) {
    *ctx.instance()
        .last_exit
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(exit);
}

pub(crate) fn clear_process_exit(ctx: &ProfileCtx) {
    *ctx.instance()
        .last_exit
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
}

pub(crate) fn last_process_exit(ctx: &ProfileCtx) -> Option<ProcessExit> {
    ctx.instance()
        .last_exit
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

pub(super) fn registration_gate() -> &'static Mutex<bool> {
    static SHUTTING_DOWN: Mutex<bool> = Mutex::new(false);
    &SHUTTING_DOWN
}

pub(crate) fn begin_shutdown() {
    begin_shutdown_at(registration_gate());
}

pub(super) fn begin_shutdown_at(gate: &Mutex<bool>) {
    *gate.lock().unwrap_or_else(|error| error.into_inner()) = true;
}

/// 显式档案上下文：把 task-local 隐式作用域换成可携带的句柄。
///
/// 跨 `tokio::spawn` / `spawn_blocking` 直接 clone 传入闭包，编译器强制要求
/// 携带上下文，不再有漏包 `scope` 后静默回退到默认档案的路径。
/// 高频读取（status/port/process）走句柄自带的 `Arc<Instance>`，不再反复
/// 锁全局 REGISTRY 查表。
#[derive(Clone)]
pub struct ProfileCtx {
    profile: String,
    instance: Arc<Instance>,
}

impl ProfileCtx {
    pub fn for_profile(profile: impl Into<String>) -> Self {
        let profile = profile.into();
        let instance = instance_of(&profile);
        Self { profile, instance }
    }

    pub fn for_window<R: tauri::Runtime>(app: &crate::AppHandle<R>, label: &str) -> Self {
        Self::for_profile(window_profile(app, label))
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub(super) fn instance(&self) -> &Arc<Instance> {
        &self.instance
    }

    pub fn port<R: tauri::Runtime>(&self, app: &crate::AppHandle<R>) -> u16 {
        self.instance
            .port
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .unwrap_or_else(|| crate::config::get_store_dat_setting(app).port)
    }

    pub fn set_port(&self, port: u16) {
        *self
            .instance
            .port
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(port);
    }

    /// 当前档案已登记窗口的标签列表。
    pub fn window_labels(&self) -> Vec<String> {
        registry()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .windows
            .iter()
            .filter(|(_, value)| value.as_str() == self.profile)
            .map(|(label, _)| label.clone())
            .collect()
    }

    /// 向当前档案的所有窗口发出强类型事件。
    pub fn emit_event<R: tauri::Runtime, E: tauri_specta::Event + serde::Serialize + Clone>(
        &self,
        app: &crate::AppHandle<R>,
        event: E,
    ) {
        for label in self.window_labels() {
            let _ = crate::bridge::events::emit_to(app, tauri::EventTarget::webview_window(label), event.clone());
        }
    }

    pub fn require_exclusive(&self) -> Result<(), String> {
        require_exclusive_for_profile(&self.profile)
    }
}

/// 供跨档案遍历（scheduler、stop_for_installer、reclaim_orphan_port、owned_harness_pids）使用，
/// 供跨档案遍历使用，覆盖所有已登记档案的运行时实例。
pub fn all_contexts() -> Vec<ProfileCtx> {
    let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    registry
        .instances
        .iter()
        .map(|(profile, instance)| ProfileCtx {
            profile: profile.clone(),
            instance: Arc::clone(instance),
        })
        .collect()
}

pub(super) fn instance_of(profile: &str) -> Arc<Instance> {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .instances
        .entry(profile.to_string())
        .or_default()
        .clone()
}


pub fn window_profile<R: tauri::Runtime>(app: &crate::AppHandle<R>, label: &str) -> String {
    let profile = registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .get(label)
        .cloned();
    profile.unwrap_or_else(|| crate::service::profile::active_profile(app))
}

/// 主窗口只在关窗时隐藏到托盘（见 builder 的 on_window_event），故取到即可显示；
/// 窗口确实不存在时只记日志，不重建。
pub fn shell_window<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> Option<tauri::Window<R>> {
    use tauri::Manager;
    app.get_window("main").or_else(|| {
        app.windows().into_values().find(|window| {
            window.label().starts_with("window-") || window.label().starts_with("remote-")
        })
    })
}

pub fn operation_window<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    profile: &str,
) -> Option<tauri::Window<R>> {
    use tauri::Manager;
    app.get_window("main")
        .filter(|window| window_uses_profile(window.label(), profile))
        .or_else(|| {
            app.windows().into_values().find(|window| {
                (window.label().starts_with("window-") || window.label().starts_with("remote-"))
                    && window_uses_profile(window.label(), profile)
            })
        })
}

pub fn window_uses_profile(label: &str, profile: &str) -> bool {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .get(label)
        .is_some_and(|value| value == profile)
}

pub fn bind_window(label: &str, profile: &str) -> Option<String> {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .insert(label.into(), profile.into())
}

pub fn release_window(label: &str) -> Option<String> {
    let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let profile = registry.windows.remove(label)?;
    (!registry.windows.values().any(|value| value == &profile)).then_some(profile)
}

pub fn attached_elsewhere(profile: &str, label: &str) -> bool {
    other_window(profile, label, |_| true)
}

#[cfg(test)]
pub fn attached_elsewhere_except(profile: &str, label: &str, ignored_prefix: &str) -> bool {
    other_window(profile, label, |window| !window.starts_with(ignored_prefix))
}

fn other_window(profile: &str, label: &str, include: impl Fn(&str) -> bool) -> bool {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .iter()
        .any(|(window, value)| window != label && value == profile && include(window))
}

pub fn require_exclusive_for_profile(profile: &str) -> Result<(), String> {
    let _gate = registration_gate()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (foreign_window, instances) = {
        let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        (
            registry.windows.values().any(|value| value.as_str() != profile),
            registry
                .instances
                .iter()
                .filter(|(id, _)| id.as_str() != profile)
                .map(|(_, instance)| Arc::clone(instance))
                .collect::<Vec<_>>(),
        )
    };
    if foreign_window
        || instances.iter().any(|instance| {
            instance
                .process
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_some()
        })
    {
        return Err("CORE_IN_USE: close windows using other profiles before changing shared core or data files".into());
    }
    Ok(())
}

pub fn is_attached(profile: &str) -> bool {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .values()
        .any(|value| value == profile)
}

/// 主窗口文档即 DSH 时，本机服务在 origin 层面的地址；其它窗口返回 `None`。
pub fn dsh_service_origin(webview: &crate::Webview) -> Option<tauri::Url> {
    use tauri::Manager;
    if webview.label() != webview.window().label() {
        return None;
    }
    let app = webview.app_handle();
    let profile = registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .get(webview.window().label())
        .cloned()?;
    let port = ProfileCtx::for_profile(profile).port(app);
    tauri::Url::parse(&crate::config::get_dsh_service_url(port)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn profile_ctx_isolates_port_status_and_launching_without_scope() {
        let a = ProfileCtx::for_profile("ctx-profile-a");
        let b = ProfileCtx::for_profile("ctx-profile-b");
        assert_eq!(a.profile(), "ctx-profile-a");
        assert!(!Arc::ptr_eq(a.instance(), b.instance()));

        a.set_port(4101);
        b.set_port(4102);
        a.instance()
            .launching
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *a.instance()
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Status::Starting;
        tokio::task::yield_now().await;

        assert_eq!(
            *a.instance()
                .port
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Some(4101)
        );
        assert_eq!(
            *b.instance()
                .port
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Some(4102)
        );
        assert_eq!(
            *a.instance()
                .status
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Status::Starting
        );
        assert_eq!(
            *b.instance()
                .status
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Status::Initial
        );
        assert!(a
            .instance()
            .launching
            .load(std::sync::atomic::Ordering::SeqCst));
        assert!(!b
            .instance()
            .launching
            .load(std::sync::atomic::Ordering::SeqCst));
        // clone 共享同一 Instance（跨 spawn 传递句柄的语义）。
        let a_clone = a.clone();
        assert!(Arc::ptr_eq(a.instance(), a_clone.instance()));
    }

    #[test]
    fn window_release_only_reclaims_last_profile_reference() {
        bind_window("instance-window-a", "window-profile-a");
        bind_window("instance-window-b", "window-profile-a");
        assert_eq!(release_window("instance-window-a"), None);
        bind_window("instance-window-b", "window-profile-b");
        assert!(!is_attached("window-profile-a"));
        assert!(is_attached("window-profile-b"));
        assert_eq!(
            release_window("instance-window-b"),
            Some("window-profile-b".into())
        );
    }

    #[test]
    fn attached_elsewhere_except_ignores_only_the_requested_window_prefix() {
        let profile = "attached-elsewhere-prefix-test";
        bind_window("window-device-test", profile);
        assert!(attached_elsewhere(profile, "main"));
        assert!(!attached_elsewhere_except(profile, "main", "window-device-"));
        bind_window("window-test", profile);
        assert!(attached_elsewhere_except(profile, "main", "window-device-"));
        assert_eq!(release_window("window-test"), None);
        assert_eq!(release_window("window-device-test").as_deref(), Some(profile));
    }
}
