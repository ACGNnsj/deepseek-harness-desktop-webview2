use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Manager, Url};

use crate::desktop::window::{
    BrowserGuestEntry, HarnessDocument, HarnessRestartSlot, HarnessViewParams, RemoteShellState,
};

/// 统一管理每个窗口实例的运行时会话。
/// 锁序约束：`sessions` 表锁只用于查/插/删并克隆 `Arc<WindowSession>`，
/// 拿到句柄后立即释放表锁，绝不在持有 `sessions` 锁时去锁 `session.state` 或 `nav_gate`。
pub(crate) struct WindowRegistry {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<String, Arc<WindowSession>>>,
    /// 正在被一键清理删除的 guest 数据目录（跨窗口进程级状态）：acquire 在此期间
    /// 不得为同目录登记 lease。锁序：reserved_dirs → sessions → session.state。
    browser_guest_reserved_dirs: Mutex<HashSet<PathBuf>>,
}

impl Default for WindowRegistry {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
            browser_guest_reserved_dirs: Mutex::new(HashSet::new()),
        }
    }
}

pub(crate) struct WindowSession {
    pub id: u64,
    #[allow(dead_code)]
    pub label: String,
    pub state: Mutex<WindowState>,
    /// 远端导航串行闸门；与 `state` 平级，避免跨 `.await` 持同步锁。
    pub nav_gate: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
pub(crate) struct WindowState {
    pub intentional_close: bool,
    /// 窗口已销毁（`destroy` 摘除后置位）：在途登记复核用，防止写入孤儿会话。
    pub destroyed: bool,
    pub bootstrap_url: Option<Url>,
    pub hosted_origin: Option<String>,
    pub remote_shell: Option<RemoteShellState>,
    pub remote_nav_seq: u64,
    pub restart: HarnessRestartSlot,
    pub harness_docs: HashMap<String, Arc<Mutex<HarnessDocument>>>,
    pub view_params: HashMap<String, HarnessViewParams>,
    pub browser_guests: HashMap<String, BrowserGuestEntry>,
}

pub(crate) struct NavigationTicket {
    pub session_id: u64,
    pub seq: u64,
    pub gate: Arc<tokio::sync::Mutex<()>>,
}

impl WindowSession {
    fn new(id: u64, label: String) -> Self {
        Self {
            id,
            label,
            state: Mutex::new(WindowState::default()),
            nav_gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub(crate) fn intentional_close(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .intentional_close
    }

    /// 窗口销毁收尾：先在 `session.state` 锁内清空文档/视图缓存与重启状态并取走文档，
    /// 释放锁后再逐个置 `closed`，避免嵌套锁。
    pub(crate) fn close_harness_documents(&self) {
        let docs: Vec<Arc<Mutex<HarnessDocument>>> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.destroyed = true;
            state.view_params.clear();
            state.restart.clear();
            state.harness_docs.drain().map(|(_, doc)| doc).collect()
        };
        for doc in docs {
            doc.lock()
                .unwrap_or_else(|error| error.into_inner())
                .closed = true;
        }
    }

    /// 取走并移除满足条件的 browser guest 条目（销毁窗口/释放宿主文档时统一复用）；
    /// 调用方在释放 `state` 锁后再关对应 webview。
    pub(crate) fn take_browser_guests(
        &self,
        matches: impl Fn(&BrowserGuestEntry) -> bool,
    ) -> Vec<BrowserGuestEntry> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let leases: Vec<String> = state
            .browser_guests
            .iter()
            .filter(|(_, entry)| matches(entry))
            .map(|(lease, _)| lease.clone())
            .collect();
        leases
            .into_iter()
            .filter_map(|lease| state.browser_guests.remove(&lease))
            .collect()
    }
}

impl WindowRegistry {
    pub(crate) fn get(&self, label: &str) -> Option<Arc<WindowSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(label)
            .cloned()
    }

    pub(crate) fn get_or_create(&self, label: &str) -> Arc<WindowSession> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = sessions.get(label) {
            return Arc::clone(existing);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let session = Arc::new(WindowSession::new(id, label.to_owned()));
        sessions.insert(label.to_owned(), Arc::clone(&session));
        session
    }

