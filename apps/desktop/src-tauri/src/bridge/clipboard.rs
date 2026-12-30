use super::error::IpcError;
use crate::app_services::{ensure_services};
#[cfg(target_os = "linux")]
pub(crate) mod x11_owner {
    use crate::app_services::ensure_services;
    use std::sync::mpsc::{self, SyncSender};

    pub(crate) struct Request {
        text: String,
        reply: SyncSender<Result<(), String>>,
    }

    pub(super) fn initialize<T: Clone>(
        slot: &mut Option<T>,
        create: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        if let Some(existing) = slot.as_ref() {
            return Ok(existing.clone());
        }
        let value = create()?;
        *slot = Some(value.clone());
        Ok(value)
    }

    fn spawn_owner() -> Result<mpsc::Sender<Request>, String> {
        let (sender, receiver) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("x11-clipboard-owner".into())
            .spawn(move || {
                let mut clipboard = None;
                for request in receiver {
                    if clipboard.is_none() {
                        match arboard::Clipboard::new() {
                            Ok(created) => clipboard = Some(created),
                            Err(error) => {
                                let _ = request
                                    .reply
                                    .send(Err(format!("CLIPBOARD_TEXT_ACCESS: {error}")));
                                continue;
                            }
                        }
                    }
                    let result = match clipboard.as_mut() {
                        Some(active) => active.set_text(request.text).map_err(|error| {
                            format!("CLIPBOARD_TEXT_WRITE: {error}")
                        }),
                        None => Err("CLIPBOARD_TEXT_ACCESS: clipboard unavailable".into()),
                    };
                    if result.is_err() {
                        clipboard = None;
                    }
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|error| format!("CLIPBOARD_X11_OWNER_FAILED: {error}"))?;
        Ok(sender)
    }

    pub(super) fn write<R: tauri::Runtime>(
        app: &crate::AppHandle<R>,
        text: String,
    ) -> Result<(), String> {
        let services = ensure_services(app);
        let mut guard = services
            .desktop
            .clipboard_sender
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let sender = initialize(&mut *guard, spawn_owner)?;
        let (reply, result) = mpsc::sync_channel(1);
        if sender.send(Request { text, reply }).is_err() {
            *guard = None;
            return Err("CLIPBOARD_TEXT_WRITE: X11 clipboard owner stopped".to_string());
        }
        drop(guard);
        result
            .recv()
            .map_err(|_| "CLIPBOARD_TEXT_WRITE: X11 clipboard owner stopped".to_string())?
    }
}

const PROTECTED_LIMIT: usize = 32;

#[derive(Default)]
pub(crate) struct ClipboardState {
    protected: Vec<String>,
}

impl ClipboardState {
    fn protect(&mut self, text: String) {
        if self.protected.contains(&text) {
            return;
        }
        if self.protected.len() >= PROTECTED_LIMIT {
            self.protected.remove(0);
        }
        self.protected.push(text);
    }

    fn hides(&self, text: &str) -> bool {
        self.protected.iter().any(|credential| credential == text)
    }
}

fn visible_clipboard_text(text: Option<String>, state: &ClipboardState) -> Option<String> {
    match text {
        Some(text) if state.hides(&text) => None,
        other => other,
    }
}

#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_text(app_handle: crate::AppHandle) -> Result<Option<String>, IpcError> {
    tokio::task::spawn_blocking(move || {
        let services = ensure_services(&app_handle);
        let state = services
            .desktop
            .clipboard_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut clipboard =
            arboard::Clipboard::new().map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
        let text = match clipboard.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(error) => return Err(format!("CLIPBOARD_TEXT_READ: {error}")),
        };
        Ok(visible_clipboard_text(text, &state))
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
    .map_err(IpcError::from_legacy)
}

#[derive(serde::Serialize, specta::Type)]
pub struct ClipboardFilePath {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

/// `clipboard-image-state` 事件载荷（仅 Windows 广播）。
#[derive(Clone, serde::Serialize, specta::Type, tauri_specta::Event)]
pub struct ClipboardImageState(pub bool);

#[cfg(windows)]
#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_file_paths() -> Result<Vec<ClipboardFilePath>, IpcError> {
    tokio::task::spawn_blocking(read_clipboard_file_paths_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_PATHS_TASK: {error}"))?
        .map_err(IpcError::from_legacy)
}

#[cfg(not(windows))]
#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_file_paths() -> Result<Vec<ClipboardFilePath>, IpcError> {
    Ok(Vec::new())
}

#[cfg(windows)]
fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn file_name_of(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

#[cfg(windows)]
fn read_clipboard_file_paths_blocking() -> Result<Vec<ClipboardFilePath>, String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY, INVALID_FILE_ATTRIBUTES,
    };
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    const CF_HDROP: u32 = 15;
    use windows_sys::Win32::UI::Shell::DragQueryFileW;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(format!("CLIPBOARD_PATHS_OPEN: {}", GetLastError()));
        }
        let result = (|| {
            let handle = GetClipboardData(CF_HDROP);
            if handle.is_null() {
                return Ok(Vec::new());
            }
            let count = DragQueryFileW(handle as _, 0xFFFFFFFF, std::ptr::null_mut(), 0);
            let mut out = Vec::with_capacity(count as usize);
            for index in 0..count {
                let length = DragQueryFileW(handle as _, index, std::ptr::null_mut(), 0);
                let mut buffer = vec![0u16; (length + 1) as usize];
                DragQueryFileW(handle as _, index, buffer.as_mut_ptr(), buffer.len() as u32);
                let path = String::from_utf16(&buffer[..length as usize])
                    .map_err(|error| format!("CLIPBOARD_PATHS_DECODE: {error}"))?;
                let attributes = GetFileAttributesW(wide_null(&path).as_ptr());
                out.push(ClipboardFilePath {
                    name: file_name_of(&path),
                    path,
                    is_dir: attributes != INVALID_FILE_ATTRIBUTES
                        && attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                });
            }
            Ok(out)
        })();
        CloseClipboard();
        result
    }
}

