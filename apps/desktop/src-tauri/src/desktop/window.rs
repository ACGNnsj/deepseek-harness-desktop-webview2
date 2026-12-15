    app_handle: AppHandle<tauri_runtime_electron::ElectronRuntime>,
    webview: Webview,
    session_id: Option<String>,
    presentation: Option<String>,
    sidebar_layout: Option<String>,
    profile: Option<String>,
) -> Result<(), String> {
    let window = webview.window();
    if let Some(value) = presentation.as_deref() {
        if value != PRESENTATION_FULL_SIDEBAR {
            return Err("WINDOW_CREATE_FAILED: unsupported presentation".into());
        }
        if session_id.is_none() {
            return Err("WINDOW_CREATE_FAILED: presentation requires sessionId".into());
        }
    }
    log::info!(
        "[window] create_app_window from {}: profile={profile:?} session={session_id:?} presentation={presentation:?}",
        window.label()
    );
    let mut navigation = session_id
        .as_deref()
        .map(|session_id| session_navigation_script(session_id, presentation.as_deref()))
        .transpose()?;
    if let (Some(script), Some(layout), Some(PRESENTATION_FULL_SIDEBAR), None) =
        (&mut navigation, sidebar_layout, presentation.as_deref(), &profile)
    {
        let origin = webview.url().map_err(|error| format!("WINDOW_CREATE_FAILED: {error}"))?.origin();
        script.push_str(&sidebar_layout_script(&origin.ascii_serialization(), &layout));
    }
    let _transition = crate::service::workflow::acquire_core_transition().await?;
    // 档案存在性必须在锁内复查：等锁期间别的窗口可能已经把它删掉，锁外校验通过后
    // 再绑定就会把新窗口挂到一个不存在的档案上。
    let target = match profile {
        Some(id) => {
            crate::service::profile::select(&app_handle, &id)
                .map_err(|error| format!("WINDOW_CREATE_FAILED: {error}"))?;
            id
        }
        None => crate::service::workflow::instances::window_profile(&app_handle, window.label()),
    };
    crate::desktop::builder::build_extra_window(
        &app_handle,
        "index.html".into(),
        &target,
        navigation.as_deref(),
    )
    .map(|_| ())
    .map_err(|error| format!("WINDOW_CREATE_FAILED: {error}"))
}

/// 校验会话 id 与窗口形态并生成跳转脚本；JSON 序列化负责转义，避免把用户输入拼成可执行代码。
fn session_navigation_script(
    session_id: &str,
    presentation: Option<&str>,
) -> Result<String, String> {
    if session_id.trim().is_empty() || session_id.len() > 512 {
        return Err("WINDOW_CREATE_FAILED: invalid sessionId".into());
    }
    let payload = match presentation {
        None => serde_json::json!({ "sessionId": session_id }),
        Some(PRESENTATION_FULL_SIDEBAR) => serde_json::json!({
            "sessionId": session_id,
            "presentation": PRESENTATION_FULL_SIDEBAR,
        }),
        Some(_) => return Err("WINDOW_CREATE_FAILED: unsupported presentation".into()),
    };
    Ok(format!("globalThis.{NAVIGATION_GLOBAL} = {payload};"))
}

fn sidebar_layout_script(origin: &str, layout: &str) -> String {
    let origin = serde_json::json!(origin);
    let layout = serde_json::json!(layout);
    format!("if (location.origin === {origin}) globalThis.{NAVIGATION_GLOBAL}.sidebarLayout = {layout};")
}

#[cfg(test)]
mod session_navigation_tests {
    use super::{NAVIGATION_GLOBAL, PRESENTATION_FULL_SIDEBAR, session_navigation_script, sidebar_layout_script};

