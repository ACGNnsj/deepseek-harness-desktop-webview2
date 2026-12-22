use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DROP_GRANT_TTL: Duration = Duration::from_secs(30);
const DROP_GRANT_MAX_ENTRIES: usize = 256;
const DROP_READ_LIMIT: u64 = 32 * 1024 * 1024;

/// 签发时的文件身份（Unix 的 `dev` + `ino`）。非 Unix 平台恒为 `None`，
/// Windows 改用打开重解析点并拒绝的方式防符号链接替换。
type GrantIdentity = (u64, u64);

#[cfg(unix)]
fn grant_identity(metadata: &std::fs::Metadata) -> Option<GrantIdentity> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn grant_identity(_metadata: &std::fs::Metadata) -> Option<GrantIdentity> {
    None
}

#[derive(Default)]
struct DropGrantStore {
    entries: HashMap<(String, PathBuf), (Instant, Option<GrantIdentity>)>,
}

impl DropGrantStore {
    fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|_, (expires_at, _)| *expires_at > now);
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
            let identity = std::fs::metadata(&canonical)
                .ok()
                .and_then(|metadata| grant_identity(&metadata));
            let key = (webview_label.to_string(), canonical);
            // 复签已有 key 只会覆盖不增长，不必为此淘汰其他有效授权
            if !self.entries.contains_key(&key) && self.entries.len() >= DROP_GRANT_MAX_ENTRIES {
                // 超过上限时淘汰最早过期的一条，避免无界增长
                if let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (exp, _))| *exp)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&oldest);
                }
            }
            self.entries.insert(key, (expires_at, identity));
        }
    }

    fn consume_at(
        &mut self,
        webview_label: &str,
        canonical: &Path,
        now: Instant,
    ) -> Option<Option<GrantIdentity>> {
        self.prune_expired(now);
        self.entries
            .remove(&(webview_label.to_string(), canonical.to_path_buf()))
            .map(|(_, identity)| identity)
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
        // Unix 则用已打开句柄的 dev/ino 与签发时身份比对，路径被换成其他文件即拒绝。
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&canonical)
                .map_err(|error| format!("DROP_BYTES_READ: {error}"))?
        };
        #[cfg(not(windows))]
        let file =
            std::fs::File::open(&canonical).map_err(|error| format!("DROP_BYTES_READ: {error}"))?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
        #[cfg(windows)]
        if metadata.file_type().is_symlink() {
            return Err("DROP_BYTES_UNAUTHORIZED".to_string());
        }
        #[cfg(unix)]
        if let Some((dev, ino)) = identity {
            use std::os::unix::fs::MetadataExt;
            if metadata.dev() != dev || metadata.ino() != ino {
                return Err("DROP_BYTES_UNAUTHORIZED".to_string());
            }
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
}
