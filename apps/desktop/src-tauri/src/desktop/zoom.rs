use crate::{AppHandle, WebviewWindow};
use tauri::Runtime;


pub fn apply_native_zoom<R: Runtime>(
    window: &WebviewWindow<R>,
    zoom_factor: f64,
) -> Result<(), String> {
    window
        .set_zoom(zoom_factor)
        .map_err(|error| format!("ZOOM_APPLY_FAILED: {error}"))
}

/// 建窗时立即写回缩放，让首帧就是用户设定的比例。
pub fn apply_zoom_on_load(app: &AppHandle, window: &WebviewWindow) -> Result<(), String> {
    apply_native_zoom(window, crate::config::get_store_dat_setting(app).zoom_factor)
}

/// 每次导航完成后重放缩放。WebView2 的 ZoomFactor 挂在 ICoreWebView2Controller 上，
/// 页面重载、端口切换或 controller 重建后会被重置回 1.0；只在建窗时设一次不足以让
/// 比例跨导航存活（Electron 靠 did-finish-load 钩子重放，这里是它的等价物）。
/// 幂等：值没变时 set_zoom 不产生可见变化，所以每次加载都写回是安全的。
pub fn replay_zoom_on_page_load(app: &AppHandle, window: &WebviewWindow) {
    let app = app.clone();
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = apply_zoom_on_load(&app, &window) {
            log::warn!("[zoom] replay after navigation failed: {error}");
        }
    });
}