    #[test]
    fn sidebar_layout_is_quoted_and_restricted_to_the_source_origin() {
        assert_eq!(
            sidebar_layout_script("http://127.0.0.1:3081", r#"{"title":"PR changes"}"#),
            r#"if (location.origin === "http://127.0.0.1:3081") globalThis.__DSH_NAVIGATION__.sidebarLayout = "{\"title\":\"PR changes\"}";"#
        );
    }

    fn payload_of(script: &str) -> serde_json::Value {
        let assignment = format!("globalThis.{NAVIGATION_GLOBAL} = ");
        let payload = script
            .strip_prefix(assignment.as_str())
            .and_then(|rest| rest.strip_suffix(';'))
            .expect("script is one global assignment");
        serde_json::from_str(payload).expect("payload is json")
    }

    #[test]
    fn session_navigation_script_assigns_the_session_target_to_the_shared_global() {
        assert_eq!(
            session_navigation_script("session &/?#", None).unwrap(),
            r#"globalThis.__DSH_NAVIGATION__ = {"sessionId":"session &/?#"};"#
        );
    }

    #[test]
    fn session_navigation_script_escapes_values_through_json_serialization() {
        assert_eq!(
            session_navigation_script("a\"b\\c\nd", None).unwrap(),
            r#"globalThis.__DSH_NAVIGATION__ = {"sessionId":"a\"b\\c\nd"};"#
        );
    }

    #[test]
    fn session_navigation_script_carries_the_full_sidebar_presentation() {
        let payload = payload_of(
            &session_navigation_script("session-1", Some(PRESENTATION_FULL_SIDEBAR)).unwrap(),
        );
        assert_eq!(payload["sessionId"], "session-1");
        assert_eq!(payload["presentation"], PRESENTATION_FULL_SIDEBAR);
    }

    #[test]
    fn session_navigation_script_rejects_unknown_presentations() {
        assert_eq!(
            session_navigation_script("session-1", Some("detached")),
            Err("WINDOW_CREATE_FAILED: unsupported presentation".into())
        );
    }

    #[test]
    fn session_navigation_script_rejects_empty_blank_or_oversized_identifiers() {
        for id in ["", " ", " \t\n", &"s".repeat(513)] {
            assert_eq!(
                session_navigation_script(id, None),
                Err("WINDOW_CREATE_FAILED: invalid sessionId".into())
            );
        }
        assert!(session_navigation_script(&"s".repeat(512), None).is_ok());
    }
}

/// 壳层导航栏「文件 → 退出」：与托盘「退出」同语义，走 `exit(0)` 完整退出
/// （触发 `RunEvent::ExitRequested` 的主窗口几何保存与 `RunEvent::Exit` 的进程回收）。

#[cfg(test)]
mod browser_guest_tests {
    use super::{BrowserGuestEntry, BrowserGuestState, BrowserGuestStatus};

    fn entry() -> BrowserGuestEntry {
        BrowserGuestEntry {
            owner: "harness-1".into(),
            window_label: "main".into(),
            label: "browser-1".into(),
            history: Vec::new(),
            cursor: 0,
            title: String::new(),
            loading: false,
            error: None,
            data_directory: std::path::PathBuf::from("guest-data"),
        }
    }

    fn status(entry: &BrowserGuestEntry) -> BrowserGuestStatus {
        entry.status("browser-1")
    }

    #[test]
    fn first_document_becomes_the_only_history_entry() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        assert_eq!(guest.history, vec!["https://a.example"]);
        assert_eq!(status(&guest).url, "https://a.example");
        assert!(!status(&guest).can_go_back);
        assert!(!status(&guest).can_go_forward);
    }

