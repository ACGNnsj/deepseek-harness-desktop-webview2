#[cfg(windows)]
use std::sync::OnceLock;
use tauri::WebviewWindowBuilder;
#[cfg(windows)]
use windows_sys::Win32::UI::{
    Shell::ExtractIconExW,
    WindowsAndMessaging::{HICON, ICON_BIG, ICON_SMALL, SendMessageW, WM_GETICON, WM_SETICON},
};

#[cfg(target_os = "macos")]
use super::SHELL_NAV_HEIGHT;
#[cfg(target_os = "macos")]
use super::scripts::macos_double_click_script;
use super::scripts::native_notifications_script;

#[cfg(target_os = "macos")]
const TRAFFIC_LIGHT_INSET_X: f64 = 18.0;

#[cfg(target_os = "macos")]
const TRAFFIC_LIGHT_VISUAL_OFFSET: f64 = 2.0;

#[cfg(windows)]
pub(super) fn load_exe_icons(exe: &std::path::Path) -> Option<(HICON, HICON)> {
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
pub(super) fn apply_windows_window_icon(window: &crate::WebviewWindow) {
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

pub(super) fn shell_window_transparent_for(transparency: bool, forced_opaque: bool) -> bool {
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

#[cfg(windows)]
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

pub(super) fn shell_frame_for(transparent: bool) -> bool {
    transparent && (cfg!(target_os = "linux") || cfg!(windows))
}

pub(super) fn with_shell_chrome<'a>(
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
    let transparency_risk = crate::desktop::window_effects::native_transparency_at_risk();
    #[cfg(target_os = "macos")]
    let theme = crate::config::get_dsh_theme(app);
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

pub(super) fn apply_window_background(app: &crate::AppHandle, window: &crate::WebviewWindow) {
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
pub(super) fn apply_shell_window_material(app: &crate::AppHandle, window: &crate::WebviewWindow) {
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
pub(super) fn apply_shell_window_material(app: &crate::AppHandle, window: &crate::WebviewWindow) {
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
