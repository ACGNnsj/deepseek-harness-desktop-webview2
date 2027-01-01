use super::{ClipboardFilePath, ClipboardImageState};

pub(super) const CLIPBOARD_CF_DIB: u32 = 8;
pub(super) const CLIPBOARD_CF_DIBV5: u32 = 17;
const CLIPBOARD_PNG_FORMAT_NAME: &str = "PNG";

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn file_name_of(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

pub(super) async fn read_file_paths() -> Result<Vec<ClipboardFilePath>, String> {
    tokio::task::spawn_blocking(read_clipboard_file_paths_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_PATHS_TASK: {error}"))?
}

fn read_clipboard_file_paths_blocking() -> Result<Vec<ClipboardFilePath>, String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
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

pub(super) fn png_clipboard_format() -> u32 {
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

fn clipboard_has_format(format: u32) -> bool {
    use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;
    format != 0 && unsafe { IsClipboardFormatAvailable(format) != 0 }
}

fn native_image_state(has_dib: bool, has_png: bool) -> bool {
    has_dib || has_png
}

fn native_image_state_blocking() -> bool {
    let has_dib =
        clipboard_has_format(CLIPBOARD_CF_DIB) || clipboard_has_format(CLIPBOARD_CF_DIBV5);
    native_image_state(has_dib, clipboard_has_format(png_clipboard_format()))
}

pub(super) async fn read_native_image_state(app_handle: tauri::AppHandle) -> Result<bool, String> {
    // 首次探测时顺带懒启动系统剪贴板变更监听：之后由事件推送状态，
    // 前端不再依赖 focus/copy 的陈旧布尔缓存（子 WebView/剪贴板工具里复制的文本会让它过期）。
    ensure_clipboard_change_listener(app_handle);
    tokio::task::spawn_blocking(native_image_state_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_IMAGE_STATE_TASK: {error}"))
}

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

#[cfg(test)]
mod tests {
    use super::native_image_state;

    #[test]
    fn native_image_state_accepts_png_and_dib_clipboards() {
        assert!(native_image_state(true, false));
        assert!(native_image_state(true, true));
        assert!(!native_image_state(false, false));
        assert!(native_image_state(false, true));
    }
}