    /// 校验在途异步操作是否仍属于当前存活的同一窗口实例（防销毁后同 label 重建 ABA）。
    pub(crate) fn is_current(&self, label: &str, session_id: u64) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(label)
            .is_some_and(|session| session.id == session_id)
    }

    /// 登记某窗口的远端导航序号；已有更晚序号时返回 None。
    /// 严格遵守锁序：先取 `Arc<WindowSession>` 并释放 `sessions` 表锁，再锁 `session.state`。
    pub(crate) fn register_remote_navigation(
        &self,
        label: &str,
        seq: Option<u64>,
    ) -> Option<NavigationTicket> {
        let session = self.get_or_create(label);
        let mut state = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let ticket_seq = match seq {
            Some(seq) => {
                if seq < state.remote_nav_seq {
                    return None;
                }
                state.remote_nav_seq = seq;
                seq
            }
            None => {
                state.remote_nav_seq += 1;
                state.remote_nav_seq
            }
        };
        Some(NavigationTicket {
            session_id: session.id,
            seq: ticket_seq,
            gate: Arc::clone(&session.nav_gate),
        })
    }

    /// 票据仍是最新且属于同一窗口实例（`session.id` 防销毁重建同 label 复用票据号）。
    pub(crate) fn is_current_remote_navigation(
        &self,
        label: &str,
        ticket: &NavigationTicket,
    ) -> bool {
        let Some(session) = self.get(label) else {
            return false;
        };
        if session.id != ticket.session_id {
            return false;
        }
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remote_nav_seq
            == ticket.seq
    }

    /// 仅当 `label` 仍绑定 `session_id` 时写入远端壳层状态并清重启状态（单锁原子完成），
    /// 避免销毁重建同 label 被旧请求覆盖。
    pub(crate) fn set_remote_shell_if_current(
        &self,
        label: &str,
        session_id: u64,
        state: Option<RemoteShellState>,
    ) -> bool {
        let Some(session) = self.get(label) else {
            return false;
        };
        if session.id != session_id {
            return false;
        }
        let mut guard = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        guard.remote_shell = state;
        guard.restart.clear();
        true
    }

    fn sessions_snapshot(&self) -> Vec<Arc<WindowSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub(crate) fn is_browser_guest_dir_reserved(&self, dir: &Path) -> bool {
        self.browser_guest_reserved_dirs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(dir)
    }

    /// 登记 lease：持保留锁复查目录未被清理保留、且 `label` 仍绑定 `session_id` 后写入。
    pub(crate) fn register_browser_guest_lease(
        &self,
        label: &str,
        session_id: u64,
        lease: String,
        entry: BrowserGuestEntry,
    ) -> Result<(), &'static str> {
        let reserved = self
            .browser_guest_reserved_dirs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if reserved.contains(&entry.data_directory) {
            return Err(
                "BROWSER_GUEST_CLEANUP_IN_PROGRESS: guest cache is being cleaned up, please retry",
            );
        }
        let Some(session) = self.get(label) else {
            return Err("BROWSER_GUEST_WINDOW_DESTROYED");
        };
        if session.id != session_id {
            return Err("BROWSER_GUEST_WINDOW_DESTROYED");
        }
        let mut state = session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.destroyed {
            return Err("BROWSER_GUEST_WINDOW_DESTROYED");
        }
        state.browser_guests.insert(lease, entry);
        Ok(())
    }

    /// 为 guest 目录登记删除保留：已有 lease 或已被保留时返回 `false`。
    /// 持保留锁快照各会话并逐个查 lease，无冲突才插入，保证与登记路径严格互斥。
    pub(crate) fn try_reserve_browser_guest_dir(&self, dir: &Path) -> bool {
        let mut reserved = self
            .browser_guest_reserved_dirs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if reserved.contains(dir) {
            return false;
        }
        for session in self.sessions_snapshot() {
            let state = session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if state
                .browser_guests
                .values()
                .any(|entry| entry.data_directory == dir)
            {
                return false;
            }
        }
        reserved.insert(dir.to_path_buf());
        true
    }

    pub(crate) fn release_browser_guest_dir_reservation(&self, dir: &Path) {
        self.browser_guest_reserved_dirs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(dir);
    }

    /// 全部活跃 lease 的数据目录 + 清理保留中的目录。
    pub(crate) fn live_browser_guest_dirs(&self) -> HashSet<PathBuf> {
        let reserved = self
            .browser_guest_reserved_dirs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut dirs: HashSet<PathBuf> = reserved.iter().cloned().collect();
        for session in self.sessions_snapshot() {
            let state = session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            dirs.extend(
                state
                    .browser_guests
                    .values()
                    .map(|entry| entry.data_directory.clone()),
            );
        }
        dirs
    }

    /// 是否有活跃 lease 正在使用该数据目录（只看 lease，不看清理保留）。
    pub(crate) fn has_live_browser_guest_dir(&self, dir: &Path) -> bool {
        self.sessions_snapshot().iter().any(|session| {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .browser_guests
                .values()
                .any(|entry| entry.data_directory == dir)
        })
    }

    /// 界面缩放变更后使全部 guest 的 bounds 缓存失效（先快照句柄并释放表锁，再逐个清）。
    pub(crate) fn clear_browser_guest_bounds_cache(&self) {
        for session in self.sessions_snapshot() {
            let mut state = session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            for entry in state.browser_guests.values_mut() {
                entry.last_bounds = None;
            }
        }
    }

    /// 窗口销毁的唯一状态摘除入口。摘除后在会话锁内标记销毁，在途登记复核以此拒绝写入。
    pub(crate) fn destroy(&self, label: &str) -> Option<Arc<WindowSession>> {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(label);
        if let Some(session) = &removed {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .destroyed = true;
        }
        removed
    }

    /// 事件循环清空后清除未被消费的关闭标记（先快照句柄并释放表锁，再逐个清标记）。
    pub(crate) fn clear_intentional_closes(&self) {
        let snapshot: Vec<Arc<WindowSession>> = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect();
        for session in snapshot {
            session
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .intentional_close = false;
        }
    }
}

