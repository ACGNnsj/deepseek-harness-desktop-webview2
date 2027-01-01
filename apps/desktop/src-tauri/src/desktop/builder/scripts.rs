use tauri::Manager;

pub(super) struct NativeNotificationsAvailable(pub(super) bool);

pub(in crate::desktop) fn native_notifications_script(app: &crate::AppHandle) -> String {
    format!(
        "window.__DSH_NOTIFICATIONS_AVAILABLE__ = {};",
        app.state::<NativeNotificationsAvailable>().inner().0
    )
}

/// 页面语言初始化脚本：壳层语言与内嵌 dsh 页面语言是两条独立链路。
///
/// 壳层读桌面端 `.store.dat`，页面里的 dsh 客户端读核心的 `locale.preference`
/// ——后者默认只按 `navigator` 探测，于是「菜单中文、页面英文」。这里把壳层已经
/// 知道的结论一次性交给页面：系统语言顺序（AppImage / 桌面快捷方式拿不到 `LANG`，
/// 只有 Rust 侧能问 `gsettings` 与 `/etc/default/locale`）与用户显式选择。
///
/// `__DSH_LOCALE__` 是 dsh 客户端 `@deepseek-ai/dsh-client-locale` 约定的原生壳桥：
/// `read()` 返回初始化数据，`onChange()` 接收页面切换后的语言，两条链路由此保持同步。
pub(in crate::desktop) fn page_locale_script(setting: &crate::config::Setting) -> String {
    let explicit = setting
        .language_explicit
        .then_some(setting.language.as_str());
    let locale = crate::config::i18n::page_locale(explicit);
    let payload = serde_json::json!({
        "language": locale.language,
        "languages": locale.languages,
        "preference": locale.core_preference,
    });
    format!(
        "(() => {{
  const locale = {payload};
  globalThis.__DSH_DESKTOP_LOCALE__ = {{ language: locale.language, languages: locale.languages }};
  globalThis.__DSH_LOCALE__ = {{
    read: async () => ({{ languages: locale.languages.length > 0 ? locale.languages : navigator.languages, preference: locale.preference }}),
    onChange: () => {{}},
  }};
}})();"
    )
}

/// 系统「双击标题栏」偏好（缩放 / 最小化 / 无操作）。官方客户端靠原生标题栏接管，
/// 这里把同一个动作注入给壳层，让它复刻到文档的拖拽区域上。
#[cfg(target_os = "macos")]
pub(super) fn macos_double_click_script() -> String {
    let action = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleActionOnDoubleClick"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .to_lowercase()
        })
        .unwrap_or_default();
    let action = match action.as_str() {
        "minimize" => "minimize",
        "none" => "none",
        _ => "maximize",
    };
    format!("window.__DSH_DOUBLE_CLICK_ACTION__ = \"{action}\";")
}

/// 主窗口壳层注入的初始主题：偏好原样下发，`system` 留给渲染进程在首帧前解析。
///
/// 建窗阶段拿不到窗口外观，这里若把 `system` 折成亮色，深色系统上整块引导页会先按
/// 亮色画出来（issue #1696）。
fn main_shell_theme(app: &crate::AppHandle) -> crate::desktop::shell::Theme {
    use crate::desktop::shell::Theme;
    match crate::config::get_dsh_theme(app) {
        crate::config::DshTheme::Light => Theme::Light,
        crate::config::DshTheme::Dark => Theme::Dark,
        crate::config::DshTheme::System => Theme::System,
    }
}

/// 壳层注入是窗口 UI 的唯一来源，debug 下 `dist.shell/shell.mjs` 缺失时必须在建窗前
/// 明确失败；否则窗口建出来没有任何界面，也不会在文件补上后自愈。
pub(super) fn shell_injection(app: &crate::AppHandle) -> tauri::Result<crate::desktop::shell::ShellInjection> {
    let appearance = crate::config::get_store_dat_setting(app).appearance;
    crate::desktop::shell::ShellInjection::new(main_shell_theme(app), appearance.translucent())
        .ok_or_else(|| {
            tauri::Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "SHELL_MODULE_MISSING: dist.shell/shell.mjs is missing; run `pnpm --filter dsh-desktop build:shell` before starting the desktop app",
            ))
        })
}

#[derive(Clone, Copy)]
pub(crate) enum InjectedScript {
    Browser,
    OpenInApp,
    PluginBoot,
}

impl InjectedScript {
    #[cfg(debug_assertions)]
    fn file_name(self) -> &'static str {
        match self {
            Self::Browser => "browser.js",
            Self::OpenInApp => "open_in_app.js",
            Self::PluginBoot => "plugin_boot.js",
        }
    }
}

/// injected 脚本在 release 下编译期内嵌，debug 下按需读 `dist.injected`，保证 Rust 单测
/// 不依赖前端预构建也能启动；缺失时给出明确构建命令。
#[cfg(not(debug_assertions))]
pub(crate) fn injected_script(script: InjectedScript) -> tauri::Result<String> {
    let source = match script {
        InjectedScript::Browser => include_str!("../../../../dist.injected/browser.js"),
        InjectedScript::OpenInApp => include_str!("../../../../dist.injected/open_in_app.js"),
        InjectedScript::PluginBoot => include_str!("../../../../dist.injected/plugin_boot.js"),
    };
    Ok(source.to_owned())
}

#[cfg(debug_assertions)]
pub(crate) fn injected_script(script: InjectedScript) -> tauri::Result<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dist.injected")
        .join(script.file_name());
    std::fs::read_to_string(&path).map_err(|error| {
        tauri::Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "INJECTED_SCRIPT_MISSING: {} is missing ({error}); run `pnpm --filter dsh-desktop build:injected` before starting the desktop app",
                path.display()
            ),
        ))
    })
}
