use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DROP_GRANT_TTL: Duration = Duration::from_secs(30);
const DROP_GRANT_MAX_ENTRIES: usize = 256;
const DROP_READ_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Default)]
struct DropGrantStore {
    entries: HashMap<(String, PathBuf), Instant>,
}

impl DropGrantStore {
    fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|_, expires_at| *expires_at > now);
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
            if self.entries.len() >= DROP_GRANT_MAX_ENTRIES {
                // 超过上限时淘汰最早过期的一条，避免无界增长
                if let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, exp)| **exp)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&oldest);
                }
            }
            self.entries
                .insert((webview_label.to_string(), canonical), expires_at);
        }
    }

    fn consume_at(&mut self, webview_label: &str, canonical: &Path, now: Instant) -> bool {
        self.prune_expired(now);
        self.entries
            .remove(&(webview_label.to_string(), canonical.to_path_buf()))
            .is_some()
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

fn consume_dropped_path(webview_label: &str, canonical: &Path) -> bool {
    let mut store = drop_grants()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.consume_at(webview_label, canonical, Instant::now())
}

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
    let label = webview.label().to_string();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let canonical =
            dunce::canonicalize(&path).map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
        if !consume_dropped_path(&label, &canonical) {
            return Err("DROP_BYTES_UNAUTHORIZED".to_string());
        }

        let file =
            std::fs::File::open(&canonical).map_err(|error| format!("DROP_BYTES_READ: {error}"))?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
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
        assert!(!store.consume_at("remote-1", &canonical, t0));
        // 正确 webview 仅能消费一次
        assert!(store.consume_at("main", &canonical, t0));
        assert!(!store.consume_at("main", &canonical, t0));

        // 过期后不可消费
        store.grant_at("main", &[file], t0);
        assert!(!store.consume_at(
            "main",
            &canonical,
            t0 + DROP_GRANT_TTL + Duration::from_secs(1)
        ));
    }
}
