use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DROP_GRANT_TTL: Duration = Duration::from_secs(30);
const DROP_GRANT_MAX_ENTRIES: usize = 256;
const DROP_READ_LIMIT: u64 = 32 * 1024 * 1024;

/// 签发时绑定的文件身份：Unix 为 `(dev, ino)`，Windows 为
/// `(卷序列号, 128 位 FileId)`；其他平台没有可比对的稳定身份，恒为 `()`。
/// 路径的中间组件被符号链接/junction 替换后，打开的将是另一个文件，
/// 其身份与签发时必然不同，从而在读取内容前拒绝。
#[cfg(unix)]
type GrantIdentity = (u64, u64);
#[cfg(windows)]
type GrantIdentity = (u64, [u8; 16]);
#[cfg(not(any(unix, windows)))]
type GrantIdentity = ();

#[cfg(unix)]
fn grant_identity(canonical: &Path) -> Option<GrantIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(canonical).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn grant_identity(canonical: &Path) -> Option<GrantIdentity> {
    let file = std::fs::File::open(canonical).ok()?;
    handle_identity(&file)
}

#[cfg(not(any(unix, windows)))]
fn grant_identity(_canonical: &Path) -> Option<GrantIdentity> {
    None
}

#[cfg(unix)]
fn opened_identity(file: &std::fs::File) -> Option<GrantIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn opened_identity(file: &std::fs::File) -> Option<GrantIdentity> {
    handle_identity(file)
}

#[cfg(not(any(unix, windows)))]
fn opened_identity(_file: &std::fs::File) -> Option<GrantIdentity> {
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
    let ok = unsafe {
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

#[derive(Default)]
struct DropGrantStore {
    // 值：(过期时间, 文件身份, 剩余可消费次数)。默认 1 次；同一文件被重复拖放时累加，
    // 避免先发起的拖放 announce 在处理完慢速前置文件后因授权被第二次拖放覆盖而误拒。
    entries: HashMap<(String, PathBuf), (Instant, Option<GrantIdentity>, u32)>,
}

impl DropGrantStore {
    fn prune_expired(&mut self, now: Instant) {
        self.entries
            .retain(|_, (expires_at, _, _)| *expires_at > now);
    }

    fn grant_at(&mut self, webview_label: &str, paths: &[PathBuf], now: Instant) {
        self.prune_expired(now);
        let expires_at = now + DROP_GRANT_TTL;
        for path in paths {
            // 只为真实存在的非目录文件签发读取许可
            let Ok(canonical) = dunce::canonicalize(path) else {
                continue;
            };
            if !canonical.is_file() {
                continue;
            }
            let identity = grant_identity(&canonical);
            // Unix/Windows 上取不到文件身份就不签发（无法绑定到具体文件）
            #[cfg(any(unix, windows))]
            if identity.is_none() {
                continue;
            }
            let key = (webview_label.to_string(), canonical);
            // 复签已有 key 只会覆盖不增长，不必为此淘汰其他有效授权；改为累加消费次数
            // 并刷新过期时间与文件身份，让每次拖放的 announce 都能各读取一次。
            if let Some(existing) = self.entries.get_mut(&key) {
                existing.0 = expires_at;
                existing.1 = identity;
                existing.2 = existing.2.saturating_add(1);
                continue;
            }
            if self.entries.len() >= DROP_GRANT_MAX_ENTRIES {
                // 只淘汰过期时间严格早于本次授权的条目；没有候选时停止签发，
                // 避免一次拖放内签发过多文件时误淘汰本批刚签发的授权。
                let oldest = self
                    .entries
                    .iter()
                    .filter(|(_, (exp, _, _))| *exp < expires_at)
                    .min_by_key(|(_, (exp, _, _))| *exp)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(oldest) => {
                        self.entries.remove(&oldest);
                    }
                    None => continue,
                }
            }
            self.entries.insert(key, (expires_at, identity, 1));
        }
    }

    fn consume_at(
        &mut self,
        webview_label: &str,
        canonical: &Path,
        now: Instant,
    ) -> Option<Option<GrantIdentity>> {
        self.prune_expired(now);
        let key = (webview_label.to_string(), canonical.to_path_buf());
        let (identity, remove) = {
            let Some((_, identity, uses)) = self.entries.get_mut(&key) else {
                return None;
            };
            let identity = *identity;
            if *uses > 1 {
                *uses -= 1;
                (identity, false)
            } else {
                (identity, true)
            }
        };
        if remove {
            self.entries.remove(&key);
        }
        Some(identity)
    }
}

fn drop_grants() -> &'static Mutex<DropGrantStore> {
    static STORE: OnceLock<Mutex<DropGrantStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(DropGrantStore::default()))
}

/// 在系统级 `DragDropEvent::Drop` 触发时登记允许读取的拖放文件路径。
pub(crate) fn grant_dropped_paths(webview_label: &str, paths: &[PathBuf]) {
    let mut store = drop_grants()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.grant_at(webview_label, paths, Instant::now());
}

fn consume_dropped_path(webview_label: &str, canonical: &Path) -> Option<Option<GrantIdentity>> {
    let mut store = drop_grants()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.consume_at(webview_label, canonical, Instant::now())
}

