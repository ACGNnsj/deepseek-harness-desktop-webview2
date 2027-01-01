use super::*;

#[cfg(test)]
mod harness_restart_tests {
    use super::HarnessRestartOutcome::{Error, Success};
    use super::{
        HarnessRestartOperation, HarnessRestartPhase, HarnessRestartSlot, Url,
        harness_bootstrap_origin,
    };

    fn source() -> Url {
        Url::parse("http://127.0.0.1:3080/?startup=1").unwrap()
    }

    fn target() -> Url {
        Url::parse("http://127.0.0.1:3080/?startup=2").unwrap()
    }

    fn bootstrap() -> Url {
        Url::parse("http://localhost:1420/?shell=initial").unwrap()
    }

    fn pending() -> (HarnessRestartSlot, HarnessRestartOperation) {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(state.prepare("profile-a", &operation.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(state.complete_stop("profile-a", &operation.id, Ok(())));
        state.bind_target("profile-a", &operation.id, &target());
        let operation = state.get("profile-a").unwrap();
        (state, operation)
    }

    #[test]
    fn clear_drops_the_current_operation() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert_eq!(state.get("profile-a"), Some(operation));
        state.clear();
        assert!(state.get("profile-a").is_none());
    }

    #[test]
    fn stale_profile_caller_cannot_drop_newer_operation() {
        let mut state = HarnessRestartSlot::default();
        let old = state.begin("profile-a".into(), source());
        assert!(state.prepare("profile-a", &old.id, &source(), bootstrap()));
        let newer = state.begin("profile-b".into(), source());
        assert!(state.claim_stop("profile-a", &old.id, &bootstrap()).is_err());
        state.clear_if(&old.id);
        assert_eq!(state.get("profile-b"), Some(newer.clone()));
        state.clear_if(&newer.id);
        assert!(state.get("profile-b").is_none());
    }

    #[test]
    fn bootstrap_origin_preserves_custom_scheme_host_and_port_without_document_path() {
        for (document, expected) in [
            ("tauri://localhost/index.html?boot=1#shell", "tauri://localhost"),
            ("app-shell://desktop:2345/nested/index.html?boot=1#shell", "app-shell://desktop:2345"),
            ("http://localhost:1420/nested/?boot=1#shell", "http://localhost:1420"),
            ("http://tauri.localhost/index.html?boot=1", "http://tauri.localhost"),
            ("https://shell.example:8443/index.html#shell", "https://shell.example:8443"),
        ] {
            assert_eq!(harness_bootstrap_origin(&Url::parse(document).unwrap()), Ok(expected.into()));
        }
    }

    #[test]
    fn stale_id_cannot_finish_or_replace_new_operation_target() {
        let (mut state, old) = pending();
        let current = state.begin("profile-a".into(), source());
        state.bind_target("profile-a", &old.id, &target());
        assert!(!state.finish("profile-a", &old.id, Error, &source()));
        assert!(!state.finish("profile-a", &current.id, Success, &target()));
        assert_eq!(state.get("profile-a"), Some(current));
    }

    #[test]
    fn profile_mismatch_drops_operation_even_after_switching_back() {
        let (mut state, operation) = pending();
        assert!(!state.finish("profile-b", &operation.id, Success, &target()));
        assert_eq!(state.get("profile-a"), None);
    }

    #[test]
    fn old_source_document_cannot_finish_success() {
        let (mut state, operation) = pending();
        assert!(!state.finish("profile-a", &operation.id, Success, &source()));
        assert_eq!(state.get("profile-a"), Some(operation));
    }

    #[test]
    fn success_requires_exact_target_url() {
        let (mut state, operation) = pending();
        let other = Url::parse("http://127.0.0.1:3080/?startup=3").unwrap();
        assert!(!state.finish("profile-a", &operation.id, Success, &other));
        assert!(state.finish("profile-a", &operation.id, Success, &target()));
    }

    #[test]
    fn source_url_reused_as_target_cannot_finish_success() {
        let (mut state, operation) = pending();
        state.bind_target("profile-a", &operation.id, &source());
        assert!(!state.finish("profile-a", &operation.id, Success, &source()));
    }

    #[test]
    fn success_consumes_operation_exactly_once() {
        let (mut state, operation) = pending();
        assert!(state.finish("profile-a", &operation.id, Success, &target()));
        assert!(!state.finish("profile-a", &operation.id, Success, &target()));
        assert_eq!(state.get("profile-a"), None);
    }

    #[test]
    fn error_can_finish_only_owned_source_or_target_once() {
        for url in [source(), target()] {
            let (mut state, operation) = pending();
            assert!(state.finish("profile-a", &operation.id, Error, &url));
            assert!(!state.finish("profile-a", &operation.id, Error, &url));
        }
    }

    #[test]
    fn error_from_another_document_cannot_consume_operation() {
        let (mut state, operation) = pending();
        let other = Url::parse("http://127.0.0.1:3080/?startup=3").unwrap();
        assert!(!state.finish("profile-a", &operation.id, Error, &other));
        assert_eq!(state.get("profile-a"), Some(operation));
    }

    #[test]
    fn error_before_navigation_can_finish_from_source() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(state.finish("profile-a", &operation.id, Error, &source()));
    }

