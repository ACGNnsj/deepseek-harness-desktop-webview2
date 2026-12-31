//! 设置与外部资源的统一两阶段事务边界。
//!
//! 桌面端部分设置（如 CLI Link 开关、工具链接管模式、撤销集成）需要与文件系统/PATH
//! 等外部资源保持一致：先读取快照并仅暂存发生变化的字段（保留并发写入的其它字段），
//! 再应用外部资源；任一阶段失败时按「先回滚设置 diff、再恢复外部资源」的顺序回滚，
//! 全部成功后才广播 `setting_updated` 事件。

use super::setting::{
    emit_staged_setting, get_store_dat_setting, rollback_changed_setting_fields,
    stage_changed_setting_fields, Setting,
};
use crate::AppHandle;
use tauri::Runtime;

/// 事务回滚自身失败时的错误处理策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackErrorPolicy {
    /// 记录 `warn!` 日志并只向上返回主错误（普通设置保存与工具链切换）。
    LogOnly,
    /// 将回滚失败原因拼接到返回错误中（如完整撤销本机集成，调用方需感知残留状态）。
    AppendToError,
}

/// 供 [`commit_setting_transaction_with_store`] 注入的持久化与事件广播适配器。
pub trait SettingStore {
    fn read(&self) -> Setting;
    fn stage_diff(
        &self,
        old: &Setting,
        attempted: &Setting,
    ) -> Result<(Setting, serde_json::Value), String>;
    fn rollback_diff(&self, old: &Setting, attempted: &Setting) -> Result<Setting, String>;
    fn emit(&self, value: &serde_json::Value);
}

struct TauriSettingStore<'a, R: Runtime>(&'a AppHandle<R>);

impl<R: Runtime> SettingStore for TauriSettingStore<'_, R> {
    fn read(&self) -> Setting {
        get_store_dat_setting(self.0)
    }

    fn stage_diff(
        &self,
        old: &Setting,
        attempted: &Setting,
    ) -> Result<(Setting, serde_json::Value), String> {
        stage_changed_setting_fields(self.0, old, attempted)
    }

    fn rollback_diff(&self, old: &Setting, attempted: &Setting) -> Result<Setting, String> {
        rollback_changed_setting_fields(self.0, old, attempted)
    }

    fn emit(&self, value: &serde_json::Value) {
        emit_staged_setting(self.0, value);
    }
}

fn format_transaction_error(cause: String, rollback_errors: Vec<String>) -> String {
    if rollback_errors.is_empty() {
        cause
    } else {
        format!("{cause}; {}", rollback_errors.join("; "))
    }
}

/// 通过注入的 [`SettingStore`] 适配器执行两阶段设置事务。
///
/// 不变量：
/// 1. `stage_diff` 失败时尝试 `rollback_diff`，绝不调用 `apply_resources` 或 `emit`；
/// 2. `apply_resources` 失败时先执行 `rollback_diff` 再执行 `rollback_resources`，确保资源回滚
///    读取到恢复后的旧设置，且绝不调用 `emit`；
/// 3. 只有 `stage_diff` 与 `apply_resources` 均成功时才调用 `emit`。
pub fn commit_setting_transaction_with_store<S, T, M, A, Rb>(
    store: &S,
    policy: RollbackErrorPolicy,
    mutate: M,
    apply_resources: A,
    rollback_resources: Rb,
) -> Result<(Setting, T), String>
where
    S: SettingStore,
    M: FnOnce(&mut Setting),
    A: FnOnce(&Setting) -> Result<T, String>,
    Rb: FnOnce(&Setting) -> Result<(), String>,
{
    let old_setting = store.read();
    let mut attempted = old_setting.clone();
    mutate(&mut attempted);

    let (staged_setting, staged_value) = match store.stage_diff(&old_setting, &attempted) {
        Ok(staged) => staged,
        Err(error) => {
            let mut rollback_errors = Vec::new();
            if let Err(rollback_error) = store.rollback_diff(&old_setting, &attempted) {
                match policy {
                    RollbackErrorPolicy::LogOnly => {
                        log::warn!("restoring setting after save failure failed: {rollback_error}");
                    }
                    RollbackErrorPolicy::AppendToError => {
                        rollback_errors.push(format!("setting rollback failed: {rollback_error}"));
                    }
                }
            }
            return Err(format_transaction_error(error, rollback_errors));
        }
    };

    match apply_resources(&staged_setting) {
        Ok(output) => {
            store.emit(&staged_value);
            Ok((staged_setting, output))
        }
        Err(error) => {
            let mut rollback_errors = Vec::new();
            if let Err(rollback_error) = store.rollback_diff(&old_setting, &attempted) {
                match policy {
                    RollbackErrorPolicy::LogOnly => {
                        log::warn!(
                            "restoring setting after resource apply failure failed: {rollback_error}"
                        );
                    }
                    RollbackErrorPolicy::AppendToError => {
                        rollback_errors.push(format!("setting rollback failed: {rollback_error}"));
                    }
                }
            }
            if let Err(rollback_error) = rollback_resources(&old_setting) {
                match policy {
                    RollbackErrorPolicy::LogOnly => {
                        log::warn!(
                            "rolling back resources after apply failure failed: {rollback_error}"
                        );
                    }
                    RollbackErrorPolicy::AppendToError => {
                        rollback_errors
                            .push(format!("resource restore failed: {rollback_error}"));
                    }
                }
            }
            Err(format_transaction_error(error, rollback_errors))
        }
    }
}

