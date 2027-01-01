use super::identity::{GrantIdentity, opened_identity};
use std::io::Read;
use std::path::Path;

const DROP_READ_LIMIT: u64 = 32 * 1024 * 1024;

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// OneDrive Files On-Demand 云端占位符的回收属性：文件内容不在本地，
/// 读时由系统水合。普通文件/符号链接不带这两个属性，可与重解析点区分。
#[cfg(windows)]
pub(super) const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
#[cfg(windows)]
pub(super) const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

#[cfg(windows)]
pub(super) fn is_cloud_recall_attributes(attributes: u32) -> bool {
    attributes & (FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(windows)]
fn has_cloud_recall_attributes(file: &std::fs::File) -> bool {
    use std::os::windows::fs::MetadataExt;
    file.metadata()
        .is_ok_and(|metadata| is_cloud_recall_attributes(metadata.file_attributes()))
}

/// 对已消费授权的规范化路径执行受控读取：打开后基于同一句柄校验类型、
/// 文件身份与大小，再限长读取。抽出为独立函数以便测试「授权后路径被替换」场景。
pub(super) fn read_granted_file(
    canonical: &Path,
    identity: Option<GrantIdentity>,
) -> Result<Vec<u8>, String> {
    // Windows 下以不跟随最终组件重解析点的方式打开，符号链接替换在句柄层即被拒绝；
    // Unix/Windows 再用已打开句柄的文件身份与签发时比对，中间路径组件被
    // junction/符号链接换成其他目录时打开的是另一个文件，身份必然不同而被拒绝。
    #[cfg(windows)]
    let mut file = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(canonical)
            .map_err(|error| format!("DROP_BYTES_READ: {error}"))?
    };
    // OneDrive 云端占位符本身也是重解析点，用 FILE_FLAG_OPEN_REPARSE_POINT
    // 打开只拿到占位符句柄，读出空数据。检测到回收属性时改走普通打开触发
    // 系统水合；其后仍对最终句柄做 is_symlink、文件身份与类型/大小校验，
    // 路径被换成其他文件（含符号链接、云占位符）时身份必然不同而被拒。
    #[cfg(windows)]
    if has_cloud_recall_attributes(&file) {
        file =
            std::fs::File::open(canonical).map_err(|error| format!("DROP_BYTES_READ: {error}"))?;
    }
    // Unix 以 O_NONBLOCK 打开：路径被换成无写端的 FIFO 时打开立即返回，
    // 后续基于同一句柄的类型/身份检查随即拒绝，不会无限等待写端连接。
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK as _)
            .open(canonical)
            .map_err(|error| format!("DROP_BYTES_READ: {error}"))?
    };
    #[cfg(not(any(windows, unix)))]
    let file =
        std::fs::File::open(canonical).map_err(|error| format!("DROP_BYTES_READ: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
    #[cfg(windows)]
    if metadata.file_type().is_symlink() {
        return Err("DROP_BYTES_UNAUTHORIZED".to_string());
    }
    #[cfg(any(unix, windows))]
    if opened_identity(&file) != identity {
        return Err("DROP_BYTES_UNAUTHORIZED".to_string());
    }
    if !metadata.is_file() {
        return Err("DROP_BYTES_NOT_FILE".to_string());
    }
    if metadata.len() > DROP_READ_LIMIT {
        return Err("DROP_BYTES_TOO_LARGE".to_string());
    }

    let mut bytes = Vec::with_capacity(metadata.len().min(DROP_READ_LIMIT) as usize);
    file.take(DROP_READ_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("DROP_BYTES_READ: {error}"))?;
    if bytes.len() as u64 > DROP_READ_LIMIT {
        return Err("DROP_BYTES_TOO_LARGE".to_string());
    }
    Ok(bytes)
}