    #[test]
    fn begin_replaces_the_previous_operation() {
        let (mut state, operation) = pending();
        let extra = state.begin("profile-a".into(), source());
        assert!(!state.finish("profile-a", &operation.id, Success, &target()));
        assert_eq!(state.get("profile-a"), Some(extra));
    }

    #[test]
    fn operation_response_serializes_only_id_and_phase() {
        let (_, operation) = pending();
        assert_eq!(serde_json::to_value(&operation).unwrap(), serde_json::json!({ "id": operation.id, "phase": "loading" }));
    }

    #[test]
    fn prepare_requires_matching_source_id_and_profile() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(!state.prepare("profile-a", "stale", &source(), bootstrap()));
        assert!(!state.prepare("profile-a", &operation.id, &target(), bootstrap()));
        assert!(!state.prepare("profile-b", &operation.id, &source(), bootstrap()));
        assert_eq!(state.get("profile-a"), None);
    }

    #[test]
    fn restart_already_in_bootstrap_can_prepare_and_resume_without_document_change() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), bootstrap());
        assert!(state.prepare("profile-a", &operation.id, &bootstrap(), bootstrap()));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(state.complete_stop("profile-a", &operation.id, Ok(())));
        assert_eq!(state.get("profile-a").unwrap().phase, HarnessRestartPhase::Loading);
    }

    #[test]
    fn stop_can_be_claimed_only_from_prepared_bootstrap() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(state.claim_stop("profile-a", &operation.id, &bootstrap()).is_err());
        assert!(state.prepare("profile-a", &operation.id, &source(), bootstrap()));
        for url in [source(), target()] {
            assert!(state.claim_stop("profile-a", &operation.id, &url).is_err());
        }
        assert_eq!(state.get("profile-a").unwrap().phase, HarnessRestartPhase::Leaving);
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(true));
        assert_eq!(state.get("profile-a").unwrap().phase, HarnessRestartPhase::Stopping);
    }

    #[test]
    fn duplicate_claim_cannot_stop_twice_before_or_after_completion() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(state.prepare("profile-a", &operation.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(true));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Err("HARNESS_RESTART_STOP_IN_PROGRESS".into()));
        assert!(state.complete_stop("profile-a", &operation.id, Ok(())));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(false));
    }

    #[test]
    fn failed_stop_is_replayed_without_another_claim() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(state.prepare("profile-a", &operation.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(state.complete_stop("profile-a", &operation.id, Err("STOP_FAILED: fixture".into())));
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Err("STOP_FAILED: fixture".into()));
        assert!(state.finish("profile-a", &operation.id, Error, &bootstrap()));
    }

    #[test]
    fn stale_stop_completion_does_not_mutate_replacement_operation() {
        let mut state = HarnessRestartSlot::default();
        let old = state.begin("profile-a".into(), source());
        assert!(state.prepare("profile-a", &old.id, &source(), bootstrap()));
        assert_eq!(state.claim_stop("profile-a", &old.id, &bootstrap()), Ok(true));
        let current = state.begin("profile-a".into(), source());
        assert!(!state.complete_stop("profile-a", &old.id, Ok(())));
        assert_eq!(state.get("profile-a"), Some(current));
    }

    #[test]
    fn target_cannot_be_bound_before_successful_stop() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        state.bind_target("profile-a", &operation.id, &target());
        assert!(!state.finish("profile-a", &operation.id, Success, &target()));
    }

    #[tokio::test]
    async fn duplicate_resume_guards_wait_until_first_stop_completes() {
        let mut state = HarnessRestartSlot::default();
        let operation = state.begin("profile-a".into(), source());
        assert!(state.prepare("profile-a", &operation.id, &source(), bootstrap()));
        let first = state.current("profile-a").unwrap().stop_guard.clone();
        let duplicate = state.current("profile-a").unwrap().stop_guard.clone();
        let first_lock = first.lock().await;
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(true));
        assert!(duplicate.try_lock().is_err());
        assert!(state.complete_stop("profile-a", &operation.id, Ok(())));
        drop(first_lock);
        let _duplicate_lock = duplicate.lock().await;
        assert_eq!(state.claim_stop("profile-a", &operation.id, &bootstrap()), Ok(false));
    }
}

