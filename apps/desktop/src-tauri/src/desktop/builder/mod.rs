use crate::app_services::{AppServices, ensure_services};
#[cfg(target_os = "macos")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::OnceLock;
use tauri::{Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder, ipc::Invoke};
use tauri_plugin_window_state::WindowExt;
#[cfg(windows)]
use windows_sys::Win32::UI::{
    Shell::ExtractIconExW,
    WindowsAndMessaging::{HICON, ICON_BIG, ICON_SMALL, SendMessageW, WM_GETICON, WM_SETICON},
};
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

mod events;
mod menu;
mod tray;

pub use events::*;
pub use menu::*;
pub use tray::*;

#[cfg(target_os = "macos")]
use tauri::menu::Submenu;

use crate::desktop::window::show_main_window;

pub const SHELL_NAV_HEIGHT: u32 = 44;

#[cfg(target_os = "macos")]
const TRAFFIC_LIGHT_INSET_X: f64 = 18.0;

#[cfg(target_os = "macos")]
const TRAFFIC_LIGHT_VISUAL_OFFSET: f64 = 2.0;

pub const MAIN_WINDOW_LABEL: &str = "main";

/// 由插件持久化的窗口状态位：只留尺寸、位置与最大化。
///
/// 可见性与装饰由本项目自己的壳层控制（自绘窗框、Windows 上先隐藏建窗再 show），交给插件
/// 恢复会在启动时把窗口抢先显示出来并改写装饰样式，因此刻意不纳入。
pub const WINDOW_STATE_FLAGS: tauri_plugin_window_state::StateFlags =
    tauri_plugin_window_state::StateFlags::SIZE
        .union(tauri_plugin_window_state::StateFlags::POSITION)
        .union(tauri_plugin_window_state::StateFlags::MAXIMIZED);

static EXTRA_WINDOW_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn setup(app_handle: crate::AppHandle) {
    if let Err(e) = crate::service::plugin::remove_legacy_bundled_plugins(&app_handle) {
        log::warn!("legacy bundled plugins cleanup skipped: {e}");
    }

    crate::service::workflow::sweep_orphan_harness(&app_handle);

    let dsh_home = crate::config::get_dsh_data_path(&app_handle);
    if let Err(e) = crate::service::migrate::heal_stale_pnpm_metadata(&dsh_home) {
        log::warn!("pnpm modules metadata self-heal skipped: {e}");
    }

    if let Err(e) = crate::service::core::retire_directory_core(&app_handle) {
        log::warn!("legacy directory core retirement skipped: {e}");
    }

    let prune_handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::service::core::prune_stale_slots(&prune_handle).await {
            log::warn!("stale core slot prune skipped: {e}");
        }
    });

    crate::service::profile::ensure_desktop_profile(&app_handle);

    crate::service::workflow::instances::bind_window(
        MAIN_WINDOW_LABEL,
        &crate::service::profile::active_profile(&app_handle),
    );
    crate::service::scheduler::start(&app_handle);

    crate::desktop::deep_link::init(&app_handle);

    let app_for_start = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        let setting = crate::config::get_store_dat_setting(&app_for_start);
        if !setting.auto_start {
            log::debug!("auto_start disabled, skipping startup");
            return;
        }
        let ctx =
            crate::service::workflow::instances::ProfileCtx::for_window(
                &app_for_start,
                MAIN_WINDOW_LABEL,
            );
        if let Err(e) = crate::service::workflow::start(&ctx, app_for_start).await {
            log::error!("start failed: {}", e);
        }
    });

    tauri::async_runtime::spawn(async move {
        let setting = crate::config::get_store_dat_setting(&app_handle);
        if !setting.installed || !setting.cli_link_enabled {
            return;
        }
        if let Err(e) = crate::service::cli::sync_from_settings(&app_handle) {
            log::warn!("cli link self-heal failed: {e}");
        }
    });
}

#[cfg(windows)]
fn load_exe_icons(exe: &std::path::Path) -> Option<(HICON, HICON)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;

    let wide: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let (mut large, mut small): (HICON, HICON) = (std::ptr::null_mut(), std::ptr::null_mut());
    // nosemgrep
    let extracted = unsafe { ExtractIconExW(wide.as_ptr(), 0, &mut large, &mut small, 1) };
    if extracted > 0 && !large.is_null() && !small.is_null() {
        return Some((large, small));
    }
    // nosemgrep
    unsafe {
        if !large.is_null() {
            DestroyIcon(large);
        }
        if !small.is_null() {
            DestroyIcon(small);
        }
    }
    None
}

