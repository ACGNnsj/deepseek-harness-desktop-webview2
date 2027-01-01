use std::path::Path;

/// 签发时绑定的文件身份：Unix 为 `(dev, ino)`，Windows 为
/// `(卷序列号, 128 位 FileId)`；其他平台没有可比对的稳定身份，恒为 `()`。
/// 路径的中间组件被符号链接/junction 替换后，打开的将是另一个文件，
/// 其身份与签发时必然不同，从而在读取内容前拒绝。
#[cfg(unix)]
pub(super) type GrantIdentity = (u64, u64);
#[cfg(windows)]
pub(super) type GrantIdentity = (u64, [u8; 16]);
#[cfg(not(any(unix, windows)))]
pub(super) type GrantIdentity = ();

#[cfg(unix)]
pub(super) fn grant_identity(canonical: &Path) -> Option<GrantIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(canonical).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
pub(super) fn grant_identity(canonical: &Path) -> Option<GrantIdentity> {
    let file = std::fs::File::open(canonical).ok()?;
    handle_identity(&file)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn grant_identity(_canonical: &Path) -> Option<GrantIdentity> {
    None
}

#[cfg(unix)]
pub(super) fn opened_identity(file: &std::fs::File) -> Option<GrantIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
pub(super) fn opened_identity(file: &std::fs::File) -> Option<GrantIdentity> {
    handle_identity(file)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn opened_identity(_file: &std::fs::File) -> Option<GrantIdentity> {
    None
}

#[cfg(windows)]
fn handle_identity(file: &std::fs::File) -> Option<GrantIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: file 是调用方持有的有效文件句柄，其生命周期覆盖本次调用；
    // info 指向栈上可变缓冲区，大小与 FILE_ID_INFO 一致，调用期间不会被移动。
    // 该 FFI 是读取 Windows 128 位 FileId 的唯一途径，std 无安全替代，故保留 unsafe。
    let ok = unsafe {
        // nosemgrep
        GetFileInformationByHandleEx(
            file.as_raw_handle() as HANDLE,
            FileIdInfo,
            std::ptr::addr_of_mut!(info) as *mut _,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((info.VolumeSerialNumber, info.FileId.Identifier))
}