/// 复用已注册的 `WindowRegistry`；仅 `mock_builder()` 单测等未注册场景惰性创建。
pub(crate) fn ensure_registry<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, WindowRegistry> {
    if app.try_state::<WindowRegistry>().is_none() {
        app.manage(WindowRegistry::default());
    }
    app.state::<WindowRegistry>()
}

pub(crate) fn mark_intentional_close<R: tauri::Runtime>(app: &crate::AppHandle<R>, label: &str) {
    if let Some(registry) = app.try_state::<WindowRegistry>() {
        let session = registry.get_or_create(label);
        session
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .intentional_close = true;
    }
}

pub(crate) fn clear_intentional_closes<R: tauri::Runtime>(app: &crate::AppHandle<R>) {
    if let Some(registry) = app.try_state::<WindowRegistry>() {
        registry.clear_intentional_closes();
    }
}

pub(crate) fn destroy_session<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    label: &str,
) -> Option<Arc<WindowSession>> {
    app.try_state::<WindowRegistry>()
        .and_then(|registry| registry.destroy(label))
}

#[cfg(test)]
mod tests {
    use super::WindowRegistry;
    use crate::desktop::window::{BrowserGuestEntry, HarnessDocument, RemoteShellState};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use tauri::Url;

    #[test]
    fn destroy_invalidates_old_session_id_even_when_label_is_reused() {
        let registry = WindowRegistry::default();
        let first = registry.get_or_create("remote-1");
        let same = registry.get_or_create("remote-1");
        assert!(Arc::ptr_eq(&first, &same));
        assert!(registry.is_current("remote-1", first.id));

        let removed = registry.destroy("remote-1").expect("session should exist");
        assert_eq!(removed.id, first.id);
        assert!(!registry.is_current("remote-1", first.id));

        let recreated = registry.get_or_create("remote-1");
        assert_ne!(recreated.id, first.id);
        assert!(!registry.is_current("remote-1", first.id));
        assert!(registry.is_current("remote-1", recreated.id));
    }