#[cfg(windows)]
fn shared_exe_icons() -> Option<(HICON, HICON)> {
    struct Icons(HICON, HICON);
    // nosemgrep
    unsafe impl Send for Icons {}
    // nosemgrep
    unsafe impl Sync for Icons {}

    static ICONS: OnceLock<Option<Icons>> = OnceLock::new();
    ICONS
        .get_or_init(|| {
            // nosemgrep
            std::env::current_exe()
                .ok()
                .as_deref()
                .and_then(load_exe_icons)
                .map(|(large, small)| Icons(large, small))
        })
        .as_ref()
        .map(|icons| (icons.0, icons.1))
}

#[cfg(windows)]
fn apply_windows_window_icon(window: &crate::WebviewWindow) {
    let Some((large, small)) = shared_exe_icons() else {
        log::warn!("[icon] exe icon resource unavailable, taskbar keeps the degraded small icon");
        return;
    };
    let hwnd = match window.hwnd() {
        Ok(hwnd) => hwnd.0,
        Err(error) => {
            log::warn!("[icon] window handle unavailable: {error}");
            return;
        }
    };
    // nosemgrep
    unsafe {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, large as isize);
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small as isize);
        if SendMessageW(hwnd, WM_GETICON, ICON_BIG as usize, 0) == 0 {
            log::warn!("[icon] ICON_BIG still unset after registration");
        }
    }
}

fn shell_window_transparent(appearance: &crate::config::Appearance) -> bool {
    #[cfg(target_os = "linux")]
    let forced_opaque = crate::shell_window_opaque();
    #[cfg(not(target_os = "linux"))]
    let forced_opaque = false;
    shell_window_transparent_for(appearance.transparency, forced_opaque)
}

fn shell_window_transparent_for(transparency: bool, forced_opaque: bool) -> bool {
    !forced_opaque && transparency
}

#[cfg(windows)]
fn windows_supports_backdrop_material() -> bool {
    use std::sync::OnceLock;
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber"))
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .is_some_and(|build| build >= 22621)
    })
}

fn shell_window_material_for(transparent: bool, blur: bool, material_supported: bool) -> bool {
    transparent && blur && material_supported
}

fn shell_window_material(appearance: &crate::config::Appearance) -> bool {
    #[cfg(windows)]
    {
        shell_window_material_for(
            appearance.transparency,
            appearance.blur,
            windows_supports_backdrop_material(),
        )
    }
    #[cfg(not(windows))]
    {
        let _ = appearance;
        false
    }
}

fn shell_window_native_transparent(appearance: &crate::config::Appearance) -> bool {
    shell_window_transparent(appearance) && !shell_window_material(appearance)
}

fn shell_frame_for(transparent: bool) -> bool {
    transparent && (cfg!(target_os = "linux") || cfg!(windows))
}

struct NativeNotificationsAvailable(bool);

pub(super) fn native_notifications_script(app: &crate::AppHandle) -> String {
    format!(
        "window.__DSH_NOTIFICATIONS_AVAILABLE__ = {};",
        app.state::<NativeNotificationsAvailable>().inner().0
    )
}

/// 页面语言初始化脚本：壳层语言与内嵌 dsh 页面语言是两条独立链路。
///
/// 壳层读桌面端 `.store.dat`，页面里的 dsh 客户端读核心的 `locale.preference`
/// ——后者默认只按 `navigator` 探测，于是「菜单中文、页面英文」。这里把壳层已经
/// 知道的结论一次性交给页面：系统语言顺序（AppImage / 桌面快捷方式拿不到 `LANG`，
/// 只有 Rust 侧能问 `gsettings` 与 `/etc/default/locale`）与用户显式选择。
///
/// `__DSH_LOCALE__` 是 dsh 客户端 `@deepseek-ai/dsh-client-locale` 约定的原生壳桥：
/// `read()` 返回初始化数据，`onChange()` 接收页面切换后的语言，两条链路由此保持同步。
pub(super) fn page_locale_script(setting: &crate::config::Setting) -> String {
    let explicit = setting
        .language_explicit
        .then_some(setting.language.as_str());
    let locale = crate::config::i18n::page_locale(explicit);
    let payload = serde_json::json!({
        "language": locale.language,
        "languages": locale.languages,
        "preference": locale.core_preference,
    });
    format!(
        "(() => {{
  const locale = {payload};
  globalThis.__DSH_DESKTOP_LOCALE__ = {{ language: locale.language, languages: locale.languages }};
  globalThis.__DSH_LOCALE__ = {{
    read: async () => ({{ languages: locale.languages.length > 0 ? locale.languages : navigator.languages, preference: locale.preference }}),
    onChange: () => {{}},
  }};
}})();"
    )
}

/// 系统「双击标题栏」偏好（缩放 / 最小化 / 无操作）。官方客户端靠原生标题栏接管，
/// 这里把同一个动作注入给壳层，让它复刻到文档的拖拽区域上。
#[cfg(target_os = "macos")]
fn macos_double_click_script() -> String {
    let action = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleActionOnDoubleClick"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .to_lowercase()
        })
        .unwrap_or_default();
    let action = match action.as_str() {
        "minimize" => "minimize",
        "none" => "none",
        _ => "maximize",
    };
    format!("window.__DSH_DOUBLE_CLICK_ACTION__ = \"{action}\";")
}

