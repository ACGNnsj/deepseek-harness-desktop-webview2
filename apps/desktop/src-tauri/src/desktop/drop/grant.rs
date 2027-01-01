use super::identity::{GrantIdentity, grant_identity};
use crate::app_services::ensure_services;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) const DROP_GRANT_TTL: Duration = Duration::from_secs(30);
pub(super) const DROP_GRANT_MAX_ENTRIES: usize = 256;

/// 签发已移出事件线程异步执行（见 `handle_shell_webview_event`），消费请求可能
/// 先于签发落盘到达：在短时限内轮询等待签发出现；等锁同样计入时限（try_lock
/// 而非阻塞 lock），超时仍无授权按未授权拒绝。
/// 代价是无授权的探测请求最慢等满该时限才返回，本地回环 IPC 场景可接受。
const GRANT_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const GRANT_WAIT_POLL: Duration = Duration::from_millis(50);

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
    pub(super) fn grant_at(&mut self, webview_label: &str, paths: &[PathBuf], now: Instant) {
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

    pub(super) fn consume_at(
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

pub(super) fn drop_grants<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, crate::app_services::AppServices> {
    ensure_services(app)
}

/// 在系统级 `DragDropEvent::Drop` 触发时登记允许读取的拖放文件路径。
pub(crate) fn grant_dropped_paths<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    webview_label: &str,
    paths: &[PathBuf],
) {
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

fn try_consume_dropped_path<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    webview_label: &str,
    canonical: &Path,
) -> ConsumeAttempt {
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

pub(super) fn consume_dropped_path_waiting<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    webview_label: &str,
    canonical: &Path,
) -> Option<Option<GrantIdentity>> {
    consume_dropped_path_waiting_until(app, webview_label, canonical, GRANT_WAIT_TIMEOUT)
}

pub(super) fn consume_dropped_path_waiting_until<R: tauri::Runtime>(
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