    #[test]
    fn intentional_close_survives_until_destroy_or_loop_clear() {
        let registry = WindowRegistry::default();
        let s1 = registry.get_or_create("extra-1");
        let s2 = registry.get_or_create("extra-2");
        s1.state.lock().unwrap().intentional_close = true;
        s2.state.lock().unwrap().intentional_close = true;

        let destroyed = registry.destroy("extra-1").unwrap();
        assert!(destroyed.intentional_close());

        // MainEventsCleared 兜底清掉未触发 Destroyed 的标记，且不删除会话本身。
        registry.clear_intentional_closes();
        assert!(!s2.intentional_close());
        assert!(registry.is_current("extra-2", s2.id));
    }

    #[test]
    fn navigation_tickets_keep_only_latest_seq_per_window() {
        let registry = WindowRegistry::default();
        let first = registry
            .register_remote_navigation("main", Some(1))
            .expect("first ticket");
        assert_eq!(first.seq, 1);
        let second = registry
            .register_remote_navigation("main", Some(3))
            .expect("second ticket");
        assert_eq!(second.seq, 3);
        assert_eq!(second.session_id, first.session_id);
        assert!(Arc::ptr_eq(&first.gate, &second.gate));
        // 比已登记最新序号旧：直接过期，不进入导航。
        assert!(
            registry
                .register_remote_navigation("main", Some(2))
                .is_none()
        );
        assert!(registry.is_current_remote_navigation("main", &second));
        assert!(!registry.is_current_remote_navigation("main", &first));
        // 不同窗口的序号与闸门各自独立。
        let fourth = registry
            .register_remote_navigation("main", Some(4))
            .expect("fourth ticket");
        let other = registry
            .register_remote_navigation("remote-1", Some(2))
            .expect("other ticket");
        assert_eq!(other.seq, 2);
        assert!(!Arc::ptr_eq(&second.gate, &other.gate));
        assert!(Arc::ptr_eq(&second.gate, &fourth.gate));
        assert!(registry.is_current_remote_navigation("main", &fourth));
        assert!(registry.is_current_remote_navigation("remote-1", &other));
        // 同号票据来自其它窗口实例时也不放行。
        let other_four = registry
            .register_remote_navigation("remote-1", Some(4))
            .expect("other fourth ticket");
        assert_eq!(other_four.seq, fourth.seq);
        assert_ne!(other_four.session_id, fourth.session_id);
        assert!(!registry.is_current_remote_navigation("main", &other_four));
        assert!(registry.is_current_remote_navigation("remote-1", &other_four));
        let fifth = registry
            .register_remote_navigation("main", Some(5))
            .expect("fifth ticket");
        assert!(Arc::ptr_eq(&second.gate, &fifth.gate));
        assert!(registry.is_current_remote_navigation("main", &fifth));
        // 不带序号的旧调用方按此刻最新处理，后续更大的真实序号仍可覆盖。
        let legacy = registry
            .register_remote_navigation("main", None)
            .expect("legacy ticket");
        assert_eq!(legacy.seq, 6);
        assert!(Arc::ptr_eq(&second.gate, &legacy.gate));
        assert!(registry.is_current_remote_navigation("main", &legacy));
        let seventh = registry
            .register_remote_navigation("main", Some(7))
            .expect("seventh ticket");
        assert_eq!(seventh.seq, 7);
        assert!(
            registry
                .register_remote_navigation("main", Some(6))
                .is_none()
        );
        assert!(!registry.is_current_remote_navigation("main", &legacy));
        assert!(registry.is_current_remote_navigation("main", &seventh));
    }