fn with_shell_chrome<'a>(
    app: &'a crate::AppHandle,
    builder: WebviewWindowBuilder<'a, tauri::Wry, crate::AppHandle>,
) -> tauri::Result<WebviewWindowBuilder<'a, tauri::Wry, crate::AppHandle>> {
    let appearance = crate::config::get_store_dat_setting(app).appearance;
    let transparent = shell_window_transparent(&appearance);
    let material = shell_window_material(&appearance);
    let native_transparent = shell_window_native_transparent(&appearance);
    let frame = shell_frame_for(native_transparent);
    // 窗口透明与否一律在建窗时定型，改动必须重启才生效（Linux 自 issue #1737 起同样如此：
    // 常透明窗在全视口壁纸层 + backdrop-filter 场景下会冻结渲染）。
    // macOS 的窗口恒为透明形态，透明度只是前端渲染参数，改设置无需重开。
    let live_transparency = cfg!(target_os = "macos");
    // 材质窗的模糊在建窗时选定，改动必须重启；没有材质的透明窗只靠 CSS 模糊，可以实时切换。
    let live_blur = cfg!(target_os = "macos") || !material;
    // 风险机型不阻止用户开透明，但要在设置页把代价说清楚。
    let transparency_risk = super::window_effects::native_transparency_at_risk();
    #[cfg(target_os = "macos")]
    let theme = crate::config::get_dsh_theme(app);
    // 材质窗必须以不透明窗创建（保住 thick frame → DWM 圆角/边框/阴影），但 Electron 的
    // backgroundColor 得在建窗时就透明：运行时 set_background_color 在不透明窗上会被钳回不透明，
    // 建窗参数是唯一能把透明底色带到 Electron 的通道。macOS 的材质在 webContents 之下，
    // 底色必须透明，否则那层不透明底色会把材质盖住；不透明窗则先铺主题底色，避免首帧闪白。
    #[cfg(target_os = "macos")]
    let clear = if transparent {
        Some(tauri::webview::Color(0, 0, 0, 0))
    } else {
        crate::config::window_background(theme, None)
    };
    #[cfg(not(target_os = "macos"))]
    let clear = material.then_some(tauri::webview::Color(0, 0, 0, 0));
    let builder = builder
        .transparent(native_transparent)
        .initialization_script(native_notifications_script(app))
        .initialization_script(format!(
            "window.__DSH_TRANSPARENT__ = {transparent}; window.__DSH_FRAME__ = {frame}; \
             window.__DSH_MATERIAL_WINDOW__ = {material}; window.__DSH_STARTUP_BLUR__ = {}; \
             window.__DSH_LIVE_TRANSPARENCY__ = {live_transparency}; window.__DSH_LIVE_BLUR__ = {live_blur}; \
             window.__DSH_TRANSPARENCY_RISK__ = {transparency_risk}; \
             window.__DSH_STORE_FILE__ = {};",
            serde_json::json!(appearance.blur),

            serde_json::json!(crate::config::store_dat_file_name())
        ))
        .inner_size(1280.0, 840.0)
        .min_inner_size(860.0, 620.0)
        .resizable(true);

    #[cfg(any(windows, target_os = "linux"))]
    let builder = match app.default_window_icon() {
        Some(icon) => builder.icon(icon.clone())?,
        None => builder,
    };

    #[cfg(target_os = "macos")]
    let builder = builder
        .decorations(true)
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .initialization_script(macos_double_click_script())
        .traffic_light_position(tauri::LogicalPosition::new(
            TRAFFIC_LIGHT_INSET_X,
            f64::from(SHELL_NAV_HEIGHT) / 2.0 + TRAFFIC_LIGHT_VISUAL_OFFSET,
        ))
        .theme(match theme {
            crate::config::DshTheme::System => None,
            crate::config::DshTheme::Light => Some(tauri::Theme::Light),
            crate::config::DshTheme::Dark => Some(tauri::Theme::Dark),
        });

    #[cfg(not(target_os = "macos"))]
    let builder = builder.decorations(false);

    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = app;

    let builder = match crate::desktop::webview_args::from_env() {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };

    Ok(builder)
}

/// 主窗口壳层注入的初始主题：偏好原样下发，`system` 留给渲染进程在首帧前解析。
///
/// 建窗阶段拿不到窗口外观，这里若把 `system` 折成亮色，深色系统上整块引导页会先按
/// 亮色画出来（issue #1696）。
fn main_shell_theme(app: &crate::AppHandle) -> crate::desktop::shell::Theme {
    use crate::desktop::shell::Theme;
    match crate::config::get_dsh_theme(app) {
        crate::config::DshTheme::Light => Theme::Light,
        crate::config::DshTheme::Dark => Theme::Dark,
        crate::config::DshTheme::System => Theme::System,
    }
}

