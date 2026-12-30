use super::error::IpcError;
use crate::app_services::{ensure_services};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::Manager;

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

#[derive(Default)]
pub(crate) struct DropGrantStore {
    // 值：(过期时间, 文件身份, 剩余可消费次数)。默认 1 次；同一文件被重复拖放时累加，
    // 避免先发起的拖放 announce 在处理完慢速前置文件后因授权被第二次拖放覆盖而误拒。
    entries: HashMap<(String, PathBuf), (Instant, Option<GrantIdentity>, u32)>,
}

/// 锁外准备签发：逐文件 canonicalize、确认是真实文件、捕获文件身份。
/// 这部分做真实文件系统 I/O（慢速共享/云占位符上耗时不可控），必须放在
/// 全局锁外，否则签发期间占满锁，消费轮询拿不到授权会被误判未授权。
fn prepare_grants(paths: &[PathBuf]) -> Vec<(PathBuf, Option<GrantIdentity>)> {
    let mut prepared = Vec::with_capacity(paths.len());
    for path in paths {
        // 只为真实存在的非目录文件签发读取许可
        let Ok(canonical) = dunce::canonicalize(path) else {
            continue;
        };
        if !canonical.is_file() {
            continue;
        }
        let identity = grant_identity(&canonical);
        // Unix/Windows 上取不到文件身份就不签发（无法绑定到具体文件），
        // 并记录原因，避免后续读取失败时只剩笼统的未授权错误而无法诊断。
        #[cfg(any(unix, windows))]
        if identity.is_none() {
            log::warn!(
                "[drop] grant skipped: cannot obtain file identity for {}",
                canonical.display()
            );
            continue;
        }
        prepared.push((canonical, identity));
    }
    prepared
}

impl DropGrantStore {
    fn prune_expired(&mut self, now: Instant) {
        self.entries
            .retain(|_, (expires_at, _, _)| *expires_at > now);
    }

    #[cfg(test)]
    fn grant_at(&mut self, webview_label: &str, paths: &[PathBuf], now: Instant) {
        let prepared = prepare_grants(paths);
        self.insert_grants(webview_label, prepared, now);
    }