/// 在 Tauri store 上执行两阶段设置事务。
pub fn commit_setting_transaction<R, T, M, A, Rb>(
    app_handle: &AppHandle<R>,
    policy: RollbackErrorPolicy,
    mutate: M,
    apply_resources: A,
    rollback_resources: Rb,
) -> Result<(Setting, T), String>
where
    R: Runtime,
    M: FnOnce(&mut Setting),
    A: FnOnce(&Setting) -> Result<T, String>,
    Rb: FnOnce(&Setting) -> Result<(), String>,
{
    let store = TauriSettingStore(app_handle);
    commit_setting_transaction_with_store(
        &store,
        policy,
        mutate,
        apply_resources,
        rollback_resources,
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::{commit_setting_transaction_with_store, RollbackErrorPolicy, SettingStore};
    use crate::config::setting::{
        apply_changed_value, normalize_setting, restore_changed_value, Setting,
    };

    struct MockSettingStore {
        current: RefCell<Setting>,
        events: RefCell<Vec<String>>,
        emitted: RefCell<Vec<serde_json::Value>>,
        stage_error: Option<String>,
        rollback_error: Option<String>,
        concurrent_write_before_stage: RefCell<Option<Box<dyn FnOnce(&mut Setting)>>>,
        concurrent_write_before_rollback: RefCell<Option<Box<dyn FnOnce(&mut Setting)>>>,
    }

    impl MockSettingStore {
        fn new(initial: Setting) -> Self {
            Self {
                current: RefCell::new(initial),
                events: RefCell::new(Vec::new()),
                emitted: RefCell::new(Vec::new()),
                stage_error: None,
                rollback_error: None,
                concurrent_write_before_stage: RefCell::new(None),
                concurrent_write_before_rollback: RefCell::new(None),
            }
        }

        fn snapshot(&self) -> Setting {
            self.current.borrow().clone()
        }
    }

    impl SettingStore for MockSettingStore {
        fn read(&self) -> Setting {
            self.events.borrow_mut().push("read".to_string());
            self.current.borrow().clone()
        }

        fn stage_diff(
            &self,
            old: &Setting,
            attempted: &Setting,
        ) -> Result<(Setting, serde_json::Value), String> {
            self.events.borrow_mut().push("stage".to_string());
            if let Some(concurrent) = self.concurrent_write_before_stage.borrow_mut().take() {
                concurrent(&mut self.current.borrow_mut());
            }
            if let Some(error) = &self.stage_error {
                return Err(error.clone());
            }
            let old_val = serde_json::to_value(old).unwrap();
            let attempted_val = serde_json::to_value(attempted).unwrap();
            let mut current = self.current.borrow_mut();
            let mut current_val = serde_json::to_value(&*current).unwrap();
            apply_changed_value(&mut current_val, &old_val, &attempted_val);
            let mut next: Setting = serde_json::from_value(current_val).unwrap();
            normalize_setting(&mut next);
            let next_val = serde_json::to_value(&next).unwrap();
            *current = next.clone();
            Ok((next, next_val))
        }

        fn rollback_diff(&self, old: &Setting, attempted: &Setting) -> Result<Setting, String> {
            self.events.borrow_mut().push("rollback_setting".to_string());
            if let Some(concurrent) = self.concurrent_write_before_rollback.borrow_mut().take() {
                concurrent(&mut self.current.borrow_mut());
            }
            if let Some(error) = &self.rollback_error {
                return Err(error.clone());
            }
            let old_val = serde_json::to_value(old).unwrap();
            let attempted_val = serde_json::to_value(attempted).unwrap();
            let mut current = self.current.borrow_mut();
            let mut current_val = serde_json::to_value(&*current).unwrap();
            restore_changed_value(&mut current_val, &old_val, &attempted_val);
            let mut restored: Setting = serde_json::from_value(current_val).unwrap();
            normalize_setting(&mut restored);
            *current = restored.clone();
            Ok(restored)
        }

        fn emit(&self, value: &serde_json::Value) {
            self.events.borrow_mut().push("emit".to_string());
            self.emitted.borrow_mut().push(value.clone());
        }
    }

    #[test]
    fn happy_path_stages_applies_emits_and_preserves_concurrent_fields() {
        let store = MockSettingStore::new(Setting::default());
        *store.concurrent_write_before_stage.borrow_mut() = Some(Box::new(|setting| {
            setting.active_profile = "work".to_string();
        }));

        let (committed, result) = commit_setting_transaction_with_store(
            &store,
            RollbackErrorPolicy::LogOnly,
            |setting| {
                setting.toolchain_mode = "always_bundled".to_string();
            },
            |staged| {
                store.events.borrow_mut().push("apply_resources".to_string());
                assert_eq!(staged.toolchain_mode, "always_bundled");
                assert_eq!(staged.active_profile, "work");
                Ok("applied")
            },
            |_| {
                store
                    .events
                    .borrow_mut()
                    .push("rollback_resources".to_string());
                Ok(())
            },
        )
        .expect("transaction should succeed");

        assert_eq!(result, "applied");
        assert_eq!(committed.toolchain_mode, "always_bundled");
        assert_eq!(committed.active_profile, "work");
        assert_eq!(
            *store.events.borrow(),
            vec!["read", "stage", "apply_resources", "emit"]
        );
        assert_eq!(store.emitted.borrow().len(), 1);
    }

    #[test]
    fn stage_failure_rolls_back_setting_and_skips_resources_and_emit() {
        let mut store = MockSettingStore::new(Setting::default());
        store.stage_error = Some("SETTING_SAVE_FAILED: disk full".to_string());

        let error = commit_setting_transaction_with_store(
            &store,
            RollbackErrorPolicy::LogOnly,
            |setting| {
                setting.cli_link_enabled = false;
            },
            |_| -> Result<(), String> {
                store.events.borrow_mut().push("apply_resources".to_string());
                Ok(())
            },
            |_| {
                store
                    .events
                    .borrow_mut()
                    .push("rollback_resources".to_string());
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(error, "SETTING_SAVE_FAILED: disk full");
        assert_eq!(*store.events.borrow(), vec!["read", "stage", "rollback_setting"]);
        assert!(store.emitted.borrow().is_empty());
    }

    #[test]
    fn resource_failure_rolls_back_setting_before_resources_and_keeps_concurrent_writes() {
        let store = MockSettingStore::new(Setting {
            cli_link_enabled: true,
            toolchain_mode: "auto".to_string(),
            ..Default::default()
        });
        *store.concurrent_write_before_rollback.borrow_mut() = Some(Box::new(|setting| {
            setting.active_profile = "concurrent-profile".to_string();
        }));

        let error = commit_setting_transaction_with_store(
            &store,
            RollbackErrorPolicy::LogOnly,
            |setting| {
                setting.cli_link_enabled = false;
                setting.toolchain_mode = "always_bundled".to_string();
            },
            |_| -> Result<(), String> {
                store.events.borrow_mut().push("apply_resources".to_string());
                Err("PATH_WRITE_FAILED".to_string())
            },
            |old| {
                store
                    .events
                    .borrow_mut()
                    .push("rollback_resources".to_string());
                // 资源回滚时，store 中本事务修改的字段必须已恢复为旧值，而并发字段保持不变。
                let current = store.snapshot();
                assert!(old.cli_link_enabled);
                assert!(current.cli_link_enabled);
                assert_eq!(current.toolchain_mode, "auto");
                assert_eq!(current.active_profile, "concurrent-profile");
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(error, "PATH_WRITE_FAILED");
        assert_eq!(
            *store.events.borrow(),
            vec![
                "read",
                "stage",
                "apply_resources",
                "rollback_setting",
                "rollback_resources"
            ]
        );
        assert!(store.emitted.borrow().is_empty());
    }

    #[test]
    fn rollback_error_policy_controls_whether_rollback_errors_are_appended() {
        let mut append_store = MockSettingStore::new(Setting::default());
        append_store.rollback_error = Some("store locked".to_string());
        let appended = commit_setting_transaction_with_store(
            &append_store,
            RollbackErrorPolicy::AppendToError,
            |setting| setting.cli_link_enabled = false,
            |_| -> Result<(), String> { Err("shim delete failed".to_string()) },
            |_| Err("path restore failed".to_string()),
        )
        .unwrap_err();
        assert_eq!(
            appended,
            "shim delete failed; setting rollback failed: store locked; resource restore failed: path restore failed"
        );

        let mut log_only_store = MockSettingStore::new(Setting::default());
        log_only_store.rollback_error = Some("store locked".to_string());
        let primary_only = commit_setting_transaction_with_store(
            &log_only_store,
            RollbackErrorPolicy::LogOnly,
            |setting| setting.cli_link_enabled = false,
            |_| -> Result<(), String> { Err("shim delete failed".to_string()) },
            |_| Err("path restore failed".to_string()),
        )
        .unwrap_err();
        assert_eq!(primary_only, "shim delete failed");
    }
}