/// 壳层注入是窗口 UI 的唯一来源，debug 下 `dist.shell/shell.mjs` 缺失时必须在建窗前
/// 明确失败；否则窗口建出来没有任何界面，也不会在文件补上后自愈。
fn shell_injection(app: &crate::AppHandle) -> tauri::Result<crate::desktop::shell::ShellInjection> {
    let appearance = crate::config::get_store_dat_setting(app).appearance;
    crate::desktop::shell::ShellInjection::new(main_shell_theme(app), appearance.translucent())
        .ok_or_else(|| {
            tauri::Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "SHELL_MODULE_MISSING: dist.shell/shell.mjs is missing; run `pnpm --filter dsh-desktop build:shell` before starting the desktop app",
            ))
        })
}

#[derive(Clone, Copy)]
pub(crate) enum InjectedScript {
    Browser,
    OpenInApp,
    PluginBoot,
}

impl InjectedScript {
    #[cfg(debug_assertions)]
    fn file_name(self) -> &'static str {
        match self {
            Self::Browser => "browser.js",
            Self::OpenInApp => "open_in_app.js",
            Self::PluginBoot => "plugin_boot.js",
        }
    }
}

/// injected 脚本在 release 下编译期内嵌，debug 下按需读 `dist.injected`，保证 Rust 单测
/// 不依赖前端预构建也能启动；缺失时给出明确构建命令。
#[cfg(not(debug_assertions))]
pub(crate) fn injected_script(script: InjectedScript) -> tauri::Result<String> {
    let source = match script {
        InjectedScript::Browser => include_str!("../../../../dist.injected/browser.js"),
        InjectedScript::OpenInApp => include_str!("../../../../dist.injected/open_in_app.js"),
        InjectedScript::PluginBoot => include_str!("../../../../dist.injected/plugin_boot.js"),
    };
    Ok(source.to_owned())
}

#[cfg(debug_assertions)]
pub(crate) fn injected_script(script: InjectedScript) -> tauri::Result<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dist.injected")
        .join(script.file_name());
    std::fs::read_to_string(&path).map_err(|error| {
        tauri::Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "INJECTED_SCRIPT_MISSING: {} is missing ({error}); run `pnpm --filter dsh-desktop build:injected` before starting the desktop app",
                path.display()
            ),
        ))
    })
}

pub fn build_main_window(app: &crate::AppHandle) -> tauri::Result<crate::WebviewWindow> {
    let app_handle = app.clone();

    let _geometry_restore = tauri_plugin_window_state::GeometryRestoreGuard::begin();
    let browser_script = injected_script(InjectedScript::Browser)?;
    let open_in_app_script = injected_script(InjectedScript::OpenInApp)?;

    let setting = crate::config::get_store_dat_setting(app);
    let mut webview_builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title(crate::desktop::product_name(app))
            .initialization_script(browser_script)
            .initialization_script(page_locale_script(&setting))
            .initialization_script(open_in_app_script);
    if !cfg!(debug_assertions)
        || cfg!(feature = "dsh-shell-dev")
        || app.config().build.dev_url.is_none()
    {
        let injection = shell_injection(app)?;
        webview_builder = webview_builder.initialization_script(injection.source().to_owned());
    }

    #[cfg(windows)]
    let webview_builder = webview_builder.visible(false);

    let webview_builder = with_shell_chrome(app, webview_builder)?;

    let navigation_app = app.clone();
    let webview_window = webview_builder
        .on_navigation(move |url| {
            crate::desktop::window::grant_shell_origin_capability(
                &navigation_app,
                MAIN_WINDOW_LABEL,
                &url,
            );
            true
        })
        .on_new_window(move |url, _| {
            crate::desktop::window::on_new_window(app_handle.clone(), url);
            tauri::webview::NewWindowResponse::Deny
        })
        .on_download(crate::desktop::window::on_download)
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        })
        .on_page_load({
            let zoom_app = app.clone();
            move |window, payload| {
                if payload.event() == tauri::webview::PageLoadEvent::Finished {
                    crate::desktop::zoom::replay_zoom_on_page_load(&zoom_app, &window);
                }
            }
        })
        .build()?;
    #[cfg(windows)]
    apply_windows_window_icon(&webview_window);
    apply_window_background(app, &webview_window);
    #[cfg(any(windows, target_os = "macos"))]
    apply_shell_window_material(app, &webview_window);
    if let Err(error) = crate::desktop::zoom::apply_zoom_on_load(app, &webview_window) {
        log::warn!("[zoom] document zoom hook was not registered: {error}");
    }

    if let Err(error) = webview_window.restore_state(WINDOW_STATE_FLAGS) {
        log::warn!("[window-state] geometry restore failed: {error}");
    }
    #[cfg(windows)]
    webview_window.show()?;

    Ok(webview_window)
}

