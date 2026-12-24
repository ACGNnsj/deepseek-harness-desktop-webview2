use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use super::status::Status;

tokio::task_local! {
    static PROFILE: String;
}

#[derive(Default)]
struct Registry {
    windows: HashMap<String, String>,
    instances: HashMap<String, Arc<Instance>>,
}

pub(super) type LaunchUrl = Arc<Mutex<Option<(u16, String)>>>;

pub(super) struct Instance {
    pub process: Mutex<Option<super::process::OwnedProcess>>,
    pub launch_url: Mutex<LaunchUrl>,
    pub authenticated_host:
        tokio::sync::Mutex<Option<(String, super::auth::AuthenticatedWebHost)>>,
    pub launching: Arc<std::sync::atomic::AtomicBool>,
    pub status: Mutex<Status>,
    pub port: Mutex<Option<u16>>,
    pub output_progress: Mutex<Arc<std::sync::atomic::AtomicU64>>,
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
        }
    }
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

pub fn current_profile() -> Option<String> {
    PROFILE.try_with(Clone::clone).ok()
}

pub async fn scope<T>(profile: String, future: impl Future<Output = T>) -> T {
    PROFILE.scope(profile, future).await
}

pub fn scope_sync<T>(profile: String, operation: impl FnOnce() -> T) -> T {
    PROFILE.sync_scope(profile, operation)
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

    pub fn emit<R: tauri::Runtime, S: serde::Serialize + Clone>(
        &self,
        app: &crate::AppHandle<R>,
        event: &str,
        payload: S,
    ) {
        emit_for_profile(app, &self.profile, event, payload);
    }

    pub fn require_exclusive(&self) -> Result<(), String> {
        require_exclusive_for_profile(&self.profile)
    }
}

/// 供跨档案遍历（scheduler、stop_for_installer、reclaim_orphan_port、owned_harness_pids）使用，
/// 替代 `for profile in profiles() { scope_sync(profile, ...) }`。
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

/// 过渡桥接（PR 4 删除）：给尚未迁入显式 ctx 的调用点一行适配，
/// 避免写双份 `*_with_ctx` 包装函数。
pub fn current_or_default() -> ProfileCtx {
    ProfileCtx::for_profile(
        current_profile().unwrap_or_else(|| crate::service::profile::DEFAULT_PROFILE.into()),
    )
}

pub(super) fn instance() -> Arc<Instance> {
    let profile =
        current_profile().unwrap_or_else(|| crate::service::profile::DEFAULT_PROFILE.into());
    instance_of(&profile)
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

pub fn profiles() -> Vec<String> {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .instances
        .keys()
        .cloned()
        .collect()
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

pub fn require_exclusive_profile() -> Result<(), String> {
    let profile =
        current_profile().unwrap_or_else(|| crate::service::profile::DEFAULT_PROFILE.into());
    require_exclusive_for_profile(&profile)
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

pub fn emit<R: tauri::Runtime, S: serde::Serialize + Clone>(
    app: &crate::AppHandle<R>,
    event: &str,
    payload: S,
) {
    use tauri::Emitter;
    let Some(profile) = current_profile() else {
        let _ = app.emit(event, payload);
        return;
    };
    emit_for_profile(app, &profile, event, payload);
}

pub fn emit_for_profile<R: tauri::Runtime, S: serde::Serialize + Clone>(
    app: &crate::AppHandle<R>,
    profile: &str,
    event: &str,
    payload: S,
) {
    use tauri::Emitter;
    let labels: Vec<String> = registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .iter()
        .filter(|(_, value)| value.as_str() == profile)
        .map(|(label, _)| label.clone())
        .collect();
    for label in labels {
        let _ = app.emit_to(
            tauri::EventTarget::webview_window(label),
            event,
            payload.clone(),
        );
    }
}

pub fn port<R: tauri::Runtime>(app: &crate::AppHandle<R>) -> u16 {
    instance()
        .port
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .unwrap_or_else(|| crate::config::get_store_dat_setting(app).port)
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

pub fn set_port(port: u16) {
    *instance()
        .port
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(port);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unscoped_instance_uses_desktop_default() {
        assert!(Arc::ptr_eq(
            &instance(),
            &instance_of(crate::service::profile::DEFAULT_PROFILE)
        ));
        assert!(!Arc::ptr_eq(&instance(), &instance_of("web")));
    }

    #[tokio::test]
    async fn profile_instances_reuse_and_isolate_runtime_state() {
        scope("instance-test-a".into(), async {
            set_port(41001);
            *instance().status.lock().unwrap() = Status::Running;
            let first = instance();
            assert!(Arc::ptr_eq(&first, &instance()));
            scope("instance-test-b".into(), async {
                assert!(!Arc::ptr_eq(&first, &instance()));
                assert_eq!(*instance().port.lock().unwrap(), None);
                assert_eq!(*instance().status.lock().unwrap(), Status::Initial);
                set_port(41002);
            })
            .await;
            assert_eq!(*instance().port.lock().unwrap(), Some(41001));
            assert_eq!(*instance().status.lock().unwrap(), Status::Running);
        })
        .await;
        assert_eq!(current_profile(), None);
    }

    #[tokio::test]
    async fn concurrent_profiles_keep_scope_and_launch_guards_separate() {
        let (a, b) = tokio::join!(
            scope("concurrent-profile-a".into(), async {
                instance()
                    .launching
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                tokio::task::yield_now().await;
                assert_eq!(current_profile().as_deref(), Some("concurrent-profile-a"));
                instance()
                    .launching
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                instance()
            }),
            scope("concurrent-profile-b".into(), async {
                tokio::task::yield_now().await;
                assert!(
                    !instance()
                        .launching
                        .load(std::sync::atomic::Ordering::SeqCst)
                );
                assert_eq!(current_profile().as_deref(), Some("concurrent-profile-b"));
                instance()
            })
        );
        assert!(!Arc::ptr_eq(&a, &b));
    }

    #[tokio::test]
    async fn profile_ctx_isolates_port_status_and_launching_without_scope() {
        let a = ProfileCtx::for_profile("ctx-profile-a");
        let b = ProfileCtx::for_profile("ctx-profile-b");
        assert_eq!(a.profile(), "ctx-profile-a");
        assert!(!Arc::ptr_eq(a.instance(), b.instance()));
        assert_eq!(current_profile(), None);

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

    #[tokio::test]
    async fn synchronous_override_restores_async_scope_even_after_panic() {
        scope("outer-scope".into(), async {
            scope_sync("inner-scope".into(), || {
                assert_eq!(current_profile().as_deref(), Some("inner-scope"));
            });
            assert_eq!(current_profile().as_deref(), Some("outer-scope"));
            let _ =
                std::panic::catch_unwind(|| scope_sync("panic-scope".into(), || panic!("test")));
            assert_eq!(current_profile().as_deref(), Some("outer-scope"));
        })
        .await;
        assert_eq!(current_profile(), None);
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
