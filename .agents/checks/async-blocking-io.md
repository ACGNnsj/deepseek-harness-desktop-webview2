---
files:
  - "apps/desktop/src-tauri/src/**/*.rs"
  - "!apps/desktop/src-tauri/src/**/tests.rs"
  - "!apps/desktop/src-tauri/src/**/*_tests.rs"
  - "!apps/desktop/src-tauri/src/service/update/offline-tests/**"
---

# 异步上下文与 IPC 命令中不得直接执行阻塞操作

`docs/specs/rust.optimize.md` §5.2 规定：`async` 上下文中禁止直接执行阻塞 IO / 重计算。#191、#192、#196、#197、#199、#200 等一连串 PR 都在补这一条，新代码不应再引入同类问题；而迁移到阻塞线程池时又多次引出新缺陷（#180、#196），所以迁移写法本身也要检查。

## 违反条件

1. **`async fn` 或 `async` 块中直接调用阻塞操作**，包括但不限于：
   - `std::fs::*`（`read`、`read_to_string`、`write`、`remove_dir_all`、`copy`、`read_dir`、`metadata`、`create_dir_all` 等）、`File::open` 后的同步读写、`walkdir` 遍历；
   - 调用内部会做上述 IO 的同步辅助函数（如 `config::update_store_dat_setting`、`missing_plugin_ids`、`desktop::autostart::*`、哈希/解压/归档、遍历 `node_modules`）；
   - `std::process::Command::output()` / `status()` / `Child::wait()`、`std::thread::sleep`、`std::sync::Mutex` 长时间持锁做 IO、`reqwest::blocking`。
   仅返回 `PathBuf` 的纯路径拼接、内存中的轻量计算不算。
2. **同步 `#[tauri::command] fn` 内部做上述阻塞操作**。同步命令在主线程执行，阻塞会直接卡住窗口与 WebView。此类命令应改为 `async fn` 并把阻塞部分放入 `spawn_blocking`（#200 的 `get_launch_on_login` / `set_force_xwayland` 即为范例）。
3. **迁移到 `spawn_blocking` 后语义被破坏**：
   - **锁的生命周期**：调用方持有的 `OwnedMutexGuard`（如插件 `operation` / `process` 锁、`MutationGuard`）必须移入闭包，或使用 `MutationGuard::spawn_blocking`。若锁留在外层 future 中，等待方被取消或超时丢弃 future 时锁会先释放，而阻塞任务仍在写盘（#180 中 `prepare_internal_plugins_for_install` 的问题）。
   - **作用域**：被 `move` 进闭包的变量若在 `.await` 之后仍需使用，必须先 `clone` 或由闭包返回（#196 的复检曾因此编译失败）。
   - **`JoinError` 处理**：`.await` 得到的是 `Result<T, JoinError>`，必须按原有语义处理：原来带错误前缀返回的继续返回带前缀的错误（如 `PLUGIN_RECOVERY_READ: {e}`、`AUTOSTART_TASK: {e}`）；原来读取失败即视为"无需处理"的路径要保持相同的降级结果，不得用 `unwrap()` / `expect()` 让 panic 传播。
   - **并发组合**：多个分支中含有已启动的 `spawn_blocking` 或子进程时，不得用 `try_join!` 在一个分支出错时丢弃另一个分支；应 `join!` 等全部完成后再传播第一个错误（#180 中 `workflow::launch`）。

## 示例

错误：异步函数中直接删目录，锁留在外层：

```rust
pub async fn remove_version(app_handle: &AppHandle, id: &str) -> Result<(), String> {
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => return Ok(()),
        Err(e) => log::warn!("dsh core slot {tag} is locked ({e})"),
    }
}

let operation = acquire_operation_lock(services).await?;
let check = tauri::async_runtime::spawn_blocking(move || prepare(&profile)).await;
```

正确：放进阻塞线程池，区分 IO 错误与 `JoinError`，并把锁移入闭包：

```rust
let remove_dir = dir.clone();
match tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&remove_dir)).await {
    Ok(Ok(())) => return Ok(()),
    Ok(Err(e)) => log::warn!("dsh core slot {tag} is locked ({e}); stopping the service before retry"),
    Err(e) => log::warn!("dsh core slot {tag} removal task failed ({e}); stopping the service before retry"),
}

let (operation, check) = tauri::async_runtime::spawn_blocking(move || {
    let check = prepare(&profile)?;
    Ok::<_, String>((operation, check))
})
.await
.map_err(|e| format!("INTERNAL_PLUGIN_PREPARE_TASK_FAILED: {e}"))??;
```

## 不在本检查范围

- 同步上下文（非 `async`、非 `#[tauri::command]`）中的阻塞调用，例如已经运行在 `spawn_blocking` 闭包内部或 `std::thread::spawn` 线程中的代码。
- 启动 `setup` 阶段在 Tokio 运行时之外执行的一次性同步初始化。
- `vendor/` 与 `crates/` 下的独立 crate。