fn apply_window_background(app: &crate::AppHandle, window: &crate::WebviewWindow) {
    let appearance = crate::config::get_store_dat_setting(app).appearance;
    let background = if shell_window_transparent(&appearance) {
        Some(tauri::webview::Color(0, 0, 0, 0))
    } else {
        crate::config::window_background(crate::config::get_dsh_theme(app), window.theme().ok())
    };
    let Some(color) = background else {
        return;
    };
    if let Err(error) = window.as_ref().set_background_color(Some(color)) {
        log::debug!("[theme] window background color not applied: {error}");
    }
}

/// 透明窗拿不到 DWM 外框；改用不透明窗加系统材质后，圆角、边框和阴影由系统绘制。
#[cfg(windows)]
fn apply_shell_window_material(app: &crate::AppHandle, window: &crate::WebviewWindow) {
    if !shell_window_material(&crate::config::get_store_dat_setting(app).appearance) {
        return;
    }
    let effects = tauri::window::EffectsBuilder::new()
        .effects([
            tauri::window::Effect::Acrylic,
            tauri::window::Effect::Mica,
            tauri::window::Effect::UnderWindowBackground,
        ])
        .state(tauri::window::EffectState::Active)
        .build();
    if let Err(error) = window.set_effects(effects) {
        log::warn!("[material] native backdrop material not applied: {error}");
    }
}

/// macOS 磨砂：建窗参数带不进材质（Tauri 的 `.effects()` 只走 `raw_window_handle`，
/// 跨进程对 Electron 无效），建窗后经运行时扩展把 `sidebar` + `active` 交给 Electron，
/// 由原生桥插 `NSVisualEffectView`，与官方客户端同一材质。
///
/// 只有真正开了透明 + 模糊才插：材质会把窗口改成非不透明 + behind-window 合成，
/// 用户没要磨砂时白付这份合成代价（issue #1711）。
#[cfg(target_os = "macos")]
fn apply_shell_window_material(app: &crate::AppHandle, window: &crate::WebviewWindow) {
    // 材质跟随窗口外观：外观若停在系统亮色，暗色侧栏叠在亮色磨砂上会洗成一片灰。
    // 官方客户端让 nativeTheme 跟 DSH 主题同源，这里在建窗后显式对齐一次。
    let appearance = match crate::config::get_dsh_theme(app) {
        crate::config::DshTheme::System => None,
        crate::config::DshTheme::Light => Some(tauri::Theme::Light),
        crate::config::DshTheme::Dark => Some(tauri::Theme::Dark),
    };
    if let Err(error) = window.set_theme(appearance) {
        log::warn!("[material] window appearance not applied: {error}");
    }
    let material_enabled = crate::config::get_store_dat_setting(app)
        .appearance
        .native_blur_enabled();
    if !material_enabled {
        return;
    }
    let effects = tauri::window::EffectsBuilder::new()
        .effects([tauri::window::Effect::Sidebar])
        .state(tauri::window::EffectState::Active)
        .build();
    if let Err(error) = window.set_effects(effects) {
        log::warn!("[material] sidebar vibrancy not applied: {error}");
    }
}

pub fn build_shell_window(
    app: &crate::AppHandle,
    label: String,
    title: &str,
    path: std::path::PathBuf,
    navigation_script: Option<&str>,
) -> tauri::Result<crate::WebviewWindow> {
    let app_handle = app.clone();
    let browser_script = injected_script(InjectedScript::Browser)?;
    let open_in_app_script = injected_script(InjectedScript::OpenInApp)?;

    let setting = crate::config::get_store_dat_setting(app);
    let mut webview_builder = with_shell_chrome(
        app,
        WebviewWindowBuilder::new(app, label, WebviewUrl::App(path))
            .title(title)
            .initialization_script(browser_script)
            .initialization_script(page_locale_script(&setting))
            .initialization_script(open_in_app_script),
    )?;
    if !cfg!(debug_assertions)
        || cfg!(feature = "dsh-shell-dev")
        || app.config().build.dev_url.is_none()
    {
        let injection = shell_injection(app)?;
        webview_builder = webview_builder.initialization_script(injection.source().to_owned());
    }

    let webview_builder = match navigation_script {
        Some(script) => webview_builder.initialization_script(script),
        None => webview_builder,
    };

    let window = webview_builder
        .on_new_window(move |url, _| {
            crate::desktop::window::on_new_window(app_handle.clone(), url);
            tauri::webview::NewWindowResponse::Deny
        })
        .on_download(crate::desktop::window::on_download)
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        })
        .on_page_load({
            let zoom_app = app.clone();
            move |window, payload| {
                if payload.event() == tauri::webview::PageLoadEvent::Finished {
                    crate::desktop::zoom::replay_zoom_on_page_load(&zoom_app, &window);
                }
            }
        })
        .build()?;
    #[cfg(windows)]
    apply_windows_window_icon(&window);
    apply_window_background(app, &window);
    #[cfg(any(windows, target_os = "macos"))]
    apply_shell_window_material(app, &window);

    if let Err(error) = crate::desktop::zoom::apply_zoom_on_load(app, &window) {
        log::warn!("[zoom] document zoom hook was not registered: {error}");
    }
    let _ = window.set_focus();

    Ok(window)
}

