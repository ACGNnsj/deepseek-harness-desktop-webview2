use super::windows_fs_listener::{CLIPBOARD_CF_DIB, CLIPBOARD_CF_DIBV5, png_clipboard_format};

#[derive(serde::Serialize)]
pub struct ClipboardPasteImage {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

const PASTE_IMAGE_MAX_EDGE: u32 = 2560;
const PASTE_IMAGE_JPEG_QUALITY: u8 = 85;
const PASTE_IMAGE_MAX_PIXELS: u64 = 3840 * 2160 * 2;
const PASTE_PNG_TRANSCODE_MIN_BYTES: usize = 2 * 1024 * 1024;

pub(super) async fn read_paste_image() -> Result<tauri::ipc::Response, String> {
    tokio::task::spawn_blocking(read_clipboard_paste_image_blocking)
        .await
        .map_err(|error| format!("CLIPBOARD_PASTE_TASK: {error}"))?
}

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

fn dib_size(dib: &[u8]) -> Option<(u32, u32)> {
    if dib.len() < 16 {
        return None;
    }
    let width = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
    let height = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    if width <= 0 || height == 0 {
        return None;
    }
    Some((width as u32, height.unsigned_abs()))
}

fn decode_paste_dib(dib: &[u8]) -> Result<image::RgbaImage, String> {
    if let Some((width, height)) = dib_size(dib) {
        let pixels = u64::from(width) * u64::from(height);
        if pixels > PASTE_IMAGE_MAX_PIXELS {
            return Err(format!(
                "CLIPBOARD_PASTE_DIB_TOO_LARGE: {width}x{height} exceeds {PASTE_IMAGE_MAX_PIXELS} pixels"
            ));
        }
    }
    let decoder =
        image::codecs::bmp::BmpDecoder::new_without_file_header(std::io::Cursor::new(dib))
            .map_err(|error| format!("CLIPBOARD_PASTE_DIB: {error}"))?;
    let pixels = image::DynamicImage::from_decoder(decoder)
        .map_err(|error| format!("CLIPBOARD_PASTE_DIB: {error}"))?;
    Ok(pixels.to_rgba8())
}

fn is_png_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
}

fn decode_paste_png(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > PASTE_IMAGE_MAX_PIXELS {
        return Err(format!(
            "CLIPBOARD_PASTE_PNG_TOO_LARGE: {width}x{height} exceeds {PASTE_IMAGE_MAX_PIXELS} pixels"
        ));
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?;
    Ok(reader
        .decode()
        .map_err(|error| format!("CLIPBOARD_PASTE_PNG: {error}"))?
        .to_rgba8())
}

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
                    log::warn!(
                        "CLIPBOARD_PASTE_PNG_TRANSCODE_FAILED: {error}; falling back to raw bytes"
                    );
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let error =
            decode_paste_dib(&dib(7680, 4320, 32, &[])).expect_err("oversized dib must be rejected");
        assert!(
            error.contains("CLIPBOARD_PASTE_DIB_TOO_LARGE"),
            "error: {error}"
        );
        let normal =
            decode_paste_dib(&dib(3840, 2160, 32, &[])).expect_err("empty pixels still fail decode");
        assert!(
            !normal.contains("CLIPBOARD_PASTE_DIB_TOO_LARGE"),
            "error: {normal}"
        );
    }

    #[test]
    fn flatten_over_white_blends_transparent_pixels() {
        let mut pixels = image::RgbaImage::new(1, 1);
        pixels.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        let flat = flatten_over_white(pixels);
        assert_eq!(flat.get_pixel(0, 0).0, [255, 255, 255]);
    }
}
