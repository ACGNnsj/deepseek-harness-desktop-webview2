use crate::app_services::{ensure_services};
pub type AppHandle<R = tauri::Wry> = tauri::AppHandle<R>;
pub type WebviewWindow<R = tauri::Wry> = tauri::WebviewWindow<R>;
pub type Webview<R = tauri::Wry> = tauri::Webview<R>;
pub type Window<R = tauri::Wry> = tauri::Window<R>;

pub(crate) static EXIT_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 主动关闭最后一个 Harness 窗口时经 Destroyed 发起的停服请求。该路径下
/// ExitRequested 的 code 为 None，EXIT_REQUESTED 不会被置位，需靠此标记让
/// Exit 回调同步执行停服兜底，避免未完成的异步停服任务在退出时被丢弃。
pub(crate) static WINDOW_DESTROYED_STOP_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

mod app_services;
mod bridge;
mod config;
pub mod desktop;
mod logger;
mod service;
mod utils;

fn application_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

/// 声明 Windows 任务栏身份，与安装器快捷方式使用同一 AUMID。
#[cfg(windows)]
fn declare_taskbar_identity(context: &tauri::Context<tauri::Wry>) {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = std::ffi::OsStr::new(context.config().identifier.as_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(wide.as_ptr());
    }
}

pub fn run() -> Result<(), String> {
    let started = std::time::Instant::now();
    #[cfg(unix)]
    if let Err(error) = std::env::current_exe()
        .map_err(|error| error.to_string())
        .and_then(|executable| desktop::login_path::restore(&executable))
    {
        eprintln!("STARTUP_PATH_RESTORE_FAILED: {error}");
    }
    desktop::startup::verify()?;
    #[cfg(target_os = "linux")]
    desktop::startup::prepare_force_xwayland();
    #[cfg(target_os = "linux")]
    config::proxy::prepare_inherited_proxy();
    // 初始化日志系统
    logger::init();
    #[cfg(unix)]
    raise_nofile_soft_limit();
    #[cfg(windows)]
    desktop::hidden_console::ensure();
    config::apply_process_time_zone();
    log::info!(
        "STARTUP_BOOT: name=logger_ready elapsed_ms={}",
        started.elapsed().as_millis()
    );
    // 把持久化的 DSH_HOME 补回进程环境（issue #871、#1195）。必须在桌面端装配之前，
    // 否则首次 get_dsh_data_path 会落到默认目录，日志、store 与 shim 全部写错位置。
    service::data_dir::restore_process_env();
    eprintln!("STARTUP_STEP restore_env_ms={}", started.elapsed().as_millis());

    let mut context = application_context();
    eprintln!("STARTUP_STEP generate_context_ms={}", started.elapsed().as_millis());
    if let Some(directory) = config::e2e_app_data_dir()? {
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(directory),
        );
    }
    log::info!(
        "STARTUP_BOOT: name=context_ready elapsed_ms={}",
        started.elapsed().as_millis()
    );
    #[cfg(all(windows, not(debug_assertions)))]
    match desktop::single_instance::claim(&context.config().identifier)? {
        Some(instance) => desktop::single_instance::install(instance),
        None => return Ok(()),
    };
    #[cfg(windows)]
    declare_taskbar_identity(&context);
    desktop::builder()
        .invoke_handler(desktop::handler())
        .build(context)
        .map_err(|error| format!("STARTUP_FAILED: {error}"))?
        .run(move |app_handle, event| match event {
            tauri::RunEvent::Ready => {
                #[cfg(all(windows, not(debug_assertions)))]
                if let Err(error) = desktop::single_instance::attach_current(app_handle) {
                    log::error!("SINGLE_INSTANCE_ATTACH_FAILED: {error}");
                    app_handle.exit(1);
                }
            }
            // macOS：关闭按钮只是隐藏窗口（见 builder 的 on_window_event），
            // 点击 Dock 图标时系统回调 applicationShouldHandleReopen 触发
            // RunEvent::Reopen，这里重新显示主窗口，否则窗口会一直隐藏在托盘。
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => {
                crate::desktop::window::show_main_window(&app_handle);
            }
            // 正常退出请求发生在窗口销毁之前；此时把内存里的窗口几何落盘一次，
            // 避免 Windows 最后一个移动/缩放事件尚未写入就退出而丢失尺寸。
            tauri::RunEvent::ExitRequested { code, .. } => {
                if code.is_some() {
                    EXIT_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                use tauri_plugin_window_state::AppHandleExt;
                if let Err(error) =
                    app_handle.save_window_state(desktop::builder::WINDOW_STATE_FLAGS)
                {
                    log::warn!("[window-state] geometry save failed: {error}");
                }
            }
            // 退出时回收 Harness 进程：不回收的话，node 进程会在应用退出后
            // 残留并把原生模块 DLL（如 sharp 的 libvips-42.dll）锁在内存，
            // 下次启动重新解压时会失败（Windows os error 32）
            tauri::RunEvent::Exit => {
                // 进行中的插件安装子进程是独立进程组，父进程退出不会连带回收；
                // 不显式结束就会留下占着档案 / pnpm store 的孤儿，让下一次启动
                // 永久卡在安装阶段（且日志无任何输出）。必须先于读取设置：后者与设置
                // 写入共用一把锁，保存卡在 I/O 上时会把回收一起拖到用户强杀进程之后。
                service::plugin::terminate_active_installs_blocking(&ensure_services(&
                    app_handle).plugin);
                // Exit 在一个进程生命周期内只发生一次，这条日志是「内核为什么被杀」
                // 的唯一线索：desktop 的 stderr 在 .desktop 启动下会被丢弃（issue #1466）。
                let setting = config::get_store_dat_setting(app_handle);
                let pending_installer =
                    service::update::pending_installer_path(app_handle).is_some();
                log::warn!(
                    "RUN_EVENT_EXIT: installed={} auto_update={} pending_installer={}",
                    setting.installed,
                    setting.auto_update,
                    pending_installer
                );
                let explicit_stop = EXIT_REQUESTED
                    .load(std::sync::atomic::Ordering::SeqCst)
                    || WINDOW_DESTROYED_STOP_REQUESTED
                        .load(std::sync::atomic::Ordering::SeqCst);
                if setting.installed && service::workflow::should_stop_on_exit(explicit_stop) {
                    service::workflow::stop_on_exit(app_handle);
                } else if setting.installed {
                    log::warn!(
                        "RUN_EVENT_EXIT: keeping detached Harness process alive after unexpected UI exit"
                    );
                }
                // 已下载但用户没在应用内安装过更新 → 退出后自动打开安装器：
                // 静默下载不打扰用户，代价是用户可能一直不主动升级，这里补上
                // 「关闭应用即升级」这一步（安装器由系统默认处理器启动）。
                // 必须在回收 Harness 之后：安装器交付前要先释放配置端口
                //（见 workflow::stop_for_installer）。
                service::update::launch_pending_installer(app_handle);
            }
            tauri::RunEvent::MainEventsCleared => {
                desktop::window_session::clear_intentional_closes(app_handle);
            }
            _ => {}
        });
    Ok(())
}


