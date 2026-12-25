use crate::AppHandle;

use super::instances::ProfileCtx;

#[derive(Debug, Clone, serde::Serialize, PartialEq, specta::Type)]
pub enum Status {
    Initial,
    Installing,
    Starting,
    Running,
    Stopped,
}

pub fn set_status(ctx: &ProfileCtx, status: Status) {
    *ctx.instance()
        .status
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = status;
}

pub fn emit_status<R: tauri::Runtime>(ctx: &ProfileCtx, app_handle: &AppHandle<R>) {
    ctx.emit_event(app_handle, crate::bridge::events::DshStatusUpdated(get_status(ctx)));
}

pub fn get_status(ctx: &ProfileCtx) -> Status {
    ctx.instance()
        .status
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 仅当当前状态满足 `predicate` 时原子替换为 `next`，返回是否真的发生变更。
///
/// 后台巡检等「读状态 → await → 写状态」路径不能在 await 前缓存状态快照：
/// 期间安装/停服流程可能已改写状态。用本函数把比较与写入合并进同一持锁区间，
/// 过期判断就不会覆盖新状态。
pub fn transition_if<F>(ctx: &ProfileCtx, predicate: F, next: Status) -> bool
where
    F: FnOnce(&Status) -> bool,
{
    replace_if(&ctx.instance().status, predicate, next)
}

fn replace_if<F>(slot: &std::sync::Mutex<Status>, predicate: F, next: Status) -> bool
where
    F: FnOnce(&Status) -> bool,
{
    let mut guard = slot.lock().unwrap_or_else(|error| error.into_inner());
    if !predicate(&guard) {
        return false;
    }
    *guard = next;
    true
}

#[cfg(test)]
mod tests {
    use super::{Status, replace_if};
    use std::sync::Mutex;

    #[test]
    fn replace_if_is_atomic_compare_and_swap() {
        let slot = Mutex::new(Status::Installing);
        assert!(!replace_if(
            &slot,
            |current| *current != Status::Installing,
            Status::Running
        ));
        assert_eq!(*slot.lock().unwrap(), Status::Installing);
        assert!(replace_if(
            &slot,
            |current| *current == Status::Installing,
            Status::Stopped
        ));
        assert_eq!(*slot.lock().unwrap(), Status::Stopped);
    }
}
