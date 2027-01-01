use super::SHELL_NAV_HEIGHT;
#[cfg(windows)]
use super::appearance::load_exe_icons;
use super::appearance::{shell_frame_for, shell_window_transparent_for};
use super::scripts::page_locale_script;

#[cfg(windows)]
mod windows_icon_tests {
    use super::load_exe_icons;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[test]
    fn exe_icon_group_yields_large_and_small_handles() {
        let root = std::env::var("SystemRoot").expect("SystemRoot must be set on Windows");
        let shell32 = std::path::Path::new(&root)
            .join("System32")
            .join("shell32.dll");
        let (large, small) =
            load_exe_icons(&shell32).unwrap_or_else(|| panic!("no icon group in shell32.dll"));
        assert!(!large.is_null() && !small.is_null());
        assert_ne!(large, small, "大/小图标不应是同一个句柄");
        // nosemgrep
        unsafe {
            DestroyIcon(large);
            DestroyIcon(small);
        }

        assert!(load_exe_icons(std::path::Path::new("C:/dsh-missing-icon.exe")).is_none());
    }
}

#[cfg(test)]
mod page_locale_tests {
    use super::page_locale_script;

    fn setting(language: &str, explicit: bool) -> crate::config::Setting {
        crate::config::Setting {
            language: language.to_string(),
            language_explicit: explicit,
            ..Default::default()
        }
    }

    /// 注入的 `__DSH_DESKTOP_LOCALE__` 必须与客户端读取的字段同名。
    #[test]
    fn script_publishes_the_shared_bootstrap_fields() {
        let script = page_locale_script(&setting("zh-CN", true));
        for needle in [
            "__DSH_DESKTOP_LOCALE__",
            "__DSH_LOCALE__",
            "read:",
            "onChange:",
            "languages",
            "preference",
        ] {
            assert!(script.contains(needle), "missing {needle}: {script}");
        }
    }

    /// 用户没手动选过语言时，脚本不得把默认值当成显式选择下发。
    #[test]
    fn script_omits_the_explicit_choice_until_the_user_picks_one() {
        let implicit = page_locale_script(&setting("zh-CN", false));
        assert!(implicit.contains("\"language\":null"), "{implicit}");

        let explicit = page_locale_script(&setting("en-US", true));
        assert!(explicit.contains("\"language\":\"en-US\""), "{explicit}");
    }

    /// 核心只认 zh / en 两个偏好值，其余语言必须留空让页面自己探测。
    #[test]
    fn script_only_forwards_a_core_supported_preference() {
        assert!(page_locale_script(&setting("zh-CN", true)).contains("\"preference\":\"zh\""));
        assert!(page_locale_script(&setting("en-US", true)).contains("\"preference\":\"en\""));
        assert!(page_locale_script(&setting("ko-KR", true)).contains("\"preference\":null"));
    }
}

#[cfg(test)]
mod shell_nav_tests {
    use super::SHELL_NAV_HEIGHT;
    use std::path::PathBuf;

    const TAILWIND_SPACING_PX: u32 = 4;

    #[test]
    fn shell_nav_height_matches_navbar_height_class() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/layout/navbar/navbar.tsx");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {} failed: {error}", path.display()));

        let pattern = regex::Regex::new(r"relative flex h-(\d+) w-full flex-none").unwrap();
        let captures = pattern.captures(&source).unwrap_or_else(|| {
            panic!(
                "{} 里找不到导航栏根元素的 `relative flex h-N w-full flex-none` class；\
                 若换了高度类的写法，请同步本测试",
                path.display()
            )
        });
        let steps: u32 = captures[1].parse().expect("h-N 的 N 必须是整数");

        assert_eq!(
            steps * TAILWIND_SPACING_PX,
            SHELL_NAV_HEIGHT,
            "navbar.tsx 的 h-{steps}（{}px）与 SHELL_NAV_HEIGHT（{SHELL_NAV_HEIGHT}px）不一致：\
             macOS 交通灯纵向位置由 SHELL_NAV_HEIGHT 推导，改栏高必须两处同步（issue #524）",
            steps * TAILWIND_SPACING_PX,
        );
    }
}

#[cfg(test)]
mod shell_frame_tests {
    use super::{shell_frame_for, shell_window_transparent_for};

    #[test]
    fn transparent_shells_draw_their_own_frame_where_the_os_stops_rounding() {
        assert!(!shell_frame_for(false), "不透明窗沿用系统外框");
        assert_eq!(
            shell_frame_for(true),
            cfg!(target_os = "linux") || cfg!(windows),
            "Windows 透明窗拿不到 DWM 圆角，Linux 没有装饰边框，两边都要壳层自绘"
        );
    }

    #[test]
    fn transparent_window_follows_the_setting_instead_of_the_platform() {
        assert!(!shell_window_transparent_for(false, false));
        assert!(shell_window_transparent_for(true, false));
        assert!(!shell_window_transparent_for(true, true));
        assert!(!shell_window_transparent_for(false, true));
    }
}

#[cfg(test)]
mod security_tests {
    use serde_json::Value;

    fn capability() -> Value {
        serde_json::from_str(include_str!("../../../capabilities/default.json")).unwrap()
    }

