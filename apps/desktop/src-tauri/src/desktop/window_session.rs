use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::Manager;

/// 统一管理每个窗口实例的运行时会话。
/// 锁序约束：`sessions` 表锁只用于查/插/删并克隆 `Arc<WindowSession>`，
/// 拿到句柄后立即释放表锁，绝不在持有 `sessions` 锁时去锁 `session.state` 或 `nav_gate`。
pub(crate) struct WindowRegistry {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<String, Arc<WindowSession>>>,
}

impl Default for WindowRegistry {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }
}

pub(crate) struct WindowSession {
    pub id: u64,
    #[allow(dead_code)]
    pub label: String,
    pub state: Mutex<WindowState>,
    /// 供后续 PR 2 迁入远端导航串行闸门；与 `state` 平级，避免跨 `.await` 持同步锁。
    #[allow(dead_code)]
    pub nav_gate: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
pub(crate) struct WindowState {
    pub intentional_close: bool,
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
}

impl WindowRegistry {
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub(crate) fn is_current(&self, label: &str, session_id: u64) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(label)
            .is_some_and(|session| session.id == session_id)
    }

    /// 窗口销毁的唯一状态摘除入口。
    pub(crate) fn destroy(&self, label: &str) -> Option<Arc<WindowSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(label)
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
    use std::sync::Arc;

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
}