#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn write_text<R: tauri::Runtime>(app: &crate::AppHandle<R>, text: String) -> Result<(), String> {
    // Linux 一律交给长期存活的 owner 线程。即使设置了 WAYLAND_DISPLAY，arboard 在
    // Wayland data-control 初始化失败时也会回退到 X11；只按环境变量判断会在短期
    // Clipboard 释放时丢掉尚未被剪贴板管理器接管的 X11 内容。
    #[cfg(target_os = "linux")]
    {
        let wayland_session = std::env::var_os("WAYLAND_DISPLAY").is_some();
        match x11_owner::write(app, text.clone()) {
            Ok(()) => Ok(()),
            // owner 线程拿不到可用后端时，纯 Wayland 会话仍尝试当前线程的 arboard。
            Err(_) if wayland_session => {
                let mut clipboard = arboard::Clipboard::new()
                    .map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
                clipboard
                    .set_text(text)
                    .map_err(|error| format!("CLIPBOARD_TEXT_WRITE: {error}"))
            }
            Err(error) => Err(error),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
        clipboard
            .set_text(text)
            .map_err(|error| format!("CLIPBOARD_TEXT_WRITE: {error}"))
    }
}

#[tauri::command]
#[specta::specta]
pub async fn write_clipboard_text(
    app_handle: crate::AppHandle,
    text: String,
) -> Result<(), IpcError> {
    tokio::task::spawn_blocking(move || {
        let services = ensure_services(&app_handle);
        let _state = services
            .desktop
            .clipboard_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        write_text(&app_handle, text)
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
    .map_err(IpcError::from_legacy)
}

pub(crate) async fn write_protected_clipboard_text<R: tauri::Runtime>(
    text: String,
    app_handle: &crate::AppHandle<R>,
) -> Result<(), String> {
    let app_handle = app_handle.clone();
    tokio::task::spawn_blocking(move || {
        let services = ensure_services(&app_handle);
        let mut state = services
            .desktop
            .clipboard_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        write_text(&app_handle, text.clone())?;
        state.protect(text);
        Ok(())
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
}

#[cfg(test)]
mod protected_tests {
    use super::{ClipboardState, PROTECTED_LIMIT, visible_clipboard_text};

    #[test]
    fn every_protected_login_link_stays_hidden_from_clipboard_readers() {
        let first = "http://127.0.0.1:3080/?token=first".to_string();
        let second = "http://127.0.0.1:3081/?token=second".to_string();
        let mut state = ClipboardState::default();
        state.protect(first.clone());
        state.protect(second.clone());
        assert_eq!(visible_clipboard_text(Some(first.clone()), &state), None);
        assert_eq!(
            visible_clipboard_text(Some(second.clone()), &state),
            None
        );
        assert_eq!(
            visible_clipboard_text(Some("plain text".into()), &state),
            Some("plain text".to_string())
        );
        assert_eq!(
            visible_clipboard_text(Some(first), &ClipboardState::default()),
            Some("http://127.0.0.1:3080/?token=first".to_string())
        );
        assert_eq!(visible_clipboard_text(None, &state), None);
        for index in 0..PROTECTED_LIMIT + 4 {
            state.protect(format!("http://127.0.0.1:3080/?token={index}"));
        }
        assert_eq!(state.protected.len(), PROTECTED_LIMIT);
        assert!(state.hides(&format!(
            "http://127.0.0.1:3080/?token={}",
            PROTECTED_LIMIT + 3
        )));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod x11_owner_tests {
    use super::x11_owner::initialize;

    #[test]
    fn x11_owner_initialization_retries_after_failure() {
        let mut slot = None;
        assert_eq!(
            initialize(&mut slot, || Err::<String, _>("temporary".into())).unwrap_err(),
            "temporary"
        );
        assert!(slot.is_none());
        assert_eq!(
            initialize(&mut slot, || Ok("owner".to_string())).unwrap(),
            "owner"
        );
        assert_eq!(
            initialize(&mut slot, || Ok("replacement".to_string())).unwrap(),
            "owner"
        );
        assert_eq!(slot.as_deref(), Some("owner"));
    }
}
#[cfg(windows)]
#[derive(serde::Serialize)]
pub struct ClipboardPasteImage {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

#[cfg(windows)]
const CLIPBOARD_CF_DIB: u32 = 8;

#[cfg(windows)]
const CLIPBOARD_CF_DIBV5: u32 = 17;

#[cfg(windows)]
const CLIPBOARD_PNG_FORMAT_NAME: &str = "PNG";

#[cfg(windows)]
const PASTE_IMAGE_MAX_EDGE: u32 = 2560;

#[cfg(windows)]
const PASTE_IMAGE_JPEG_QUALITY: u8 = 85;

#[cfg(windows)]
const PASTE_IMAGE_MAX_PIXELS: u64 = 3840 * 2160 * 2;

#[cfg(windows)]
fn native_image_state(has_dib: bool, has_png: bool) -> bool {
    has_dib || has_png
}

#[cfg(windows)]
#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_native_image_state(app_handle: tauri::AppHandle) -> Result<bool, IpcError> {
    // 首次探测时顺带懒启动系统剪贴板变更监听：之后由事件推送状态，
    // 前端不再依赖 focus/copy 的陈旧布尔缓存（子 WebView/剪贴板工具里复制的文本会让它过期）。
    ensure_clipboard_change_listener(app_handle);
    tokio::task::spawn_blocking(native_image_state_blocking)
        .await
        .map_err(|error| IpcError::from(format!("CLIPBOARD_IMAGE_STATE_TASK: {error}")))
}

#[cfg(windows)]
fn ensure_clipboard_change_listener(app: tauri::AppHandle) {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("clipboard-change-listener".into())
            .spawn(move || clipboard_listener_thread(app));
    });
}

/// 系统剪贴板变更监听线程：消息窗口 + `AddClipboardFormatListener`，
/// 每次 `WM_CLIPBOARDUPDATE` 广播当前「是否含图片」给所有前端 webview。
#[cfg(windows)]
fn clipboard_listener_thread(app: tauri::AppHandle) {
    use tauri_specta::Event as _;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::DataExchange::AddClipboardFormatListener;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
        RegisterClassW, TranslateMessage, WM_CLIPBOARDUPDATE, WNDCLASSW,
    };
    let class_name: Vec<u16> = "dsh-clipboard-listener"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let class = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(DefWindowProcW),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: std::ptr::null_mut(),
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    // SAFETY: 窗口类/消息窗口/监听注册的每一步都查返回值，失败即记日志退出；
    // 消息结构体零初始化后交由 GetMessageW 填充。
    // nosemgrep
    unsafe {
        let atom = RegisterClassW(&class);
        if atom == 0 {
            log::warn!("[clipboard] listener window class registration failed");
            return;
        }
        let hwnd: HWND = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            log::warn!("[clipboard] listener window creation failed");
            return;
        }
        if AddClipboardFormatListener(hwnd) == 0 {
            log::warn!("[clipboard] AddClipboardFormatListener failed");
            return;
        }
        // 注册成功即刻广播一次初始状态：此后变更都会排进 WM_CLIPBOARDUPDATE，
        // 前端不依赖注册前的旧探测值，也不会漏掉「探测后、注册前」的变更。
        let initial_state = native_image_state_blocking();
        if let Err(error) = ClipboardImageState(initial_state).emit(&app) {
            log::warn!("[clipboard] initial image state emit failed: {error}");
        }
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let result = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if result <= 0 {
                break;
            }
            if msg.message == WM_CLIPBOARDUPDATE {
                let state = native_image_state_blocking();
                if let Err(error) = ClipboardImageState(state).emit(&app) {
                    log::warn!("[clipboard] image state emit failed: {error}");
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(windows))]
#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_native_image_state() -> Result<bool, IpcError> {
    Ok(false)
}

#[cfg(windows)]
#[tauri::command]
pub async fn read_clipboard_paste_image() -> Result<tauri::ipc::Response, String> {
    tokio::task::spawn_blocking(read_clipboard_paste_image_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_PASTE_TASK: {error}"))?
}

#[cfg(not(windows))]
#[tauri::command]
pub async fn read_clipboard_paste_image() -> Result<tauri::ipc::Response, String> {
    Ok(tauri::ipc::Response::new(Vec::<u8>::new()))
}

#[cfg(windows)]
fn png_clipboard_format() -> u32 {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    // 注册格式名进程内恒定，缓存避免每次探测都堆分配 + 系统调用。
    static FORMAT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *FORMAT.get_or_init(|| {
        let name: Vec<u16> = CLIPBOARD_PNG_FORMAT_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    })
}

#[cfg(windows)]
fn clipboard_has_format(format: u32) -> bool {
    use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;
    format != 0 && unsafe { IsClipboardFormatAvailable(format) != 0 }
}

#[cfg(windows)]
fn native_image_state_blocking() -> bool {
    let has_dib =
        clipboard_has_format(CLIPBOARD_CF_DIB) || clipboard_has_format(CLIPBOARD_CF_DIBV5);
    native_image_state(has_dib, clipboard_has_format(png_clipboard_format()))
}

#[cfg(windows)]
fn read_clipboard_image_bytes() -> Result<Option<Vec<u8>>, String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    let png = png_clipboard_format();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(format!("CLIPBOARD_PASTE_OPEN: {}", GetLastError()));
        }
        let result = (|| {
            let mut handle = std::ptr::null_mut();
            for format in [png, CLIPBOARD_CF_DIB, CLIPBOARD_CF_DIBV5] {
                let candidate = GetClipboardData(format);
                if !candidate.is_null() {
                    handle = candidate;
                    break;
                }
            }
            if handle.is_null() {
                return Ok(None);
            }
            let size = GlobalSize(handle);
            if size == 0 {
                return Ok(None);
            }
            let pointer = GlobalLock(handle);
            if pointer.is_null() {
                return Ok(None);
            }
            let bytes = std::slice::from_raw_parts(pointer.cast::<u8>(), size).to_vec();
            GlobalUnlock(handle);
            Ok(Some(bytes))
        })();
        CloseClipboard();
        result
    }
}

#[cfg(windows)]
fn dib_size(dib: &[u8]) -> Option<(u32, u32)> {
    if dib.len() < 16 { return None }
    let width = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
    let height = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    if width <= 0 || height == 0 { return None }
    Some((width as u32, height.unsigned_abs()))
}

#[cfg(windows)]
fn decode_paste_dib(dib: &[u8]) -> Result<image::RgbaImage, String> {
    if let Some((width, height)) = dib_size(dib) {
        let pixels = u64::from(width) * u64::from(height);
        if pixels > PASTE_IMAGE_MAX_PIXELS {
            return Err(format!("CLIPBOARD_PASTE_DIB_TOO_LARGE: {width}x{height} exceeds {PASTE_IMAGE_MAX_PIXELS} pixels"))
        }
    }
    let decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(std::io::Cursor::new(dib))
        .map_err(|error| format!("CLIPBOARD_PASTE_DIB: {error}"))?;
    let pixels = image::DynamicImage::from_decoder(decoder)
        .map_err(|error| format!("CLIPBOARD_PASTE_DIB: {error}"))?;
    Ok(pixels.to_rgba8())
}

#[cfg(windows)]
fn is_png_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
}