/// 与签发侧（`handle_shell_webview_event`）一致的 loopback 判定，消费时复核，
/// 防止 webview 在授权 TTL 内被导航到非 loopback 页面后借同 label 消费授权。
fn is_loopback_webview(webview: &crate::Webview) -> bool {
    webview
        .url()
        .map(|url| {
            matches!(
                url.host_str(),
                Some("127.0.0.1") | Some("[::1]") | Some("localhost")
            )
        })
        .unwrap_or(false)
}

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[tauri::command]
pub async fn show_drop_error(window: crate::Window, message: String) -> Result<(), String> {
    if message.is_empty() || message.len() > 4096 {
        return Err("DROP_ERROR_INVALID_MESSAGE".to_string());
    }
    rfd::AsyncMessageDialog::new()
        .set_parent(&window)
        .set_title("图片读取失败 / Image read failed")
        .set_description(&message)
        .set_level(rfd::MessageLevel::Error)
        .show()
        .await;
    Ok(())
}

#[tauri::command]
pub async fn read_dropped_file_bytes(
    webview: crate::Webview,
    path: String,
) -> Result<tauri::ipc::Response, String> {
    if !is_loopback_webview(&webview) {
        return Err("DROP_BYTES_UNAUTHORIZED".to_string());
    }
    let label = webview.label().to_string();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let canonical =
            dunce::canonicalize(&path).map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
        let Some(identity) = consume_dropped_path(&label, &canonical) else {
            return Err("DROP_BYTES_UNAUTHORIZED".to_string());
        };

        // Windows 下以不跟随最终组件重解析点的方式打开，符号链接替换在句柄层即被拒绝；
        // Unix/Windows 再用已打开句柄的文件身份与签发时比对，中间路径组件被
        // junction/符号链接换成其他目录时打开的是另一个文件，身份必然不同而被拒绝。
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&canonical)
                .map_err(|error| format!("DROP_BYTES_READ: {error}"))?
        };
        // Unix 以 O_NONBLOCK 打开：路径被换成无写端的 FIFO 时打开立即返回，
        // 后续基于同一句柄的类型/身份检查随即拒绝，不会无限等待写端连接。
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK as _)
                .open(&canonical)
                .map_err(|error| format!("DROP_BYTES_READ: {error}"))?
        };
        #[cfg(not(any(windows, unix)))]
        let file =
            std::fs::File::open(&canonical).map_err(|error| format!("DROP_BYTES_READ: {error}"))?;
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
    })
    .await
    .map_err(|error| format!("DROP_BYTES_TASK: {error}"))??;
    Ok(tauri::ipc::Response::new(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_is_webview_scoped_single_use_and_expires() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.png");
        std::fs::write(&file, b"png").unwrap();
        let canonical = dunce::canonicalize(&file).unwrap();

        let mut store = DropGrantStore::default();
        let t0 = Instant::now();
        store.grant_at("main", &[file.clone()], t0);

        // 其他 webview 不可消费
        assert!(store.consume_at("remote-1", &canonical, t0).is_none());
        // 正确 webview 仅能消费一次
        assert!(store.consume_at("main", &canonical, t0).is_some());
        assert!(store.consume_at("main", &canonical, t0).is_none());

        // 过期后不可消费
        store.grant_at("main", &[file], t0);
        assert!(
            store
                .consume_at(
                    "main",
                    &canonical,
                    t0 + DROP_GRANT_TTL + Duration::from_secs(1)
                )
                .is_none()
        );
    }

    #[test]
    fn regrant_at_capacity_does_not_evict_unrelated_grant() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..DROP_GRANT_MAX_ENTRIES)
            .map(|index| {
                let file = dir.path().join(format!("sample-{index}.png"));
                std::fs::write(&file, b"png").unwrap();
                file
            })
            .collect();
        let mut store = DropGrantStore::default();
        let t0 = Instant::now();
        store.grant_at("main", &files, t0);

        // 满容量时复签已存在的首个文件，不应淘汰其他有效授权
        store.grant_at("main", &[files[0].clone()], t0);
        let second = dunce::canonicalize(&files[1]).unwrap();
        assert!(store.consume_at("main", &second, t0).is_some());
    }

    #[test]
    fn repeated_drop_of_same_file_allows_one_read_per_drop() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.png");
        std::fs::write(&file, b"png").unwrap();
        let canonical = dunce::canonicalize(&file).unwrap();

        let mut store = DropGrantStore::default();
        let t0 = Instant::now();
        store.grant_at("main", &[file.clone()], t0);
        // 慢速前置文件处理期间同一图片被再次拖放，不应让先发起的那次读取被误拒
        store.grant_at("main", &[file], t0);

        assert!(store.consume_at("main", &canonical, t0).is_some());
        assert!(store.consume_at("main", &canonical, t0).is_some());
        assert!(store.consume_at("main", &canonical, t0).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn file_identity_differs_through_parent_junction_swap() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        let other_dir = dir.path().join("other");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let real_file = real_dir.join("sample.png");
        let other_file = other_dir.join("sample.png");
        std::fs::write(&real_file, b"real").unwrap();
        std::fs::write(&other_file, b"other").unwrap();

        let granted =
            grant_identity(&dunce::canonicalize(&real_file).unwrap()).expect("real file identity");

        // 父目录被 junction 指向另一目录后，打开的是同名但不同的文件，
        // 已打开句柄的身份必须与签发时不同（消费读取时据此拒绝）。
        let junction = dir.path().join("link");
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd");
        command
            .args([
                "/C",
                "mklink",
                "/J",
                junction.to_str().unwrap(),
                other_dir.to_str().unwrap(),
            ])
            .creation_flags(0x0800_0000); // CREATE_NO_WINDOW，避免无控制台测试机弹窗口
        let status = command.status().unwrap();
        assert!(status.success());
        let swapped = std::fs::File::open(junction.join("sample.png")).unwrap();
        assert_ne!(opened_identity(&swapped), Some(granted));

        let same = std::fs::File::open(&real_file).unwrap();
        assert_eq!(opened_identity(&same), Some(granted));
    }
}