pub fn build_extra_window(
    app: &crate::AppHandle,
    path: std::path::PathBuf,
    profile: &str,
    navigation_script: Option<&str>,
) -> tauri::Result<crate::WebviewWindow> {
    let sequence = EXTRA_WINDOW_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let label = format!("window-{sequence}");
    crate::service::workflow::instances::bind_window(&label, profile);
    let result = build_shell_window(
        app,
        label.clone(),
        crate::desktop::product_name(app),
        path,
        navigation_script,
    );
    if result.is_err() {
        crate::service::workflow::instances::release_window(&label);
    }
    result
}

#[cfg(all(test, windows))]
mod tests {
    use super::load_exe_icons;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[test]
    fn exe_icon_group_yields_large_and_small_handles() {
        let root = std::env::var("SystemRoot").expect("SystemRoot must be set on Windows");
        let shell32 = std::path::Path::new(&root)
            .join("System32")
            .join("shell32.dll");
        let (large, small) =
            load_exe_icons(&shell32).unwrap_or_else(|| panic!("no icon group in shell32.dll"));
        assert!(!large.is_null() && !small.is_null());
        assert_ne!(large, small, "大/小图标不应是同一个句柄");
        // nosemgrep
        unsafe {
            DestroyIcon(large);
            DestroyIcon(small);
        }

        assert!(load_exe_icons(std::path::Path::new("C:/dsh-missing-icon.exe")).is_none());
    }
}

#[cfg(test)]
mod page_locale_tests {
    use super::page_locale_script;

    fn setting(language: &str, explicit: bool) -> crate::config::Setting {
        crate::config::Setting {
            language: language.to_string(),
            language_explicit: explicit,
            ..Default::default()
        }
    }

    /// 注入的 `__DSH_DESKTOP_LOCALE__` 必须与客户端读取的字段同名。
    #[test]
    fn script_publishes_the_shared_bootstrap_fields() {
        let script = page_locale_script(&setting("zh-CN", true));
        for needle in [
            "__DSH_DESKTOP_LOCALE__",
            "__DSH_LOCALE__",
            "read:",
            "onChange:",
            "languages",
            "preference",
        ] {
            assert!(script.contains(needle), "missing {needle}: {script}");
        }
    }

    /// 用户没手动选过语言时，脚本不得把默认值当成显式选择下发。
    #[test]
    fn script_omits_the_explicit_choice_until_the_user_picks_one() {
        let implicit = page_locale_script(&setting("zh-CN", false));
        assert!(implicit.contains("\"language\":null"), "{implicit}");

        let explicit = page_locale_script(&setting("en-US", true));
        assert!(explicit.contains("\"language\":\"en-US\""), "{explicit}");
    }

    /// 核心只认 zh / en 两个偏好值，其余语言必须留空让页面自己探测。
    #[test]
    fn script_only_forwards_a_core_supported_preference() {
        assert!(page_locale_script(&setting("zh-CN", true)).contains("\"preference\":\"zh\""));
        assert!(page_locale_script(&setting("en-US", true)).contains("\"preference\":\"en\""));
        assert!(page_locale_script(&setting("ko-KR", true)).contains("\"preference\":null"));
    }
}

#[cfg(test)]
mod shell_nav_tests {
    use super::SHELL_NAV_HEIGHT;
    use std::path::PathBuf;

    const TAILWIND_SPACING_PX: u32 = 4;

    #[test]
    fn shell_nav_height_matches_navbar_height_class() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/layout/navbar/navbar.tsx");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {} failed: {error}", path.display()));

        let pattern = regex::Regex::new(r"relative flex h-(\d+) w-full flex-none").unwrap();
        let captures = pattern.captures(&source).unwrap_or_else(|| {
            panic!(
                "{} 里找不到导航栏根元素的 `relative flex h-N w-full flex-none` class；\
                 若换了高度类的写法，请同步本测试",
                path.display()
            )
        });
        let steps: u32 = captures[1].parse().expect("h-N 的 N 必须是整数");

        assert_eq!(
            steps * TAILWIND_SPACING_PX,
            SHELL_NAV_HEIGHT,
            "navbar.tsx 的 h-{steps}（{}px）与 SHELL_NAV_HEIGHT（{SHELL_NAV_HEIGHT}px）不一致：\
             macOS 交通灯纵向位置由 SHELL_NAV_HEIGHT 推导，改栏高必须两处同步（issue #524）",
            steps * TAILWIND_SPACING_PX,
        );
    }
}