    #[test]
    fn repeated_url_does_not_grow_history() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        guest.commit("https://a.example".into());
        assert_eq!(guest.history.len(), 1);
        guest.commit(String::new());
        assert_eq!(guest.history.len(), 1);
    }

    #[test]
    fn navigating_back_then_forward_moves_the_cursor_without_duplicating() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        guest.commit("https://b.example".into());
        guest.commit("https://c.example".into());
        assert_eq!(guest.cursor, 2);
        assert!(status(&guest).can_go_back);
        guest.commit("https://b.example".into());
        assert_eq!(guest.cursor, 1);
        assert_eq!(guest.history.len(), 3);
        assert!(status(&guest).can_go_forward);
        guest.commit("https://c.example".into());
        assert_eq!(guest.cursor, 2);
        assert_eq!(guest.history.len(), 3);
    }

    #[test]
    fn navigating_from_the_middle_drops_the_forward_branch() {
        let mut guest = entry();
        for url in ["a", "b", "c"] {
            guest.commit(format!("https://{url}.example"));
        }
        guest.commit("https://b.example".into());
        guest.commit("https://d.example".into());
        assert_eq!(
            guest.history,
            vec![
                "https://a.example".to_string(),
                "https://b.example".to_string(),
                "https://d.example".to_string(),
            ]
        );
        assert_eq!(guest.cursor, 2);
        assert!(!status(&guest).can_go_forward);
    }

    #[test]
    fn reclaim_takes_guests_by_owner_or_window() {
        let mut state = BrowserGuestState::default();
        state.leases.insert("browser-1".into(), entry());
        state.leases.insert(
            "browser-2".into(),
            BrowserGuestEntry {
                owner: "harness-2".into(),
                window_label: "other".into(),
                label: "browser-2".into(),
                ..entry()
            },
        );
        let taken = state.take_matching(|entry| entry.owner == "harness-2");
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].label, "browser-2");
        let taken_main = state.take_matching(|entry| entry.window_label == "main");
        assert_eq!(taken_main.len(), 1);
        assert_eq!(taken_main[0].label, "browser-1");
        assert!(state.leases.is_empty());
    }

    #[test]
    fn status_reports_loading_and_title_of_the_current_entry() {
        let mut guest = entry();
        guest.commit("https://a.example".into());
        guest.loading = true;
        guest.title = "A".into();
        let status = status(&guest);
        assert!(status.loading);
        assert_eq!(status.title, "A");
        assert_eq!(status.lease, "browser-1");
    }

    #[test]
    fn web_error_status_maps_to_chromium_style_failures() {
        assert_eq!(
            super::browser_guest_error(13),
            Some(super::BrowserGuestError {
                code: -105,
                description: "ERR_NAME_NOT_RESOLVED".into(),
            })
        );
        assert_eq!(
            super::browser_guest_error(12),
            Some(super::BrowserGuestError {
                code: -102,
                description: "ERR_CONNECTION_REFUSED".into(),
            })
        );
        assert_eq!(
            super::browser_guest_error(2),
            Some(super::BrowserGuestError {
                code: -201,
                description: "ERR_CERT_DATE_INVALID".into(),
            })
        );
    }

    #[test]
    fn completed_and_cancelled_navigation_are_not_failures() {
        assert_eq!(super::browser_guest_error(0), None);
        assert_eq!(super::browser_guest_error(14), None);
    }

    #[test]
    fn unrecognised_web_error_status_falls_back_to_a_generic_failure() {
        assert_eq!(
            super::browser_guest_error(99),
            Some(super::BrowserGuestError {
                code: -2,
                description: "ERR_FAILED".into(),
            })
        );
    }

    #[test]
    fn status_reports_the_current_load_failure() {
        let mut guest = entry();
        guest.error = super::browser_guest_error(7);
        assert_eq!(status(&guest).error.map(|error| error.code), Some(-7));
        guest.error = super::browser_guest_error(0);
        assert_eq!(status(&guest).error, None);
    }
}

#[tauri::command]
pub fn quit_app(app_handle: AppHandle) {
    app_handle.exit(0);
}

#[tauri::command]
pub fn toggle_devtools(window: Webview) {
    if window.is_devtools_open() {
        window.close_devtools();
    } else {
        window.open_devtools();
    }
}