    #[test]
    fn destroying_window_drops_its_navigation_entry_and_invalidates_inflight_tickets() {
        let registry = WindowRegistry::default();
        let ticket = registry
            .register_remote_navigation("remote-1", Some(10))
            .expect("remote-1 ticket");
        let other = registry
            .register_remote_navigation("remote-2", Some(1))
            .expect("remote-2 ticket");
        // 同一窗口实例内登记了更新请求：旧票据不再最新，但闸门身份不变。
        let newer = registry
            .register_remote_navigation("remote-1", Some(11))
            .expect("newer remote-1 ticket");
        assert_eq!(newer.session_id, ticket.session_id);
        assert!(Arc::ptr_eq(&ticket.gate, &newer.gate));
        assert!(!registry.is_current_remote_navigation("remote-1", &ticket));
        assert!(registry.is_current_remote_navigation("remote-1", &newer));
        assert!(registry.is_current("remote-1", ticket.session_id));
        let removed = registry.destroy("remote-1").expect("session should exist");
        assert_eq!(removed.id, ticket.session_id);
        // 已销毁窗口的在途请求不再是最新，也不再属于任何窗口实例。
        assert!(!registry.is_current("remote-1", ticket.session_id));
        assert!(!registry.is_current_remote_navigation("remote-1", &newer));
        // 其它窗口的条目不受影响。
        assert!(registry.is_current_remote_navigation("remote-2", &other));
        // 同 label 重新创建（新窗口实例）从空条目开始，拿到新的闸门。
        let fresh = registry
            .register_remote_navigation("remote-1", Some(1))
            .expect("fresh remote-1 ticket");
        assert_eq!(fresh.seq, 1);
        assert_ne!(fresh.session_id, ticket.session_id);
        assert!(!Arc::ptr_eq(&ticket.gate, &fresh.gate));
        assert!(!registry.is_current_remote_navigation("remote-1", &newer));
        assert!(registry.is_current_remote_navigation("remote-1", &fresh));
    }

    #[test]
    fn legacy_seq_old_request_is_stale_after_window_recreation_with_same_ticket_number() {
        let registry = WindowRegistry::default();
        let old = registry
            .register_remote_navigation("main", None)
            .expect("old ticket");
        assert_eq!(old.seq, 1);
        registry.destroy("main").expect("session should exist");
        let new = registry
            .register_remote_navigation("main", None)
            .expect("new ticket");
        // 无序号调用在新实例上复用票据号 1；仅比数值会误放行旧请求。
        assert_eq!(new.seq, old.seq);
        assert_ne!(new.session_id, old.session_id);
        assert!(!Arc::ptr_eq(&old.gate, &new.gate));
        assert!(!registry.is_current_remote_navigation("main", &old));
        assert!(registry.is_current_remote_navigation("main", &new));
    }

    #[test]
    fn close_harness_documents_closes_only_the_destroyed_window_docs() {
        let registry = WindowRegistry::default();
        let main = registry.get_or_create("main");
        let other = registry.get_or_create("other");
        let main_doc = Arc::new(Mutex::new(HarnessDocument::new(
            "harness-1".into(),
            "main".into(),
        )));
        let other_doc = Arc::new(Mutex::new(HarnessDocument::new(
            "harness-2".into(),
            "other".into(),
        )));
        {
            let mut state = main.state.lock().unwrap();
            state
                .harness_docs
                .insert("harness-1".into(), Arc::clone(&main_doc));
            state
                .view_params
                .insert("harness-1".into(), (1., 2., 3., 4., true, 1.));
            state.restart.begin(
                "profile-a".into(),
                Url::parse("http://127.0.0.1:3080/").unwrap(),
            );
        }
        {
            let mut state = other.state.lock().unwrap();
            state
                .harness_docs
                .insert("harness-2".into(), Arc::clone(&other_doc));
            state
                .view_params
                .insert("harness-2".into(), (5., 6., 7., 8., false, 1.));
        }
        let removed = registry.destroy("main").expect("session should exist");
        removed.close_harness_documents();
        assert!(main_doc.lock().unwrap().closed);
        {
            let mut state = main.state.lock().unwrap();
            assert!(state.harness_docs.is_empty());
            assert!(state.view_params.is_empty());
            assert!(state.restart.get("profile-a").is_none());
        }
        assert!(!other_doc.lock().unwrap().closed);
        let other_state = other.state.lock().unwrap();
        assert_eq!(other_state.harness_docs.len(), 1);
        assert_eq!(other_state.view_params.len(), 1);
    }