    /// 主窗口把 DSH 作为自身文档加载，而 DSH 由本机 HTTP 服务提供（`http://127.0.0.1:PORT`），
    /// 不属于 Tauri 本地协议，必须由单独的 `hosted-shell` 能力开放——否则 DSH 文档里的壳层
    /// 调不动任何 IPC（`event.emit_to is not allowed on ...`）。那份能力只允许本机回环；
    /// 默认能力保持纯本地，不向任何 URL 开放。
    #[test]
    fn shell_capability_only_trusts_loopback_origins() {
        let default = capability();
        assert_eq!(default["local"], true);
        assert!(
            default.get("remote").is_none(),
            "默认能力只服务本地页面，不得开放给任何 URL"
        );

        let hosted: Value =
            serde_json::from_str(include_str!("../../../capabilities/hosted-shell.json")).unwrap();
        assert_eq!(hosted["local"], false, "hosted-shell 只对回环页面生效");
        let urls = hosted["remote"]["urls"]
            .as_array()
            .expect("hosted-shell 必须声明 remote.urls");
        assert!(
            !urls.is_empty(),
            "文档即 DSH 时壳层需要在本机 HTTP 源上调 IPC"
        );
        for url in urls {
            let pattern = url.as_str().expect("remote.urls 的元素必须是字符串");
            assert!(
                pattern.starts_with("http://127.0.0.1:")
                    || pattern.starts_with("http://localhost:"),
                "remote.urls 只允许本机回环，实际是 {pattern}"
            );
        }
    }

    #[test]
    fn native_appearance_effects_are_local_shell_only() {
        let appearance: Value =
            serde_json::from_str(include_str!("../../../capabilities/appearance-effects.json"))
                .unwrap();
        assert!(appearance.get("remote").is_none());

        let default_permissions = capability()["permissions"]
            .as_array()
            .expect("permissions must be an array")
            .clone();
        assert!(
            !default_permissions
                .iter()
                .any(|permission| { permission.as_str() == Some("core:window:allow-set-effects") })
        );
    }

    #[test]
    fn http_scope_is_limited_to_remote_asset_hosts() {
        let capability = capability();
        let permissions = capability["permissions"]
            .as_array()
            .expect("permissions must be an array");
        let mut scoped: Vec<String> = Vec::new();
        for permission in permissions {
            let Some(allow) = permission.get("allow").and_then(Value::as_array) else {
                continue;
            };
            for entry in allow {
                if let Some(url) = entry.get("url").and_then(Value::as_str) {
                    scoped.push(url.to_string());
                }
            }
        }
        assert_eq!(
            scoped,
            vec!["https://*.githubusercontent.com/*".to_string()]
        );
    }

    #[test]
    fn shell_windows_are_scoped_by_label() {
        let capability = include_str!("../../../capabilities/default.json");
        assert!(capability.contains("\"remote-*\""));
        assert!(!capability.contains("\"*\""));
        assert!(capability.contains("\"window-*\""));

        let hosted: Value =
            serde_json::from_str(include_str!("../../../capabilities/hosted-shell.json")).unwrap();
        let webviews = hosted["webviews"].as_array().unwrap();
        assert!(
            !webviews.iter().any(|w| w.as_str() == Some("remote-*")),
            "remote-* webviews must receive per-origin dynamic capabilities rather than static hosted-shell"
        );

        let tauri_conf: Value =
            serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
        let csp = tauri_conf["app"]["security"]["csp"]
            .as_str()
            .expect("tauri.conf.json must configure a non-empty CSP");
        assert!(csp.contains("object-src 'none'"));
        assert!(csp.contains("base-uri 'self'"));
    }

    #[test]
    fn webview_security_features_are_not_disabled() {
        let smart_screen = ["ms", "SmartScreen", "Protection"].concat();
        for source in [
            include_str!("mod.rs"),
            include_str!("menu.rs"),
            include_str!("tray.rs"),
            include_str!("events.rs"),
            include_str!("appearance.rs"),
            include_str!("scripts.rs"),
        ] {
            assert!(!source.contains(smart_screen.as_str()));
        }
    }
}

#[cfg(test)]
mod macos_bundle_tests {
    use serde_json::Value;

    #[test]
    fn macos_media_capture_permissions_are_declared() {
        let config: Value = serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
        let macos = &config["bundle"]["macOS"];
        assert_eq!(
            macos["hardenedRuntime"].as_bool(),
            Some(true),
            "entitlements 只在开启 Hardened Runtime 的签名上生效"
        );
        assert_eq!(macos["infoPlist"].as_str(), Some("Info.plist"));
        assert_eq!(macos["entitlements"].as_str(), Some("Entitlements.plist"));

        let info_plist = include_str!("../../../Info.plist");
        assert!(info_plist.contains("<key>NSMicrophoneUsageDescription</key>"));
        assert!(info_plist.contains("<key>NSCameraUsageDescription</key>"));
        assert!(
            info_plist.contains("<key>LSUIElement</key>") && info_plist.contains("<true/>"),
            "supervisor bundle 只做宿主，Dock 身份必须留给嵌套的 Electron runtime"
        );

        let entitlements = include_str!("../../../Entitlements.plist");
        assert!(entitlements.contains("<key>com.apple.security.device.audio-input</key>"));
        assert!(entitlements.contains("<key>com.apple.security.device.camera</key>"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_bundle_plists_are_valid() {
        for file in ["Info.plist", "Entitlements.plist"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let output = std::process::Command::new("plutil")
                .arg("-lint")
                .arg(&path)
                .output()
                .expect("plutil must be available on macOS");
            assert!(
                output.status.success(),
                "plutil -lint {} failed: {}{}",
                path.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