#[cfg(windows)]
const PASTE_PNG_TRANSCODE_MIN_BYTES: usize = 2 * 1024 * 1024;

#[cfg(windows)]
fn decode_paste_png(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > PASTE_IMAGE_MAX_PIXELS {
        return Err(format!("CLIPBOARD_PASTE_PNG_TOO_LARGE: {width}x{height} exceeds {PASTE_IMAGE_MAX_PIXELS} pixels"));
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?;
    Ok(reader
        .decode()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?
        .to_rgba8())
}

#[cfg(windows)]
fn read_clipboard_paste_image_blocking() -> Result<tauri::ipc::Response, String> {
    match read_clipboard_image_bytes()? {
        Some(bytes) if is_png_bytes(&bytes) => {
            if bytes.len() <= PASTE_PNG_TRANSCODE_MIN_BYTES {
                return Ok(tauri::ipc::Response::new(bytes));
            }
            // 大 PNG 直透传会把整份原始字节丢给前端做预览与上传：
            // 解码缩放后转 JPEG，失败时回退透传保证粘贴不丢图。
            match decode_paste_png(&bytes).and_then(encode_paste_image) {
                Ok(image) => Ok(tauri::ipc::Response::new(image.data)),
                Err(error) => {
                    log::warn!("CLIPBOARD_PASTE_PNG_TRANSCODE_FAILED: {error}; falling back to raw bytes");
                    Ok(tauri::ipc::Response::new(bytes))
                }
            }
        }
        Some(dib) => {
            let image = encode_paste_image(decode_paste_dib(&dib)?)?;
            Ok(tauri::ipc::Response::new(image.data))
        }
        None => Ok(tauri::ipc::Response::new(Vec::<u8>::new())),
    }
}

#[cfg(windows)]
fn flatten_over_white(pixels: image::RgbaImage) -> image::RgbImage {
    let (width, height) = pixels.dimensions();
    let raw = pixels.into_raw();
    let mut out = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in raw.chunks_exact(4) {
        let a = px[3];
        if a == 255 {
            out.extend_from_slice(&px[..3]);
        } else if a == 0 {
            out.extend_from_slice(&[255, 255, 255]);
        } else {
            let a = u32::from(a);
            let inv = 255 * (255 - a);
            out.push(((u32::from(px[0]) * a + inv) / 255) as u8);
            out.push(((u32::from(px[1]) * a + inv) / 255) as u8);
            out.push(((u32::from(px[2]) * a + inv) / 255) as u8);
        }
    }
    image::RgbImage::from_raw(width, height, out).expect("valid rgb buffer")
}

#[cfg(windows)]
fn encode_paste_image(pixels: image::RgbaImage) -> Result<ClipboardPasteImage, String> {
    use image::imageops::FilterType;
    let edge = pixels.width().max(pixels.height());
    let scaled = if edge > PASTE_IMAGE_MAX_EDGE {
        let scale = PASTE_IMAGE_MAX_EDGE as f64 / edge as f64;
        let width = ((pixels.width() as f64 * scale).round() as u32).max(1);
        let height = ((pixels.height() as f64 * scale).round() as u32).max(1);
        image::DynamicImage::ImageRgba8(pixels).resize(width, height, FilterType::Triangle)
    } else {
        image::DynamicImage::ImageRgba8(pixels)
    };
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
        &mut bytes,
        PASTE_IMAGE_JPEG_QUALITY,
    );
    encoder
        .encode_image(&flatten_over_white(scaled.into_rgba8()))
        .map_err(|error| format!("CLIPBOARD_PASTE_ENCODE: {error}"))?;
    Ok(ClipboardPasteImage {
        name: "clipboard.jpg".to_string(),
        mime: "image/jpeg".to_string(),
        data: bytes,
    })
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    #[test]
    fn native_image_state_accepts_png_and_dib_clipboards() {
        assert!(native_image_state(true, false));
        assert!(native_image_state(true, true));
        assert!(!native_image_state(false, false));
        assert!(native_image_state(false, true));
    }

    #[test]
    fn png_bytes_are_detected_by_signature() {
        assert!(is_png_bytes(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0]));
        assert!(!is_png_bytes(&[0x89, b'P', b'N', b'G']));
        assert!(!is_png_bytes(&[0xff, 0xd8, 0xff]));
        assert!(!is_png_bytes(&[]));
    }

    #[test]
    fn encode_paste_image_downscales_to_the_max_edge() {
        let pixels = image::RgbaImage::from_pixel(2600, 20, image::Rgba([10, 20, 30, 255]));
        let payload = encode_paste_image(pixels).expect("encode");
        assert_eq!(payload.name, "clipboard.jpg");
        assert_eq!(payload.mime, "image/jpeg");
        let bytes = &payload.data;
        assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
        let decoded = image::load_from_memory(bytes).expect("jpeg").to_rgb8();
        assert_eq!(decoded.width(), 2560);
        assert_eq!(decoded.height(), 20);
        let pixel = decoded.get_pixel(0, 0).0;
        assert!(
            pixel[0].abs_diff(10) <= 3 && pixel[1].abs_diff(20) <= 3 && pixel[2].abs_diff(30) <= 3,
            "pixel {pixel:?}"
        );
    }

    #[test]
    fn encode_paste_image_keeps_small_images() {
        let pixels = image::RgbaImage::from_pixel(4, 2, image::Rgba([10, 20, 30, 255]));
        let payload = encode_paste_image(pixels).expect("encode");
        let bytes = &payload.data;
        let decoded = image::load_from_memory(bytes).expect("jpeg").to_rgb8();
        assert_eq!(decoded.dimensions(), (4, 2));
        let pixel = decoded.get_pixel(0, 0).0;
        assert!(
            pixel[0].abs_diff(10) <= 3 && pixel[1].abs_diff(20) <= 3 && pixel[2].abs_diff(30) <= 3,
            "pixel {pixel:?}"
        );
    }

    fn dib(width: i32, height: i32, bpp: u16, pixels: &[u8]) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(&40u32.to_le_bytes());
        header.extend_from_slice(&width.to_le_bytes());
        header.extend_from_slice(&height.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&bpp.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0i32.to_le_bytes());
        header.extend_from_slice(&0i32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(pixels);
        header
    }

    #[test]
    fn decodes_32bit_dib_pixels() {
        let pixels = [10u8, 20, 30, 0, 40, 50, 60, 255];
        let decoded = decode_paste_dib(&dib(2, 1, 32, &pixels)).expect("dib");
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.get_pixel(0, 0).0[..3], [30, 20, 10]);
        assert_eq!(decoded.get_pixel(1, 0).0[..3], [60, 50, 40]);
    }

    #[test]
    fn decodes_24bit_dib_rows() {
        let pixels = [10u8, 20, 30, 40, 50, 60, 0, 0];
        let decoded = decode_paste_dib(&dib(2, 1, 24, &pixels)).expect("dib");
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.get_pixel(0, 0).0[..3], [30, 20, 10]);
        assert_eq!(decoded.get_pixel(1, 0).0[..3], [60, 50, 40]);
    }

    #[test]
    fn dib_size_reads_header_dimensions() {
        assert_eq!(dib_size(&dib(3840, 2160, 32, &[])), Some((3840, 2160)));
        assert_eq!(dib_size(&dib(800, -600, 32, &[])), Some((800, 600)));
        assert_eq!(dib_size(&[0u8; 8]), None);
    }

    #[test]
    fn rejects_oversized_dib_before_decoding() {
        let error = decode_paste_dib(&dib(7680, 4320, 32, &[])).expect_err("oversized dib must be rejected");
        assert!(error.contains("CLIPBOARD_PASTE_DIB_TOO_LARGE"), "error: {error}");
        let normal = decode_paste_dib(&dib(3840, 2160, 32, &[])).expect_err("empty pixels still fail decode");
        assert!(!normal.contains("CLIPBOARD_PASTE_DIB_TOO_LARGE"), "error: {normal}");
    }

    #[test]
    fn flatten_over_white_blends_transparent_pixels() {
        let mut pixels = image::RgbaImage::new(1, 1);
        pixels.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        let flat = flatten_over_white(pixels);
        assert_eq!(flat.get_pixel(0, 0).0, [255, 255, 255]);
    }
}