#[cfg(test)]
mod shell_frame_tests {
    use super::{shell_frame_for, shell_window_transparent_for};

    #[test]
    fn transparent_shells_draw_their_own_frame_where_the_os_stops_rounding() {
        assert!(!shell_frame_for(false), "不透明窗沿用系统外框");
        assert_eq!(
            shell_frame_for(true),
            cfg!(target_os = "linux") || cfg!(windows),
            "Windows 透明窗拿不到 DWM 圆角，Linux 没有装饰边框，两边都要壳层自绘"
        );
    }

    #[test]
    fn transparent_window_follows_the_setting_instead_of_the_platform() {
        assert!(!shell_window_transparent_for(false, false));
        assert!(shell_window_transparent_for(true, false));
        assert!(!shell_window_transparent_for(true, true));
        assert!(!shell_window_transparent_for(false, true));
    }
}

#[cfg(test)]
mod security_tests {
    use serde_json::Value;

    fn capability() -> Value {
        serde_json::from_str(include_str!("../../../capabilities/default.json")).unwrap()
    }

    /// 主窗口把 DSH 作为自身文档加载，而 DSH 由本机 HTTP 服务提供（`http://127.0.0.1:PORT`），
    /// 不属于 Tauri 本地协议，必须由单独的 `hosted-shell` 能力开放——否则 DSH 文档里的壳层
    /// 调不动任何 IPC（`event.emit_to is not allowed on ...`）。那份能力只允许本机回环；
    /// 默认能力保持纯本地，不向任何 URL 开放。
    #[test]
    fn shell_capability_only_trusts_loopback_origins() {
        let default = capability();
        assert_eq!(default["local"], true);
        assert!(
            default.get("remote").is_none(),
            "默认能力只服务本地页面，不得开放给任何 URL"
        );

        let hosted: Value =
            serde_json::from_str(include_str!("../../../capabilities/hosted-shell.json")).unwrap();
        assert_eq!(hosted["local"], false, "hosted-shell 只对回环页面生效");
        let urls = hosted["remote"]["urls"]
            .as_array()
            .expect("hosted-shell 必须声明 remote.urls");
        assert!(
            !urls.is_empty(),
            "文档即 DSH 时壳层需要在本机 HTTP 源上调 IPC"
        );
        for url in urls {
            let pattern = url.as_str().expect("remote.urls 的元素必须是字符串");
            assert!(
                pattern.starts_with("http://127.0.0.1:")
                    || pattern.starts_with("http://localhost:"),
                "remote.urls 只允许本机回环，实际是 {pattern}"
            );
        }
    }

    #[test]
    fn native_appearance_effects_are_local_shell_only() {
        let appearance: Value =
            serde_json::from_str(include_str!("../../../capabilities/appearance-effects.json"))
                .unwrap();
        assert!(appearance.get("remote").is_none());

        let default_permissions = capability()["permissions"]
            .as_array()
            .expect("permissions must be an array")
            .clone();
        assert!(
            !default_permissions
                .iter()
                .any(|permission| { permission.as_str() == Some("core:window:allow-set-effects") })
        );
    }

    #[test]
    fn http_scope_is_limited_to_remote_asset_hosts() {
        let capability = capability();
        let permissions = capability["permissions"]
            .as_array()
            .expect("permissions must be an array");
        let mut scoped: Vec<String> = Vec::new();
        for permission in permissions {
            let Some(allow) = permission.get("allow").and_then(Value::as_array) else {
                continue;
            };
            for entry in allow {
                if let Some(url) = entry.get("url").and_then(Value::as_str) {
                    scoped.push(url.to_string());
                }
            }
        }
        assert_eq!(
            scoped,
            vec!["https://*.githubusercontent.com/*".to_string()]
        );
    }

    #[test]
    fn shell_windows_are_scoped_by_label() {
        let capability = include_str!("../../../capabilities/default.json");
        assert!(capability.contains("\"remote-*\""));
        assert!(!capability.contains("\"*\""));
        assert!(capability.contains("\"window-*\""));

        let hosted: Value =
            serde_json::from_str(include_str!("../../../capabilities/hosted-shell.json")).unwrap();
        let webviews = hosted["webviews"].as_array().unwrap();
        assert!(
            !webviews.iter().any(|w| w.as_str() == Some("remote-*")),
            "remote-* webviews must receive per-origin dynamic capabilities rather than static hosted-shell"
        );

        let tauri_conf: Value =
            serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
        let csp = tauri_conf["app"]["security"]["csp"]
            .as_str()
            .expect("tauri.conf.json must configure a non-empty CSP");
        assert!(csp.contains("object-src 'none'"));
        assert!(csp.contains("base-uri 'self'"));
    }