    fn insert_grants(
        &mut self,
        webview_label: &str,
        prepared: Vec<(PathBuf, Option<GrantIdentity>)>,
        now: Instant,
    ) {
        self.prune_expired(now);
        let expires_at = now + DROP_GRANT_TTL;
        for (canonical, identity) in prepared {
            let key = (webview_label.to_string(), canonical);
            // 复签已有 key 只会覆盖不增长，不必为此淘汰其他有效授权；改为累加消费次数
            // 并刷新过期时间与文件身份，让每次拖放的 announce 都能各读取一次。
            if let Some(existing) = self.entries.get_mut(&key) {
                existing.0 = expires_at;
                // 已有身份时不被新一次（可能取不到的）身份覆盖；消费次数封顶 8，
                // 避免重复拖放无限叠加读取次数削弱单次授权语义。
                if identity.is_some() {
                    existing.1 = identity;
                }
                existing.2 = (existing.2 + 1).min(8);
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
                    None => {
                        log::warn!(
                            "[drop] grant skipped: store full ({} entries) for {}",
                            self.entries.len(),
                            key.1.display()
                        );
                        continue;
                    }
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

fn drop_grants<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, crate::app_services::AppServices> {
    ensure_services(app)
}

/// 在系统级 `DragDropEvent::Drop` 触发时登记允许读取的拖放文件路径。
pub(crate) fn grant_dropped_paths<R: tauri::Runtime>(app: &crate::AppHandle<R>,
    webview_label: &str, paths: &[PathBuf]) {
    // 先在锁外完成 canonicalize/open 等文件 I/O，再短暂持锁插入；
    // 锁内不做 I/O，消费轮询不会被慢速签发饿死误判未授权。
    let prepared = prepare_grants(paths);
    let services = drop_grants(app);
    let mut store = services
        .desktop
        .drop_grants
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.insert_grants(webview_label, prepared, Instant::now());
}

/// 一次消费尝试的结果：已消费（含身份） / 尚无授权 / 授权锁被占用。
/// 锁被占用与尚无授权都计入等待期限：期限内继续轮询等锁与签发；期限到
/// 仍未消费则放弃本次请求，授权条目保留原样不被动，后续合法读取在
/// TTL 内仍可消费。
enum ConsumeAttempt {
    Consumed(Option<GrantIdentity>),
    NotGranted,
    Locked,
}

fn try_consume_dropped_path<R: tauri::Runtime>(app: &crate::AppHandle<R>, webview_label: &str,
    canonical: &Path) -> ConsumeAttempt {
    let services = drop_grants(app);
    let mut store = match services.desktop.drop_grants.try_lock() {
        Ok(store) => store,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return ConsumeAttempt::Locked,
    };
    match store.consume_at(webview_label, canonical, Instant::now()) {
        Some(identity) => ConsumeAttempt::Consumed(identity),
        None => ConsumeAttempt::NotGranted,
    }
}

/// 签发已移出事件线程异步执行（见 `handle_shell_webview_event`），消费请求可能
/// 先于签发落盘到达：在短时限内轮询等待签发出现；等锁同样计入时限（try_lock
/// 而非阻塞 lock），超时仍无授权按未授权拒绝。
/// 代价是无授权的探测请求最慢等满该时限才返回，本地回环 IPC 场景可接受。
const GRANT_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const GRANT_WAIT_POLL: Duration = Duration::from_millis(50);

fn consume_dropped_path_waiting<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    webview_label: &str,
    canonical: &Path,
) -> Option<Option<GrantIdentity>> {
    consume_dropped_path_waiting_until(app, webview_label, canonical, GRANT_WAIT_TIMEOUT)
}

fn consume_dropped_path_waiting_until<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    webview_label: &str,
    canonical: &Path,
    timeout: Duration,
) -> Option<Option<GrantIdentity>> {
    let deadline = Instant::now() + timeout;
    loop {
        match try_consume_dropped_path(app, webview_label, canonical) {
            ConsumeAttempt::Consumed(identity) => return Some(identity),
            ConsumeAttempt::NotGranted | ConsumeAttempt::Locked => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(GRANT_WAIT_POLL);
    }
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

/// OneDrive Files On-Demand 云端占位符的回收属性：文件内容不在本地，
/// 读时由系统水合。普通文件/符号链接不带这两个属性，可与重解析点区分。
#[cfg(windows)]
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

#[cfg(windows)]
fn is_cloud_recall_attributes(attributes: u32) -> bool {
    attributes & (FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(windows)]
fn has_cloud_recall_attributes(file: &std::fs::File) -> bool {
    use std::os::windows::fs::MetadataExt;
    file.metadata()
        .is_ok_and(|metadata| is_cloud_recall_attributes(metadata.file_attributes()))
}

#[tauri::command]
#[specta::specta]
pub async fn show_drop_error(window: crate::Window, message: String) -> Result<(), IpcError> {
    if message.is_empty() || message.len() > 4096 {
        return Err("DROP_ERROR_INVALID_MESSAGE".into());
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

/// 对已消费授权的规范化路径执行受控读取：打开后基于同一句柄校验类型、
/// 文件身份与大小，再限长读取。抽出为独立函数以便测试「授权后路径被替换」场景。
fn read_granted_file(canonical: &Path, identity: Option<GrantIdentity>) -> Result<Vec<u8>, String> {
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

#[tauri::command]
pub async fn read_dropped_file_bytes(
    webview: crate::Webview,
    path: String,
) -> Result<tauri::ipc::Response, String> {
    if !is_loopback_webview(&webview) {
        return Err("DROP_BYTES_UNAUTHORIZED".to_string());
    }
    let label = webview.label().to_string();
    let app = webview.app_handle().clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let canonical =
            dunce::canonicalize(&path).map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
        let Some(identity) = consume_dropped_path_waiting(&app, &label, &canonical) else {
            return Err("DROP_BYTES_UNAUTHORIZED".to_string());
        };

        read_granted_file(&canonical, identity)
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

    #[cfg(windows)]
    #[test]
    fn read_rejects_file_swapped_via_parent_junction_after_grant() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        let other_dir = dir.path().join("other");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let real_file = real_dir.join("sample.png");
        std::fs::write(&real_file, b"real").unwrap();
        std::fs::write(other_dir.join("sample.png"), b"other").unwrap();

        let mut store = DropGrantStore::default();
        let t0 = Instant::now();
        store.grant_at("main", &[real_file.clone()], t0);
        let canonical = dunce::canonicalize(&real_file).unwrap();
        let identity = store
            .consume_at("main", &canonical, t0)
            .expect("grant issued");

        // 授权消费后、打开文件前，把父目录整个换成指向 other/ 的 junction：
        // 按原规范化路径打开得到的是同名他文件，必须在读取内容前被拒绝。
        let hidden_dir = dir.path().join("real-hidden");
        std::fs::rename(&real_dir, &hidden_dir).unwrap();
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd");
        command
            .args([
                "/C",
                "mklink",
                "/J",
                real_dir.to_str().unwrap(),
                other_dir.to_str().unwrap(),
            ])
            .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        assert!(command.status().unwrap().success());

        assert_eq!(
            read_granted_file(&canonical, identity),
            Err("DROP_BYTES_UNAUTHORIZED".to_string())
        );
        // 移除 junction 本身（不跟随到目标），便于临时目录清理
        let _ = std::fs::remove_dir(&real_dir);
    }

    #[cfg(unix)]
    #[test]
    fn read_rejects_file_swapped_via_parent_symlink_after_grant() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        let other_dir = dir.path().join("other");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let real_file = real_dir.join("sample.png");
        std::fs::write(&real_file, b"real").unwrap();
        std::fs::write(other_dir.join("sample.png"), b"other").unwrap();

        let mut store = DropGrantStore::default();
        let t0 = Instant::now();
        store.grant_at("main", &[real_file.clone()], t0);
        let canonical = dunce::canonicalize(&real_file).unwrap();
        let identity = store
            .consume_at("main", &canonical, t0)
            .expect("grant issued");

        let hidden_dir = dir.path().join("real-hidden");
        std::fs::rename(&real_dir, &hidden_dir).unwrap();
        std::os::unix::fs::symlink(&other_dir, &real_dir).unwrap();

        assert_eq!(
            read_granted_file(&canonical, identity),
            Err("DROP_BYTES_UNAUTHORIZED".to_string())
        );
        let _ = std::fs::remove_file(&real_dir);
    }

    #[cfg(windows)]
    #[test]
    fn cloud_recall_attributes_detect_onedrive_placeholders() {
        const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        assert!(is_cloud_recall_attributes(FILE_ATTRIBUTE_RECALL_ON_OPEN));
        assert!(is_cloud_recall_attributes(
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        ));
        assert!(is_cloud_recall_attributes(
            FILE_ATTRIBUTE_ARCHIVE
                | FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        ));
        assert!(!is_cloud_recall_attributes(FILE_ATTRIBUTE_ARCHIVE));
        // 普通符号链接只有重解析点属性，不得被当成云占位符走普通打开。
        assert!(!is_cloud_recall_attributes(FILE_ATTRIBUTE_REPARSE_POINT));
    }

    #[test]
    fn consume_waits_for_async_grant_to_land() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("async.png");
        std::fs::write(&file, b"png").unwrap();
        let canonical = dunce::canonicalize(&file).unwrap();
        let late_file = file.clone();
        let granter_app = tauri::test::mock_app().handle().clone();
        let app = granter_app.clone();
        let granter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            grant_dropped_paths(&granter_app, "test-async-grant", &[late_file]);
        });
        let consumed = consume_dropped_path_waiting(&app, "test-async-grant", &canonical);
        granter.join().unwrap();
        assert!(consumed.is_some());
    }

    #[test]
    fn consume_timeout_while_locked_preserves_grant() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("locked.png");
        std::fs::write(&file, b"png").unwrap();
        let canonical = dunce::canonicalize(&file).unwrap();
        let app = tauri::test::mock_app().handle().clone();
        grant_dropped_paths(&app, "test-locked-grant", &[file]);

        // 占用全局锁模拟临界区被占用：等待期限内消费不了，超时放弃本次
        // 请求，但授权条目本身不被消费掉，解锁后仍可正常读取。
        let services = drop_grants(&app);
        let _guard = services.desktop.drop_grants.lock().unwrap();
        let label = "test-locked-grant".to_string();
        let waited_canonical = canonical.clone();
        let app_handle = app.clone();
        let blocked = std::thread::spawn(move || {
            consume_dropped_path_waiting_until(
                &app_handle,
                &label,
                &waited_canonical,
                Duration::from_millis(300),
            )
        });
        assert!(blocked.join().unwrap().is_none());
        drop(_guard);

        let consumed = consume_dropped_path_waiting(&app, "test-locked-grant", &canonical);
        assert!(consumed.is_some());
    }
}