#[cfg(test)]
#[test]
fn harness_document_discards_proof_after_navigation_crash_and_release() {
    use WebviewLoadState::{Started, Finished, Failed, ProcessGone};
    let mut document = HarnessDocument::default();
    let first = document.advance(Finished);
    assert!(document.confirm(first, true));
    assert!(document.alive);
    document.advance(Started);
    assert!(!document.loaded && !document.alive && !document.crashed);
    assert!(!document.confirm(first, true));
    for failure in [Failed, ProcessGone] {
        let revision = document.advance(Finished);
        document.advance(failure);
        assert!(document.crashed && !document.alive);
        assert!(!document.confirm(revision, true));
    }
    let current = document.advance(Finished);
    assert!(document.confirm(current, false));
    assert!(!document.alive);
    assert!(document.confirm(current, true));
    document.closed = true;
    assert!(!document.confirm(current, true));
}

#[cfg(test)]
#[test]
fn application_capabilities_separate_shell_and_harness_commands() {
    use tauri::ipc::Origin;

    let mut context = crate::application_context();
    let authority = context.runtime_authority_mut();
    let url = harness_guest_url("http://127.0.0.1:3080/?token=x").unwrap();
    authority
        .add_capability(harness_capability("harness-1", &url).unwrap().to_string())
        .unwrap();
    let allowed = |command: &str, webview: &str, origin: &Origin| {
        authority.resolve_access(command, "main", webview, origin).is_some()
    };
    let guest = Origin::Remote { url };
    let wrong_origin = Origin::Remote { url: Url::parse("http://127.0.0.1:3081/").unwrap() };
    for command in ["host_harness_document", "begin_harness_restart", "get_harness_restart", "prepare_harness_restart", "resume_harness_restart", "finish_harness_restart", "get_dsh_theme", "get_runtime_info", "get_startup_diagnostics", "read_service_logs", "quit_app", "update_app_config", "prepare_harness_webview", "update_harness_webview", "release_harness_webview"] {
        assert!(allowed(command, "main", &Origin::Local), "{command}");
        assert!(!allowed(command, "harness-1", &guest), "{command}");
    }
    for command in ["acquire_browser_guest", "navigate_browser_guest", "browser_guest_history", "update_browser_guest", "release_browser_guest", "open_external_url", "get_force_xwayland", "set_force_xwayland", "read_clipboard_text", "read_clipboard_native_image_state", "read_clipboard_paste_image", "write_clipboard_text"] {
        assert!(allowed(command, "harness-1", &guest), "{command}");
        assert!(!allowed(command, "harness-2", &guest), "{command}");
        assert!(!allowed(command, "harness-1", &wrong_origin), "{command}");
    }
}

#[cfg(test)]
#[test]
fn harness_guest_urls_require_an_explicit_loopback_port() {
    assert!(harness_guest_url("http://127.0.0.1:3080/?token=x").is_ok());
    for url in [
        "https://example.com/",
        "http://127.0.0.1/",
        "http://localhost:3080/",
        "http://user@127.0.0.1:3080/",
        "file:///tmp/index.html",
    ] {
        assert!(harness_guest_url(url).is_err(), "{url}");
    }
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

#[cfg(test)]
mod browser_guest_tests {
    use super::{BrowserGuestEntry, BrowserGuestStatus, orphan_browser_guest_dirs};

    fn entry() -> BrowserGuestEntry {
        BrowserGuestEntry::new(
            "harness-1".into(),
            "browser-1".into(),
            std::path::PathBuf::from("guest-data"),
        )
    }

    fn status(entry: &BrowserGuestEntry) -> BrowserGuestStatus {
        entry.status("browser-1")
    }

    #[test]
    fn orphan_browser_guest_dirs_skips_live_and_unrelated_directories() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("browser");
        let live = root.join("dsh-browser-live");
        let orphan = root.join("dsh-browser-orphan");
        let unrelated = root.join("something-else");
        for dir in [&live, &orphan, &unrelated] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(root.join("dsh-browser-file"), b"not a dir").unwrap();
        let live_set: std::collections::HashSet<std::path::PathBuf> = [live].into_iter().collect();
        assert_eq!(orphan_browser_guest_dirs(&root, &live_set), vec![orphan]);
        assert!(orphan_browser_guest_dirs(&root.join("missing"), &live_set).is_empty());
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
        guest.commit(String::default());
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
        let registry = crate::desktop::window_session::WindowRegistry::default();
        let main = registry.get_or_create("main");
        let other = registry.get_or_create("other");
        main.state
            .lock()
            .unwrap()
            .browser_guests
            .insert("browser-1".into(), entry());
        other.state.lock().unwrap().browser_guests.insert(
            "browser-2".into(),
            BrowserGuestEntry::new(
                "harness-2".into(),
                "browser-2".into(),
                std::path::PathBuf::from("guest-data"),
            ),
        );
        let taken_other = other.take_browser_guests(|entry| entry.owner == "harness-2");
        assert_eq!(taken_other.len(), 1);
        assert_eq!(taken_other[0].label, "browser-2");
        let taken_main = main.take_browser_guests(|_| true);
        assert_eq!(taken_main.len(), 1);
        assert_eq!(taken_main[0].label, "browser-1");
        assert!(main.state.lock().unwrap().browser_guests.is_empty());
        assert!(other.state.lock().unwrap().browser_guests.is_empty());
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