    #[test]
    fn set_remote_shell_if_current_clears_restart_and_rejects_stale_session() {
        let registry = WindowRegistry::default();
        let session = registry.get_or_create("main");
        let url = Url::parse("http://127.0.0.1:3080/").unwrap();
        session
            .state
            .lock()
            .unwrap()
            .restart
            .begin("profile-a".into(), url.clone());
        assert!(registry.set_remote_shell_if_current(
            "main",
            session.id,
            Some(RemoteShellState {
                machine_id: "m1".into(),
                trusted_origin: "http://127.0.0.1:4100".into(),
            }),
        ));
        {
            let mut state = session.state.lock().unwrap();
            assert!(state.restart.get("profile-a").is_none());
            assert_eq!(
                state.remote_shell.as_ref().unwrap().machine_id,
                "m1"
            );
        }
        registry.destroy("main").expect("session should exist");
        let replacement = registry.get_or_create("main");
        replacement
            .state
            .lock()
            .unwrap()
            .restart
            .begin("profile-a".into(), url);
        assert!(!registry.set_remote_shell_if_current("main", session.id, None));
        let mut state = replacement.state.lock().unwrap();
        assert!(state.restart.get("profile-a").is_some());
        assert!(state.remote_shell.is_none());
    }

    fn guest_entry(lease: &str, dir: &Path) -> BrowserGuestEntry {
        BrowserGuestEntry::new("harness-1".into(), lease.into(), dir.to_path_buf())
    }

    #[test]
    fn reserve_dir_rejects_live_lease_dirs_and_blocks_registration() {
        let registry = WindowRegistry::default();
        let session = registry.get_or_create("main");
        let dir = PathBuf::from("dsh-browser-test");
        session
            .state
            .lock()
            .unwrap()
            .browser_guests
            .insert("lease-1".into(), guest_entry("lease-1", &dir));
        assert!(!registry.try_reserve_browser_guest_dir(&dir));

        registry.destroy("main").expect("session should exist");
        assert!(registry.try_reserve_browser_guest_dir(&dir));
        assert!(registry.is_browser_guest_dir_reserved(&dir));
        assert_eq!(registry.live_browser_guest_dirs(), HashSet::from([dir.clone()]));

        let recreated = registry.get_or_create("main");
        assert!(registry
            .register_browser_guest_lease(
                "main",
                recreated.id,
                "lease-2".into(),
                guest_entry("lease-2", &dir),
            )
            .is_err());
        registry.release_browser_guest_dir_reservation(&dir);
        assert!(registry
            .register_browser_guest_lease(
                "main",
                recreated.id,
                "lease-2".into(),
                guest_entry("lease-2", &dir),
            )
            .is_ok());
    }

    #[test]
    fn register_lease_rejects_destroyed_or_recreated_session() {
        let registry = WindowRegistry::default();
        let session = registry.get_or_create("main");
        let old_id = session.id;
        let dir = PathBuf::from("dsh-browser-test");
        registry.destroy("main").expect("session should exist");
        assert!(registry
            .register_browser_guest_lease(
                "main",
                old_id,
                "lease-1".into(),
                guest_entry("lease-1", &dir),
            )
            .is_err());

        let replacement = registry.get_or_create("main");
        assert_ne!(replacement.id, old_id);
        assert!(registry
            .register_browser_guest_lease(
                "main",
                old_id,
                "lease-1".into(),
                guest_entry("lease-1", &dir),
            )
            .is_err());
        assert!(replacement.state.lock().unwrap().browser_guests.is_empty());
        assert!(registry
            .register_browser_guest_lease(
                "main",
                replacement.id,
                "lease-1".into(),
                guest_entry("lease-1", &dir),
            )
            .is_ok());

        // 会话已标记销毁（close_harness_documents）后，即使 Arc 仍可达也拒绝登记。
        replacement.close_harness_documents();
        assert!(registry
            .register_browser_guest_lease(
                "main",
                replacement.id,
                "lease-2".into(),
                guest_entry("lease-2", &dir),
            )
            .is_err());
    }
}
