#[tauri::command]
pub async fn read_clipboard_text() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(|| {
        let mut clipboard =
            arboard::Clipboard::new().map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
        match clipboard.get_text() {
            Ok(text) => Ok(Some(text)),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(error) => Err(format!("CLIPBOARD_TEXT_READ: {error}")),
        }
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
}

#[derive(serde::Serialize)]
pub struct ClipboardFilePath {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[cfg(windows)]
#[tauri::command]
pub async fn read_clipboard_file_paths() -> Result<Vec<ClipboardFilePath>, String> {
    tokio::task::spawn_blocking(read_clipboard_file_paths_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_PATHS_TASK: {error}"))?
}

#[cfg(not(windows))]
#[tauri::command]
pub async fn read_clipboard_file_paths() -> Result<Vec<ClipboardFilePath>, String> {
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

#[tauri::command]
pub async fn write_clipboard_text(text: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let mut clipboard =
            arboard::Clipboard::new().map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
        clipboard
            .set_text(text)
            .map_err(|error| format!("CLIPBOARD_TEXT_WRITE: {error}"))
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
}
#[derive(serde::Serialize)]
pub struct ClipboardPastePayload {
    pub image: Option<ClipboardPasteImage>,
    pub text: Option<String>,
}

#[derive(serde::Serialize)]
pub struct ClipboardPasteImage {
    pub name: String,
    pub mime: String,
    pub data: String,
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

/// 只有浏览器必须现场把位图转成 PNG 时才接管粘贴：
/// 剪贴板已带 PNG 格式时浏览器直接读取原始字节，速度更快。
#[cfg(windows)]
fn native_image_state(has_dib: bool, has_png: bool) -> bool {
    has_dib && !has_png
}

#[cfg(windows)]
#[tauri::command]
pub async fn read_clipboard_native_image_state() -> Result<bool, String> {
    tokio::task::spawn_blocking(native_image_state_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_IMAGE_STATE_TASK: {error}"))
}

#[cfg(not(windows))]
#[tauri::command]
pub async fn read_clipboard_native_image_state() -> Result<bool, String> {
    Ok(false)
}

#[cfg(windows)]
#[tauri::command]
pub async fn read_clipboard_paste_payload() -> Result<ClipboardPastePayload, String> {
    tokio::task::spawn_blocking(read_clipboard_paste_payload_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_PASTE_TASK: {error}"))?
}

#[cfg(not(windows))]
#[tauri::command]
pub async fn read_clipboard_paste_payload() -> Result<ClipboardPastePayload, String> {
    Ok(ClipboardPastePayload { image: None, text: None })
}

#[cfg(windows)]
fn png_clipboard_format() -> u32 {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    let name: Vec<u16> = CLIPBOARD_PNG_FORMAT_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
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
fn read_clipboard_paste_payload_blocking() -> Result<ClipboardPastePayload, String> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|error| format!("CLIPBOARD_PASTE_ACCESS: {error}"))?;
    let text = match clipboard.get_text() {
        Ok(text) => Some(text),
        Err(arboard::Error::ContentNotAvailable) => None,
        Err(error) => return Err(format!("CLIPBOARD_PASTE_TEXT: {error}")),
    };
    let image = match clipboard.get_image() {
        Ok(data) => {
            let pixels =
                image::RgbaImage::from_raw(data.width as u32, data.height as u32, data.bytes.into_owned())
                    .ok_or_else(|| "CLIPBOARD_PASTE_PIXELS: invalid buffer".to_string())?;
            Some(encode_paste_image(pixels)?)
        }
        Err(arboard::Error::ContentNotAvailable) => None,
        Err(error) => return Err(format!("CLIPBOARD_PASTE_IMAGE: {error}")),
    };
    Ok(ClipboardPastePayload { image, text })
}

#[cfg(windows)]
fn encode_paste_image(pixels: image::RgbaImage) -> Result<ClipboardPasteImage, String> {
    use base64::Engine as _;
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
        .encode_image(&scaled.to_rgb8())
        .map_err(|error| format!("CLIPBOARD_PASTE_ENCODE: {error}"))?;
    Ok(ClipboardPasteImage {
        name: "clipboard.jpg".to_string(),
        mime: "image/jpeg".to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(&bytes),
    })
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn native_image_state_only_takes_over_dib_without_png() {
        assert!(native_image_state(true, false));
        assert!(!native_image_state(true, true));
        assert!(!native_image_state(false, false));
        assert!(!native_image_state(false, true));
    }

    #[test]
    fn encode_paste_image_downscales_to_the_max_edge() {
        let pixels = image::RgbaImage::from_pixel(2600, 20, image::Rgba([10, 20, 30, 255]));
        let payload = encode_paste_image(pixels).expect("encode");
        assert_eq!(payload.name, "clipboard.jpg");
        assert_eq!(payload.mime, "image/jpeg");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&payload.data)
            .expect("base64");
        assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
        let decoded = image::load_from_memory(&bytes).expect("jpeg").to_rgb8();
        assert_eq!(decoded.width(), 2560);
        assert_eq!(decoded.height(), 20);
        let pixel = decoded.get_pixel(0, 0).0;
        assert!(
            pixel[0].abs_diff(10) <= 3 && pixel[1].abs_diff(20) <= 3 && pixel[2].abs_diff(30) <= 3,
            "pixel {pixel:?}"
        );
    }

    #[test]
    fn encode_paste_image_keeps_small_images_and_drops_alpha() {
        let mut pixels = image::RgbaImage::new(4, 2);
        pixels.put_pixel(0, 0, image::Rgba([1, 2, 3, 0]));
        let payload = encode_paste_image(pixels).expect("encode");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&payload.data)
            .expect("base64");
        let decoded = image::load_from_memory(&bytes).expect("jpeg").to_rgb8();
        assert_eq!(decoded.dimensions(), (4, 2));
        let pixel = decoded.get_pixel(0, 0).0;
        assert!(
            pixel[0].abs_diff(1) <= 3 && pixel[1].abs_diff(2) <= 3 && pixel[2].abs_diff(3) <= 3,
            "pixel {pixel:?}"
        );
    }
}