#[cfg(target_os = "linux")]
pub(crate) fn shell_window_opaque() -> bool {
    std::env::var_os("DSH_OPAQUE_WINDOW").is_some()
}

#[cfg(unix)]
const NOFILE_SOFT_CAP: libc::rlim_t = 1_048_576;

#[cfg(unix)]
fn target_nofile_soft(cur: libc::rlim_t, max: libc::rlim_t) -> Option<libc::rlim_t> {
    let target = max.min(NOFILE_SOFT_CAP);
    (target > cur).then_some(target)
}

// Why: Chromium browser 进程自行提高 FD 软上限之前，zygote/renderer 已继承桌面启动器的
// 软限制（常见为 1024）；少量未消费的响应体即可占满共享内存管道 FD 并引发 Mojo 通道
// 永久阻塞。这里只提高 soft、绝不修改 hard，且必须在 Electron 子进程拉起之前完成。
#[cfg(unix)]
fn raise_nofile_soft_limit() {
    // keep:effect 进程级资源限制通过 getrlimit/setrlimit 作用于随后 fork 的全部子进程
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            log::warn!(
                "NOFILE_LIMIT_FAILED: action=getrlimit error={}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let Some(target) = target_nofile_soft(limit.rlim_cur, limit.rlim_max) else {
            log::info!(
                "NOFILE_LIMIT: action=keep soft={} hard={}",
                limit.rlim_cur,
                limit.rlim_max
            );
            return;
        };
        let previous = limit.rlim_cur;
        limit.rlim_cur = target;
        if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
            log::warn!(
                "NOFILE_LIMIT_FAILED: action=setrlimit soft={previous} target={target} error={}",
                std::io::Error::last_os_error()
            );
            return;
        }
        log::info!(
            "NOFILE_LIMIT: action=raised soft={previous} target={target} hard={}",
            limit.rlim_max
        );
    }
}

#[cfg(all(test, unix))]
mod nofile_tests {
    use super::target_nofile_soft;

    #[test]
    fn raises_low_soft_limit_up_to_hard_limit() {
        assert_eq!(target_nofile_soft(1024, 524_288), Some(524_288));
        assert_eq!(target_nofile_soft(1024, 1_048_576), Some(1_048_576));
    }

    #[test]
    fn caps_target_at_soft_cap_ceiling() {
        assert_eq!(target_nofile_soft(1024, 2_097_152), Some(1_048_576));
        assert_eq!(target_nofile_soft(1024, libc::RLIM_INFINITY), Some(1_048_576));
    }

    #[test]
    fn keeps_existing_soft_limit_at_or_above_target() {
        assert_eq!(target_nofile_soft(524_288, 524_288), None);
        assert_eq!(target_nofile_soft(1_048_576, libc::RLIM_INFINITY), None);
        assert_eq!(target_nofile_soft(2_097_152, 2_097_152), None);
    }

    #[test]
    fn never_lowers_or_exceeds_inconsistent_limits() {
        assert_eq!(target_nofile_soft(4096, 2048), None);
        assert_eq!(target_nofile_soft(0, 0), None);
    }
}