    #[test]
    fn webview_security_features_are_not_disabled() {
        let smart_screen = ["ms", "SmartScreen", "Protection"].concat();
        for source in [
            include_str!("mod.rs"),
            include_str!("menu.rs"),
            include_str!("tray.rs"),
            include_str!("events.rs"),
        ] {
            assert!(!source.contains(smart_screen.as_str()));
        }
    }
}

#[cfg(test)]
mod macos_bundle_tests {
    use serde_json::Value;

    #[test]
    fn macos_media_capture_permissions_are_declared() {
        let config: Value = serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
        let macos = &config["bundle"]["macOS"];
        assert_eq!(
            macos["hardenedRuntime"].as_bool(),
            Some(true),
            "entitlements 只在开启 Hardened Runtime 的签名上生效"
        );
        assert_eq!(macos["infoPlist"].as_str(), Some("Info.plist"));
        assert_eq!(macos["entitlements"].as_str(), Some("Entitlements.plist"));

        let info_plist = include_str!("../../../Info.plist");
        assert!(info_plist.contains("<key>NSMicrophoneUsageDescription</key>"));
        assert!(info_plist.contains("<key>NSCameraUsageDescription</key>"));
        assert!(
            info_plist.contains("<key>LSUIElement</key>") && info_plist.contains("<true/>"),
            "supervisor bundle 只做宿主，Dock 身份必须留给嵌套的 Electron runtime"
        );

        let entitlements = include_str!("../../../Entitlements.plist");
        assert!(entitlements.contains("<key>com.apple.security.device.audio-input</key>"));
        assert!(entitlements.contains("<key>com.apple.security.device.camera</key>"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_bundle_plists_are_valid() {
        for file in ["Info.plist", "Entitlements.plist"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let output = std::process::Command::new("plutil")
                .arg("-lint")
                .arg(&path)
                .output()
                .expect("plutil must be available on macOS");
            assert!(
                output.status.success(),
                "plutil -lint {} failed: {}{}",
                path.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

pub fn builder() -> tauri::Builder<tauri::Wry> {
    #[cfg(all(windows, any(not(debug_assertions), test)))]
    crate::service::workflow::set_single_instance_hooks(
        crate::service::workflow::SingleInstanceHooks {
            release: crate::desktop::single_instance::release_for_relaunch,
            reclaim: crate::desktop::single_instance::reclaim,
        },
    );
    let builder = tauri::Builder::new();

    let builder = builder
        .setup(|app| {
            let app_handle = app.handle().clone();
            crate::bridge::bindings::mount_events(&app_handle);
            crate::desktop::autostart::init(&app_handle)?;
            crate::config::detect_first_install(&app_handle);
            crate::service::update::prune_cached_installers(&app_handle);
            crate::desktop::window_effects::disable_native_transparency_once(&app_handle);
            build_main_window(&app_handle)?;
            let language = crate::config::get_store_dat_setting(&app_handle).language;
            crate::config::i18n::set_language(crate::config::i18n::lang_from_setting(&language));
            #[cfg(target_os = "macos")]
            install_macos_menu(&app_handle)?;
            tray(&app_handle)?;
            register_global_show_shortcut(&app_handle);
            setup(app_handle.clone());
            Ok(())
        })
        .on_menu_event(|app, event| handle_shell_menu_event(app, &event))
        .on_window_event(|window, event| handle_shell_window_event(window, event))
        .on_webview_event(|webview, event| handle_shell_webview_event(webview, event));

    #[cfg(all(not(windows), not(debug_assertions)))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        crate::desktop::window::show_main_window(app);
    }));

    let builder = builder
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(WINDOW_STATE_FLAGS)
                .with_filter(|label| label == MAIN_WINDOW_LABEL)
                .skip_initial_state(MAIN_WINDOW_LABEL)
                .with_legacy_store(
                    crate::config::store_dat_file_name(),
                    crate::config::STORE_WINDOW_STATE_KEY,
                    MAIN_WINDOW_LABEL,
                )
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build());

    #[cfg(target_os = "macos")]
    // nosemgrep
    let in_app_bundle = std::env::current_exe()
        .map(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"))
        .unwrap_or(false);
    #[cfg(not(target_os = "macos"))]
    let in_app_bundle = true;
    let builder = builder
        .manage(NativeNotificationsAvailable(in_app_bundle))
        .manage(crate::desktop::window_session::WindowRegistry::default())
        .manage(AppServices::default());
    let builder = if in_app_bundle {
        builder.plugin(tauri_plugin_notifications::init())
    } else {
        log::info!(
            "未运行在 .app 包内，跳过 tauri-plugin-notifications：macOS 的系统通知需要 .app 包，\
             打包后自动生效"
        );
        builder
    };

    let builder = builder.plugin(tauri_plugin_deep_link::init());

    builder
}
