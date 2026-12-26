use super::*;

use crate::app_services::AppServices;
#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn profile_reset_waits_for_internal_preparation_and_finalization() {
        let app_services = AppServices::default();
        use std::time::Duration;

        let _test_guard = super::super::super::process::TEST_PROCESS_LOCK.lock().await;
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().to_path_buf();
        let profile = root.join("profile");
        let source = root.join("source");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("package.json"), br#"{"name":"builtin"}"#).unwrap();
        let manifest_path = profile.join("package.json");
        std::fs::write(
            &manifest_path,
            br#"{"dependencies":{"builtin":"1.0.0"},"dsh":{"profile":{"bundles":["builtin","builtin"]}}}"#,
        )
        .unwrap();
        let marker = profile.join("plugin-state");
        std::fs::write(&marker, "installed").unwrap();
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
        let (release, wait) = std::sync::mpsc::channel();
        let runtime = tokio::runtime::Handle::current();
        let preparation_root = root.clone();
        let preparation_services = app_services.plugin.clone();
        let preparation = tokio::task::spawn_blocking(move || {
            let preset = builtin("builtin");
            runtime.block_on(prepare_internal_plugins_for_install(&preparation_services,
                || (profile, preparation_root),
                vec![preset],
                Vec::new(),
                &cancel,
                |_: &str| {},
                move |_| {
                    entered_tx.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(10)).unwrap();
                    Some(source.clone())
                },
            ))
        });
        tokio::time::timeout(Duration::from_secs(5), entered.recv())
            .await
            .unwrap()
            .unwrap();
        let prepared: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            prepared["dsh"]["profile"]["bundles"],
            serde_json::json!(["builtin"])
        );
        let mut reset = Box::pin(async {
            let mutation = crate::service::profile::mutation::acquire(&app_services,
                ).await.unwrap();
            mutation
                .spawn_blocking(move || {
                    crate::service::profile::reset_with_root(&root, "profile")
                })
                .await
                .unwrap()
                .unwrap();
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut reset)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "installed");
        release.send(()).unwrap();
        let (operation, _, check) = tokio::time::timeout(Duration::from_secs(5), preparation)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(check.need.len(), 1);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut reset)
                .await
                .is_err()
        );
        drop(operation);
        tokio::time::timeout(Duration::from_secs(5), reset)
            .await
            .unwrap();
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn cancelled_internal_preparation_does_not_repair_after_waiting_for_operation() {
        let app_services = AppServices::default();
        use std::time::Duration;

        let _test_guard = super::super::super::process::TEST_PROCESS_LOCK.lock().await;
        let scratch = tempfile::tempdir().unwrap();
        let profile = scratch.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let manifest = br#"{"dsh":{"profile":{"bundles":["builtin","builtin"]}}}"#;
        std::fs::write(profile.join("package.json"), manifest).unwrap();
        let operation = super::super::super::process::acquire_operation_lock(&app_services.plugin)
            .await
            .unwrap();
        let (cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let preset = builtin("builtin");
        let presets = [&preset];
        let mut preparation = Box::pin(prepare_internal_plugins_for_install(&app_services.plugin,
            || (profile.clone(), scratch.path().to_path_buf()),
            presets.iter().map(|p| (*p).clone()).collect(),
            Vec::new(),
            &cancel,
            |_: &str| {},
            |_| None,
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut preparation)
                .await
                .is_err()
        );
        cancel_tx.send(true).unwrap();
        let mut seen_cancel = cancel.clone();
        assert!(*seen_cancel.borrow_and_update());
        let mut phases = Vec::new();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_ensure_operation(
                    &app_services.plugin,
                async { preparation.await.map(|_| ()) },
                presets.len(),
                new_process_owner(),
                cancel_tx,
                seen_cancel,
                |phase, detail, completed| {
                    phases.push(
                        serde_json::to_value(InternalPluginsPhasePayload {
                            phase,
                            detail,
                            completed,
                            total: presets.len(),
                            entry: None,
                        })
                        .unwrap(),
                    );
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            result.err().unwrap(),
            "INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled"
        );
        assert_eq!(
            phases,
            vec![serde_json::json!({
                "phase": "done",
                "detail": "cancelled",
                "completed": 0,
                "total": presets.len(),
            })]
        );
        assert_eq!(
            std::fs::read(profile.join("package.json")).unwrap(),
            manifest
        );
        drop(operation);
    }

    #[tokio::test]
    async fn cancelled_installation_waits_for_cleanup_and_reports_cancelled() {
        let app_services = AppServices::default();
        use std::time::Duration;

        let _test_guard = super::super::super::process::TEST_PROCESS_LOCK.lock().await;
        for reason in [
            "PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled",
            "INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled",
        ] {
            let process = super::super::super::process::acquire_process_lock(&
                app_services.plugin).await.unwrap();
            let services = &app_services.plugin;
        let mut finishing = Box::pin(finish_internal_install(services, Err(reason.to_string())));
            assert!(
                tokio::time::timeout(Duration::from_millis(30), &mut finishing)
                    .await
                    .is_err()
            );
            let (cancel_tx, mut cancel) = tokio::sync::watch::channel(true);
            assert!(*cancel.borrow_and_update());
            let mut phases = Vec::new();
            drop(process);
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_ensure_operation(
                    &app_services.plugin,
                    async {
                        let (_process, result) = finishing.await?;
                        result
                    },
                    1,
                    new_process_owner(),
                    cancel_tx,
                    cancel,
                    |phase, detail, completed| {
                        phases.push(
                            serde_json::to_value(InternalPluginsPhasePayload {
                                phase,
                                detail,
                                completed,
                                total: 1,
                                entry: None,
                            })
                            .unwrap(),
                        );
                    },
                ),
            )
            .await
            .unwrap();
            let error = result.unwrap_err();
            assert!(error.starts_with("INTERNAL_PLUGIN_INSTALL_CANCELLED:"));
            assert!(super::super::super::process::is_internal_plugin_startup_failure(
                &error
            ));
            assert_eq!(
                phases,
                vec![serde_json::json!({
                    "phase": "done",
                    "detail": "cancelled",
                    "completed": 0,
                    "total": 1,
                })]
            );
            let process = tokio::time::timeout(
                Duration::from_secs(5),
                super::super::super::process::acquire_process_lock(&app_services.plugin),
            )
            .await
            .unwrap()
            .unwrap();
            drop(process);
        }
        for expected in [Ok(()), Err("PLUGIN_POLICY_BLOCKED: untrusted".to_string())] {
            let (process, result) = finish_internal_install(&app_services.plugin,
                expected.clone()).await.unwrap();
            assert_eq!(result, expected);
            let services = &app_services.plugin;
            let mut next = Box::pin(super::super::super::process::acquire_process_lock(services));
            assert!(
                tokio::time::timeout(Duration::from_millis(30), &mut next)
                    .await
                    .is_err()
            );
            drop(process);
            let process = tokio::time::timeout(Duration::from_secs(5), next)
                .await
                .unwrap()
                .unwrap();
            drop(process);
        }
    }

    fn builtin(id: &str) -> PreinstallPluginInfo {
        PreinstallPluginInfo {
            id: id.into(),
            spec: id.into(),
            internal: true,
            package: None,
            version: None,
            name: id.into(),
            description: String::new().into(),
            repo_url: String::new(),
            recommended: false,
            fix: false,
            new: false,
            default_checked: false,
            default_unchecked: false,
            win_only: false,
        }
    }

    #[test]
    fn dev_plugin_sources_resume_when_declared_host_entry_appears() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profiles/test");
        let source = root.path().join("source");
        let installed = profile.join("node_modules/builtin");
        let healthy = profile.join("node_modules/healthy");
        for directory in [&source, &installed, &healthy] {
            std::fs::create_dir_all(directory).unwrap();
        }
        for directory in [&source, &installed] {
            std::fs::write(
                directory.join("package.json"),
                br#"{"name":"builtin","main":"dist/index.js"}"#,
            )
            .unwrap();
        }
        std::fs::write(healthy.join("package.json"), br#"{"name":"healthy"}"#).unwrap();
        let manifest = serde_json::json!({
            "dependencies": {"builtin": bundled_dep_spec(&source), "healthy": bundled_dep_spec(&healthy), "user": "1.0.0"},
            "dsh": {"profile": {"bundles": ["builtin", "healthy", "user"]}},
            "custom": {"keep": true}
        });
        let path = profile.join("package.json");
        std::fs::write(&path, manifest.to_string()).unwrap();
        let presets = [builtin("builtin"), builtin("healthy")];
        let check = || {
            prepare_internal_plugins(
                &profile,
                root.path(),
                &[&presets[0], &presets[1]],
                &[],
                true,
                &|_: &str| {},
                |id| {
                    Some(if id == "builtin" {
                        source.clone()
                    } else {
                        healthy.clone()
                    })
                },
            )
        };
        let skipped = check().unwrap();
        assert!(skipped.need.is_empty());
        let after = skipped.manifest.unwrap();
        assert_eq!(after["dependencies"], manifest["dependencies"]);
        assert_eq!(
            after["dsh"]["profile"]["bundles"],
            serde_json::json!(["healthy", "user"])
        );
        assert_eq!(after["custom"], manifest["custom"]);
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(persisted, after);
        let settled = check().unwrap();
        require_running_plugins_ready(&profile, &settled).unwrap();
        std::fs::create_dir(source.join("dist")).unwrap();
        std::fs::write(source.join("dist/index.js"), b"export function apply() {}").unwrap();
        let ready = check().unwrap();
        assert_eq!(
            ready
                .need
                .iter()
                .map(|(id, _, _)| id.as_str())
                .collect::<Vec<_>>(),
            vec!["builtin"]
        );
    }

    #[test]
    fn entry_reports_every_checked_internal_plugin_in_order() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profiles/test");
        std::fs::create_dir_all(&profile).unwrap();
        for id in ["dsh-tauri", "dsh-tauri-ui"] {
            let source = root.path().join(id);
            std::fs::create_dir_all(&source).unwrap();
            std::fs::write(source.join("package.json"), br#"{"name":"x"}"#).unwrap();
        }
        let ready = profile.join("node_modules/dsh-tauri");
        std::fs::create_dir_all(&ready).unwrap();
        std::fs::write(ready.join("package.json"), br#"{"name":"dsh-tauri"}"#).unwrap();
        std::fs::write(
            profile.join("package.json"),
            serde_json::json!({
                "dependencies": { "dsh-tauri": bundled_dep_spec(&root.path().join("dsh-tauri")) },
                "dsh": { "profile": { "bundles": ["dsh-tauri"] } }
            })
            .to_string(),
        )
        .unwrap();
        let presets = [builtin("dsh-tauri"), builtin("dsh-tauri-ui")];
        let seen = std::cell::RefCell::new(Vec::new());

        prepare_internal_plugins(
            &profile,
            root.path(),
            &[&presets[0], &presets[1]],
            &[],
            false,
            &|name: &str| seen.borrow_mut().push(name.to_string()),
            |id| Some(root.path().join(id)),
        )
        .unwrap();

        assert_eq!(*seen.borrow(), vec!["dsh-tauri", "dsh-tauri-ui"]);
    }

    #[test]
    fn dev_plugin_sources_missing_preserves_healthy_installed_copy() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profiles/test");
        let installed = profile.join("node_modules/healthy");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("package.json"), br#"{"main":"index.js"}"#).unwrap();
        std::fs::write(installed.join("index.js"), b"export function apply() {}").unwrap();
        let manifest = serde_json::json!({
            "dependencies": {"missing": "link:missing", "healthy": "link:healthy", "user": "1.0.0"},
            "dsh": {"profile": {"bundles": ["missing", "healthy", "user"]}}
        });
        let path = profile.join("package.json");
        std::fs::write(&path, manifest.to_string()).unwrap();
        let presets = [builtin("missing"), builtin("healthy")];
        let inspect = prepare_internal_plugins(
            &profile,
            root.path(),
            &[&presets[0], &presets[1]],
            &[],
            false,
            &|_: &str| {},
            |_| None,
        )
        .unwrap();
        assert!(inspect.need.is_empty());
        assert!(inspect.migration_pending);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            manifest.to_string()
        );
        let prepared = prepare_internal_plugins(
            &profile,
            root.path(),
            &[&presets[0], &presets[1]],
            &[],
            true,
            &|_: &str| {},
            |_| None,
        )
        .unwrap();
        assert!(prepared.need.is_empty());
        assert!(prepared.orphans.is_empty());
        let after = prepared.manifest.unwrap();
        assert_eq!(
            after["dsh"]["profile"]["bundles"],
            serde_json::json!(["healthy", "user"])
        );
        assert_eq!(after["dependencies"], manifest["dependencies"]);
        assert!(internal_plugin_entry_is_ready(&installed));
    }

    #[test]
    fn prepare_internal_plugins_preserves_manual_local_tarball_and_dir_plugins() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profiles/desktop");
        let downloads = root.path().join("downloads");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&downloads).unwrap();
        let tgz = downloads.join("dsh-ops-0.5.11.tgz");
        std::fs::write(&tgz, b"tarball").unwrap();
        let ops_entry = profile.join("node_modules/dsh-ops");
        std::fs::create_dir_all(&ops_entry).unwrap();
        std::fs::write(ops_entry.join("package.json"), br#"{"name":"dsh-ops"}"#).unwrap();

        let manifest = serde_json::json!({
            "dependencies": {
                "dsh-ops": format!("file:{}", tgz.to_string_lossy()),
                "penro-loop": format!("file:{}", downloads.join("penro-loop-1.1.0.tgz").to_string_lossy()),
                "user-local": "link:/home/user/workspace/my-plugin",
                "dsh-tauri-extension": "link:/usr/lib/DSH Tauri/resources/node_modules/dsh-tauri-extension"
            },
            "dsh": {
                "profile": {
                    "bundles": ["dsh-ops", "penro-loop", "user-local", "dsh-tauri-extension"]
                }
            }
        });
        std::fs::write(profile.join("package.json"), manifest.to_string()).unwrap();

        let check = prepare_internal_plugins(
            &profile,
            root.path(),
            &[],
            &[],
            false,
            &|_: &str| {},
            |_| None,
        )
        .unwrap();

        assert_eq!(check.orphans, vec!["dsh-tauri-extension".to_string()]);
    }

    #[tokio::test]
    async fn flight_cleanup_uses_the_acquired_coordinator() {
        let services = crate::app_services::PluginServices::default();
        let acquired = super::ensure_lock(&services, "ensure-stored-profile");
        let (id, _, _, _, _, _) = acquired.lock().await.start();
        let spawned = super::ensure_lock(&services, "ensure-stored-profile");
        assert!(std::sync::Arc::ptr_eq(&acquired, &spawned));
        spawned.lock().await.finish(id);
        assert!(acquired.lock().await.subscribe().is_none());
    }

    #[tokio::test]
    async fn internal_plugin_flights_are_shared_only_within_profile() {
        let services = crate::app_services::PluginServices::default();
        let first = super::ensure_lock(&services, "ensure-profile-a");
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &super::ensure_lock(&services, "ensure-profile-a")
        ));
        let (id, _, _, _, _, _) = first.lock().await.start();
        let second = super::ensure_lock(&services, "ensure-profile-b");
        assert!(!std::sync::Arc::ptr_eq(&first, &second));
        assert!(second.lock().await.subscribe().is_none());
        assert!(first.lock().await.subscribe().is_some());
        first.lock().await.finish(id);
    }

    use super::*;

    #[test]
    fn loader_rejects_non_utf8_layers_without_rewriting_and_recovers_after_quarantine() {
        for bytes in [
            b"\xff\xfe[\0]\0\n\0".as_slice(),
            b"- id: plugin\n  name: \xc4\xe3\xba\xc3\n".as_slice(),
        ] {
            for home_layer in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let home = temp.path();
                let profile = home.join("profiles/tauri");
                std::fs::create_dir_all(&profile).unwrap();
                let path = if home_layer { home } else { &profile }.join("cordis.patch.yml");
                std::fs::write(&path, bytes).unwrap();

                for prepare in [false, true] {
                    let error =
                        repair_loader_state(&profile, home, &[], &mut None, prepare).unwrap_err();
                    assert!(
                        error.starts_with("INTERNAL_PLUGIN_PATCH_ENCODING_FAILED: "),
                        "{error}"
                    );
                    assert!(error.contains(&path.display().to_string()), "{error}");
                    assert!(error.contains("UTF-8"), "{error}");
                    assert_eq!(std::fs::read(&path).unwrap(), bytes);
                }

                let report = super::super::super::patch_guard::quarantine_patch_layers_in(&profile, home);
                assert!(!report.has_failures(), "{report:?}");
                assert_eq!(report.quarantined.len(), 1);
                assert_eq!(std::fs::read(&report.quarantined[0].backup).unwrap(), bytes);
                assert_eq!(
                    repair_loader_state(&profile, home, &[], &mut None, true),
                    Ok(false)
                );
            }
        }
    }

    #[test]
    fn loader_keeps_io_errors_distinct_from_encoding_errors() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profiles/tauri");
        std::fs::create_dir_all(profile.join("cordis.patch.yml")).unwrap();
        let error = repair_loader_state(&profile, temp.path(), &[], &mut None, true).unwrap_err();
        assert!(
            error.starts_with("INTERNAL_PLUGIN_PATCH_READ_FAILED: "),
            "{error}"
        );
        assert!(profile.join("cordis.patch.yml").is_dir());
    }

    #[test]
    fn loader_repair_keeps_js_expressions_in_patch_layers() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profiles/tauri");
        std::fs::create_dir_all(&profile).unwrap();
        let patch = profile.join("cordis.patch.yml");
        std::fs::write(
            &patch,
            "- insert:\n  - id: builtin\n  - id: user-plugin\n    config:\n      token: !!js process.env.TOKEN\n",
        )
        .unwrap();
        let builtin = PreinstallPluginInfo {
            id: "builtin".into(),
            spec: "builtin".into(),
            internal: true,
            package: None,
            version: None,
            name: "builtin".into(),
            description: String::new().into(),
            repo_url: String::new(),
            recommended: false,
            fix: false,
            new: false,
            default_checked: false,
            default_unchecked: false,
            win_only: false,
        };

        assert_eq!(
            repair_loader_state(&profile, temp.path(), &[&builtin], &mut None, true),
            Ok(false)
        );
        assert_eq!(
            std::fs::read_to_string(&patch).unwrap(),
            "- insert:\n  - id: user-plugin\n    config:\n      token: !!js process.env.TOKEN\n"
        );
    }

    #[test]
    fn post_install_manifest_check_rejects_missing_or_unreadable_manifest() {
        let root = tempfile::tempdir().unwrap();
        let need = need_entries(&["dsh-tauri", "dsh-tauri-ui"]);
        let expected = Some(vec!["dsh-tauri".to_string(), "dsh-tauri-ui".to_string()]);
        assert_eq!(presets_missing_from_manifest(root.path(), &need), expected);
        std::fs::create_dir(root.path().join("package.json")).unwrap();
        assert_eq!(presets_missing_from_manifest(root.path(), &need), expected);
    }

    #[test]
    fn post_install_manifest_check_rejects_truncated_manifest() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("package.json"),
            br#"{"dependencies":{"dsh-tauri":"#,
        )
        .unwrap();
        assert_eq!(
            presets_missing_from_manifest(root.path(), &need_entries(&["dsh-tauri"])),
            Some(vec!["dsh-tauri".to_string()])
        );
    }

    #[test]
    fn post_install_manifest_check_requires_dependency_and_bundle_registration() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("package.json"), serde_json::json!({
            "dependencies": {"dsh-tauri": "link:/resources/dsh-tauri", "dsh-tauri-ui": "link:/resources/dsh-tauri-ui"},
            "dsh": {"profile": {"bundles": ["dsh-tauri", "dsh-tauri-archive", "community-plugin"]}}
        }).to_string()).unwrap();
        assert_eq!(
            presets_missing_from_manifest(
                root.path(),
                &need_entries(&["dsh-tauri", "dsh-tauri-ui", "dsh-tauri-archive"])
            ),
            Some(vec![
                "dsh-tauri-ui".to_string(),
                "dsh-tauri-archive".to_string()
            ])
        );
        assert_eq!(
            presets_missing_from_manifest(root.path(), &need_entries(&["dsh-tauri"])),
            None
        );
        assert_eq!(presets_missing_from_manifest(root.path(), &[]), None);
    }

    /// 构造本轮待装列表 `(id, 包名, 入口)`：入口与 `ensure_inner` 一致地落在
    /// `<profile>/node_modules/<包名>`，用报告里的真实 profile 路径。
    fn need_entries(names: &[&str]) -> Vec<(String, String, PathBuf)> {
        let profile = Path::new("C:\\Users\\w00012491\\.dsh\\profiles\\tauri");
        names
            .iter()
            .map(|name| {
                (
                    (*name).to_string(),
                    (*name).to_string(),
                    profile.join("node_modules").join(name),
                )
            })
            .collect()
    }

    /// issue #264 的**恒定**版本：pnpm 建好 `link:` 目录链接后回读 package.json
    /// 失败（libuv UV_UNKNOWN / 退出码 -4094），必须命中离线自建链接兜底。
    #[test]
    fn link_materialization_failure_detects_uv_unknown_readback() {
        let error = "PREINSTALL_FAILED: dsh plugin exited with code -4094: UNKNOWN  UNKNOWN: \
                     unknown error, open 'C:\\Users\\w00012491\\.dsh\\profiles\\tauri\\node_modules\\\
                     dsh-tauri-ui\\package.json'";
        let need = need_entries(&["dsh-tauri-ui"]);
        assert!(is_link_materialization_failure(error, &need));
        // pnpm / Node 的措辞随版本变化，判定大小写不敏感
        assert!(is_link_materialization_failure(
            &error.to_ascii_lowercase(),
            &need
        ));
    }

    #[test]
    fn link_materialization_failure_detects_silent_install() {
        assert!(is_link_materialization_failure(
            "PREINSTALL_SILENT_FAIL: dsh plugin exited with code 0, but no install artifact was \
             created for [dsh-tauri]. Expected package manifests: [...]",
            &need_entries(&["dsh-tauri"])
        ));
    }

    /// issue #1156：pnpm 以 0 退出（或 pnpm 没落盘却让 dsh 继续结算）时，dsh 的
    /// `cannot resolve profile bundle` 点名了本轮待装入口，同样必须走离线自建链接兜底。
    #[test]
    fn link_materialization_failure_detects_unresolved_internal_bundle() {
        let error = "PREINSTALL_FAILED: dsh plugin exited with code 1: throw new Error(`${binName}: \
                     cannot resolve profile bundle ${JSON.stringify(packageName)} ...`);\n\
                     Error: dsh: cannot resolve profile bundle \"dsh-tauri\" from the dsh \
                     installation or C:\\Users\\A1\\.dsh\\profiles\\web; run 'dsh plugin --profile \
                     web install' if its dependency is not installed";
        assert!(is_link_materialization_failure(
            error,
            &need_entries(&["dsh-tauri", "dsh-tauri-ui"])
        ));
        // scoped 包：诊断里出现的是安装名
        assert!(is_link_materialization_failure(
            "cannot resolve profile bundle '@scope/dsh-tauri' from the dsh installation",
            &need_entries(&["@scope/dsh-tauri"])
        ));
        // 预设 id 与安装名不同时只认安装名：同名 id 出现在错误里不能归因
        let scoped = vec![(
            "dsh-tauri".to_string(),
            "@scope/dsh-tauri".to_string(),
            PathBuf::from("node_modules/@scope/dsh-tauri"),
        )];
        assert!(!is_link_materialization_failure(
            "cannot resolve profile bundle \"dsh-tauri\" from the dsh installation",
            &scoped
        ));
        assert!(is_link_materialization_failure(
            "cannot resolve profile bundle \"@scope/dsh-tauri\" from the dsh installation",
            &scoped
        ));
        // 点名的不是本轮待装入口（用户自己的依赖 / 其它包）：绝不兜底
        assert!(!is_link_materialization_failure(
            error,
            &need_entries(&["dsh-tauri-ui"])
        ));
        assert!(!is_link_materialization_failure(
            "cannot resolve profile bundle \"someone-else\" from the dsh installation",
            &need_entries(&["dsh-tauri"])
        ));
    }

    /// pnpm 以 0 退出但入口没落盘时，收尾必须识别出来并重新物化（issue #1156）。
    #[test]
    fn post_install_repair_detects_unlinked_internal_entries() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path();
        let need: Vec<(String, String, PathBuf)> = ["dsh-tauri"]
            .into_iter()
            .map(|name| {
                (
                    name.to_string(),
                    name.to_string(),
                    profile.join("node_modules").join(name),
                )
            })
            .collect();

        assert_eq!(
            unlinked_internal_entries(&need),
            vec!["dsh-tauri".to_string()]
        );
        std::fs::create_dir_all(profile.join("node_modules").join("dsh-tauri")).unwrap();
        std::fs::write(
            profile
                .join("node_modules")
                .join("dsh-tauri")
                .join("package.json"),
            r#"{"name":"dsh-tauri"}"#,
        )
        .unwrap();
        assert!(unlinked_internal_entries(&need).is_empty());
    }

    /// pnpm 11 的 lockfile 供应链校验会让内置插件每一轮都被打回（#1348）：两种可观测
    /// 形态都必须命中，否则 dsh-taiwind 永不落盘、设置界面持续错位。
    #[test]
    fn supply_chain_policy_failure_covers_parsed_and_raw_forms() {
        assert!(is_supply_chain_policy_failure(
            "PLUGIN_POLICY_BLOCKED: [{\"name\":\"dsh-taiwind\",\"version\":\"0.1.2\"}]"
        ));
        assert!(is_supply_chain_policy_failure(
            "PREINSTALL_FAILED: dsh plugin exited with code 1: \u{2717} Lockfile failed supply-chain policy check (334 entries in 2.1s) Error: ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION"
        ));
        assert!(is_supply_chain_policy_failure(
            "INTERNAL_PLUGIN_INSTALL_FAILED: PREINSTALL_FAILED: dsh plugin exited with code 1: Error: ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION"
        ));
    }

    #[test]
    fn pnpm_execution_failure_covers_broken_proxy_spawn_and_missing_bundled() {
        for error in [
            "PREINSTALL_PNPM_EXECUTION_FAILED: dsh plugin exited with code 1: 'C:\\Users\\me\\AppData\\Local\\Author' 不是内部或外部命令，也不是可运行的程序",
            "INTERNAL_PLUGIN_INSTALL_FAILED: PREINSTALL_PNPM_EXECUTION_FAILED: dsh plugin exited with code 1: spawn pnpm ENOENT",
            "PNPM_DOWNLOAD_FAILED: timeout",
            "PNPM_INTEGRITY_FAILED: bad digest",
            "PNPM_EXTRACT_FAILED: bad archive",
            "INTERNAL_SHIM_WRITE_FAILED: disk full",
            "SHIM_WRITE_FAILED: write pnpm.cmd failed",
            "SHIM_MKDIR_FAILED: create bin dir failed",
        ] {
            assert!(is_pnpm_execution_failure(error), "{error}");
        }
    }

    #[test]
    fn pnpm_execution_failure_rejects_ordinary_install_and_policy_errors() {
        for error in [
            "PREINSTALL_FAILED: dsh plugin exited with code 1: ERR_PNPM_SPEC_NOT_SUPPORTED",
            "PREINSTALL_FAILED: dsh plugin exited with code 1: Git is not installed or not on PATH (pnpm could not spawn git: ENOENT). Install git",
            "PREINSTALL_FAILED: dsh plugin exited with code 1: ENOENT: no such file or directory, open 'C:\\profile\\plugins\\missing\\package.json'",
            "PREINSTALL_FAILED: dsh plugin exited with code 1: Cannot find module 'C:\\profile\\node_modules\\user-plugin\\index.js'",
            "PREINSTALL_FAILED: dsh plugin exited with code 1: 'C:\\Users\\me\\AppData\\Local\\Author' 不是内部或外部命令，也不是可运行的程序",
            "PREINSTALL_SPAWN: The system cannot find the file specified",
            "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry.",
            "PLUGIN_VERSION_INCOMPATIBLE: []",
            "PLUGIN_POLICY_BLOCKED: [{\"name\":\"dsh-tauri\",\"version\":\"1.0.0\"}]",
            "PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled",
            "INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled",
            "PREINSTALL_FAILED: dsh plugin exited with code 1: ERR_PNPM_UNEXPECTED_STORE",
        ] {
            assert!(!is_pnpm_execution_failure(error), "{error}");
        }
    }

    #[test]
    fn manifest_restore_merges_removed_entries_without_overwriting_concurrent_changes() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let bundled = root.path().join("bundled").join("dsh-tauri");
        std::fs::create_dir_all(&bundled).unwrap();
        let restored_spec = format!("link:{}", bundled.display());
        let entry = profile.join("node_modules").join("dsh-tauri");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("package.json"), r#"{"main":"index.js"}"#).unwrap();
        std::fs::write(entry.join("index.js"), "").unwrap();
        let manifest_path = profile.join("package.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "dependencies": {
                    "user-plugin": "1.0.0",
                    "cli-plugin": "2.0.0"
                },
                "dsh": { "profile": { "bundles": ["user-plugin", "cli-plugin"] } },
                "custom": { "keep": true }
            })
            .to_string(),
        )
        .unwrap();

        restore_removed_internal_entries(
            &profile,
            &manifest_path,
            &[("dsh-tauri".to_string(), restored_spec.clone())],
            &[(1, "dsh-tauri".to_string())],
        );

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(after["dependencies"]["dsh-tauri"], restored_spec);
        assert_eq!(after["dependencies"]["cli-plugin"], "2.0.0");
        assert_eq!(after["dependencies"]["user-plugin"], "1.0.0");
        assert_eq!(
            after["dsh"]["profile"]["bundles"],
            serde_json::json!(["user-plugin", "dsh-tauri", "cli-plugin"])
        );
        assert_eq!(after["custom"], serde_json::json!({ "keep": true }));

        restore_removed_internal_entries(
            &profile,
            &manifest_path,
            &[("dsh-tauri".to_string(), "link:old".to_string())],
            &[(0, "dsh-tauri".to_string())],
        );
        let after_superseded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            after_superseded["dependencies"]["dsh-tauri"],
            restored_spec
        );
        assert_eq!(
            after_superseded["dsh"]["profile"]["bundles"],
            serde_json::json!(["user-plugin", "dsh-tauri", "cli-plugin"])
        );
    }

    #[test]
    fn manifest_restore_skips_stale_local_links_and_their_bundles() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let manifest_path = profile.join("package.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "dependencies": { "user-plugin": "1.0.0" },
                "dsh": { "profile": { "bundles": ["user-plugin"] } }
            })
            .to_string(),
        )
        .unwrap();
        let missing = root.path().join("removed-bundle").join("dsh-old");
        let stale_spec = format!("link:{}", missing.display());
        let entry = profile.join("node_modules").join("dsh-registry");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("package.json"), r#"{"main":"index.js"}"#).unwrap();
        std::fs::write(entry.join("index.js"), "").unwrap();

        restore_removed_internal_entries(
            &profile,
            &manifest_path,
            &[
                ("dsh-old".to_string(), stale_spec),
                ("dsh-registry".to_string(), "1.2.3".to_string()),
            ],
            &[
                (1, "dsh-old".to_string()),
                (2, "dsh-registry".to_string()),
            ],
        );

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert!(after["dependencies"].get("dsh-old").is_none());
        assert_eq!(after["dependencies"]["dsh-registry"], "1.2.3");
        assert_eq!(
            after["dsh"]["profile"]["bundles"],
            serde_json::json!(["user-plugin", "dsh-registry"])
        );
    }

    #[test]
    fn seed_installed_connectors_skips_lock_when_already_initialized() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let manifest_path = profile.join("package.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "dsh": {
                    "profile": {
                        "bundles": [
                            "dsh-tauri-extension",
                            "@deepseek-ai/dsh-client-ui-connectors"
                        ]
                    }
                },
                "dshTauriConnectorsInitialized": true
            })
            .to_string(),
        )
        .unwrap();
        let held =
            crate::service::plugin::process::acquire_plugin_writer_lock(&profile).unwrap();

        seed_installed_connectors(&manifest_path).unwrap();

        drop(held);
    }

    #[test]
    fn seed_installed_connectors_registers_connectors_when_needed() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let manifest_path = profile.join("package.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "dsh": { "profile": { "bundles": ["dsh-tauri-extension"] } }
            })
            .to_string(),
        )
        .unwrap();

        seed_installed_connectors(&manifest_path).unwrap();

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            after["dsh"]["profile"]["bundles"],
            serde_json::json!([
                "dsh-tauri-extension",
                "@deepseek-ai/dsh-client-ui-connectors"
            ])
        );
        assert_eq!(after["dshTauriConnectorsInitialized"], true);
    }

    /// 其它失败一律不能命中：兜底会把用户自己的真实失败吞成「安装成功」。
    #[test]
    fn supply_chain_policy_failure_rejects_unrelated_failures() {
        for error in [
            "PREINSTALL_FAILED: dsh plugin exited with code 1: ERR_PNPM_SPEC_NOT_SUPPORTED",
            "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry.",
            "PREINSTALL_FAILED: dsh plugin exited with code -4094: UNKNOWN: unknown error, open 'C:\\x\\node_modules\\dsh-tauri\\package.json'",
            "PLUGIN_VERSION_INCOMPATIBLE: []",
            "PREINSTALL_FAILED: dsh plugin exited with code 1: ✗ Lockfile failed supply-chain policy check (201 entries) Error: ERR_PNPM_TRUST_DOWNGRADE lodash@4.17.21 is a downgrade",
        ] {
            assert!(!is_supply_chain_policy_failure(error), "{error}");
        }
    }

    /// 同一签名也可能来自用户自己的 `link:` 依赖（`pnpm add` 会一并解析项目依赖）：
    /// 失败路径不属于本轮内置插件时绝不能兜底，否则真实失败被吞成「安装成功」。
    #[test]
    fn link_materialization_failure_rejects_foreign_dependency_path() {
        let error = "PREINSTALL_FAILED: dsh plugin exited with code -4094: UNKNOWN  UNKNOWN: \
                     unknown error, open 'C:\\Users\\w00012491\\.dsh\\profiles\\tauri\\node_modules\\\
                     someone-else-plugin\\package.json'";
        assert!(!is_link_materialization_failure(
            error,
            &need_entries(&["dsh-tauri-ui"])
        ));
    }

    /// 同类签名但诊断里没有可解析的失败路径：不能归因到内置插件入口，因此既不
    /// 兜底（免得掩盖用户依赖的失败）也不能只丢裸错误，要走「只给排除项提示」。
    #[test]
    fn link_materialization_failure_rejects_unattributed_diagnostic() {
        let error = "PREINSTALL_FAILED: dsh plugin exited with code -4094: UNKNOWN: cannot \
                     materialize node_modules entry";
        let need = need_entries(&["dsh-tauri-ui"]);

        assert!(!is_link_materialization_failure(error, &need));
        assert!(is_untraceable_link_readback_failure(error));
        // 能解析出路径后就不再是「无法归因」，只是路径不属于本轮待装入口
        assert!(!is_untraceable_link_readback_failure(
            "PREINSTALL_FAILED: dsh plugin exited with code -4094: UNKNOWN: unknown error, open \
             'C:\\Users\\w00012491\\.dsh\\profiles\\tauri\\node_modules\\someone-else\\package.json'"
        ));
    }

    #[test]
    fn link_materialization_failure_rejects_unrelated_failures() {
        let need = need_entries(&["dsh-tauri"]);
        assert!(!is_link_materialization_failure(
            "PREINSTALL_FAILED: dsh plugin exited with code 1: ERR_PNPM_SPEC_NOT_SUPPORTED",
            &need
        ));
        assert!(!is_link_materialization_failure(
            "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry.",
            &need
        ));
        assert!(!is_link_materialization_failure(
            "PREINSTALL_ENTRY_FAILED:\ndsh-tauri: PLUGIN_ENTRY_MISSING",
            &need
        ));
        // 含 -4094 但诊断里没有 profile 链接路径：不是本兜底能解的那一类
        assert!(!is_link_materialization_failure(
            "PREINSTALL_FAILED: dsh plugin exited with code -4094: some unrelated output",
            &need
        ));
        assert!(!is_untraceable_link_readback_failure(
            "PREINSTALL_FAILED: dsh plugin exited with code -4094: some unrelated output"
        ));
    }

    /// RedirectionGuard 与杀软拦截的处置不同：前者只能换启动上下文，给排除项建议
    /// 会让用户在一个永远修不好的方向上反复尝试。
    #[test]
    fn link_readback_hint_switches_to_relaunch_guidance_under_redirection_guard() {
        let profile = Path::new("C:\\dsh\\profiles\\desktop");
        let guard_hint = super::link_readback_hint(profile, true);
        assert!(guard_hint.contains("RedirectionGuard"));
        assert!(guard_hint.contains("重新启动"));
        assert!(!guard_hint.contains("排除项"));

        let antivirus_hint = super::link_readback_hint(profile, false);
        assert!(antivirus_hint.contains("排除项"));
        assert!(!antivirus_hint.contains("RedirectionGuard"));
    }

    #[test]
    fn legacy_fallback_target_detection_is_path_component_aware() {
        let base = Path::new("home")
            .join("test")
            .join(".dsh")
            .join("profiles")
            .join("web");
        assert!(is_legacy_profile_fallback_target(
            &base
                .join(".dsh-module-fallback")
                .join("node_modules")
                .join("anymatch"),
        ));
        assert!(!is_legacy_profile_fallback_target(
            &base.join("node_modules").join("anymatch"),
        ));
        assert!(!is_legacy_profile_fallback_target(
            &base.join(".dsh-module-fallback-old").join("anymatch"),
        ));
    }

    #[tokio::test]
    async fn coordinator_coalesces_waiters_and_releases_for_retry() {
        let mut coordinator = EnsureCoordinator::default();
        let (first_id, first_owner, result_tx, first, _, _) = coordinator.start();
        let EnsureSubscription::Running(duplicate) = coordinator.subscribe().unwrap() else {
            panic!("running flight must coalesce running waiters");
        };
        assert_eq!(coordinator.active.as_ref().unwrap().owner, first_owner);
        coordinator.finish(first_id);
        assert!(coordinator.subscribe().is_none());
        result_tx.send(Some(Ok(()))).unwrap();
        assert_eq!(first.borrow().as_ref(), Some(&Ok(())));
        assert_eq!(duplicate.borrow().as_ref(), Some(&Ok(())));

        let (retry_id, _, _, _, _, _) = coordinator.start();
        assert_ne!(retry_id, first_id);
    }

    #[tokio::test]
    async fn cancel_then_immediate_retry_starts_one_fresh_flight() {
        type FlightResultSender = tokio::sync::watch::Sender<Option<Result<(), String>>>;

        let coordinator =
            std::sync::Arc::new(tokio::sync::Mutex::new(EnsureCoordinator::default()));
        let fresh_flight = std::sync::Arc::new(tokio::sync::Mutex::new(
            None::<(u64, ProcessOwner, FlightResultSender)>,
        ));
        let fresh_started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cancelling_subscribers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cancelling_subscribed = std::sync::Arc::new(tokio::sync::Notify::new());

        let (cancelled_id, cancelled_owner, cancelled_tx) = {
            let mut coordinator = coordinator.lock().await;
            let (id, owner, result_tx, _, _, mut cancel_signal) = coordinator.start();
            coordinator.begin_cancel().unwrap();
            assert!(*cancel_signal.borrow_and_update());
            (id, owner, result_tx)
        };

        async fn retry(
            coordinator: std::sync::Arc<tokio::sync::Mutex<EnsureCoordinator>>,
            fresh_flight: std::sync::Arc<
                tokio::sync::Mutex<Option<(u64, ProcessOwner, FlightResultSender)>>,
            >,
            fresh_started: std::sync::Arc<std::sync::atomic::AtomicUsize>,
            cancelling_subscribers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
            cancelling_subscribed: std::sync::Arc<tokio::sync::Notify>,
        ) -> Result<(), String> {
            receive_current_or_next_flight(|| {
                let coordinator = coordinator.clone();
                let fresh_flight = fresh_flight.clone();
                let fresh_started = fresh_started.clone();
                let cancelling_subscribers = cancelling_subscribers.clone();
                let cancelling_subscribed = cancelling_subscribed.clone();
                async move {
                    let mut coordinator = coordinator.lock().await;
                    if let Some(subscription) = coordinator.subscribe() {
                        if matches!(&subscription, EnsureSubscription::Cancelling(_)) {
                            cancelling_subscribers
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            cancelling_subscribed.notify_one();
                        }

                        return subscription;
                    }
                    let (id, owner, result_tx, result_rx, _, _) = coordinator.start();
                    fresh_started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    *fresh_flight.lock().await = Some((id, owner, result_tx));
                    EnsureSubscription::Running(result_rx)
                }
            })
            .await
        }

        let first_retry = tokio::spawn(retry(
            coordinator.clone(),
            fresh_flight.clone(),
            fresh_started.clone(),
            cancelling_subscribers.clone(),
            cancelling_subscribed.clone(),
        ));
        let second_retry = tokio::spawn(retry(
            coordinator.clone(),
            fresh_flight.clone(),
            fresh_started.clone(),
            cancelling_subscribers.clone(),
            cancelling_subscribed.clone(),
        ));

        while cancelling_subscribers.load(std::sync::atomic::Ordering::SeqCst) < 2 {
            cancelling_subscribed.notified().await;
        }
        {
            let mut coordinator = coordinator.lock().await;
            coordinator.finish(cancelled_id);
        }
        cancelled_tx
            .send(Some(Err(
                "INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled".to_string(),
            )))
            .unwrap();

        let (retry_id, retry_owner, retry_tx) = loop {
            if let Some(flight) = fresh_flight.lock().await.take() {
                break flight;
            }
            tokio::task::yield_now().await;
        };
        assert_ne!(retry_owner, cancelled_owner);
        assert_eq!(fresh_started.load(std::sync::atomic::Ordering::SeqCst), 1);

        coordinator.lock().await.finish(retry_id);
        retry_tx.send(Some(Ok(()))).unwrap();
        assert!(first_retry.await.unwrap().is_ok());
        assert!(second_retry.await.unwrap().is_ok());
        assert_eq!(fresh_started.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(coordinator.lock().await.subscribe().is_none());
    }

    #[tokio::test]
    async fn stuck_owner_is_bounded_and_blocks_new_flights_without_hanging_waiters() {
        let released = wait_for_release_with(
            || true,
            std::time::Duration::from_millis(5),
            std::time::Duration::from_millis(1),
        )
        .await;
        assert!(!released);

        let mut coordinator = EnsureCoordinator::default();
        let (id, _, result_tx, mut result, _, _) = coordinator.start();
        let reason = "INTERNAL_PLUGIN_PROCESS_REAP_TIMEOUT: test owner remained active".to_string();
        result_tx.send(Some(Err(reason.clone()))).unwrap();
        coordinator.mark_cleanup_failed(id, reason.clone());

        assert!(matches!(
            coordinator.subscribe(),
            Some(EnsureSubscription::CleanupFailed(error)) if error == reason
        ));
        let outcome = receive_flight_result(&mut result).await.unwrap();
        assert_eq!(outcome, Err(reason));
        assert_eq!(coordinator.next_id, 1);
    }

    /// issue #466：旧版 profile-local fallback 目录不可删（典型：属主是 root）时，
    /// 清理失败只能告警，绝不阻断本轮的插件核对/重装——否则用户看到的是这条
    /// housekeeping 错误，而真正要修的是档案目录权限。
    #[cfg(unix)]
    #[test]
    fn unwritable_fallback_cleanup_is_best_effort() {
        use std::os::unix::fs::PermissionsExt;

        let profile =
            // nosemgrep
            std::env::temp_dir().join(format!("dsh-fallback-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        // 目录结构：profile/.dsh-module-fallback/node_modules/<entry>
        let nested = profile.join(".dsh-module-fallback").join("node_modules");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("anymatch"), b"").unwrap();

        // 去掉 node_modules 的写权限：递归删除其内部条目时 EACCES
        let mut locked = std::fs::metadata(&nested).unwrap().permissions();
        locked.set_mode(0o555);
        std::fs::set_permissions(&nested, locked).unwrap();

        // 以 root 身份运行时权限位不生效（清理会成功，`nested` 已被删除），此时跳过
        // 错误断言，且恢复权限前必须先确认目录还在
        if let Err(error) = remove_legacy_profile_module_fallback(&profile) {
            assert!(
                error.starts_with("INTERNAL_PLUGIN_FALLBACK_REMOVE_FAILED"),
                "{error}"
            );
        }
        // best-effort 包装：无论底层成功与否都不得返回错误或 panic
        remove_legacy_profile_module_fallback_best_effort(&profile);

        if let Ok(metadata) = std::fs::metadata(&nested) {
            let mut open = metadata.permissions();
            open.set_mode(0o755);
            let _ = std::fs::set_permissions(&nested, open);
        }
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn self_contained_bundle_without_dependencies() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("package.json"), br#"{"name":"preset"}"#).unwrap();
        assert!(super::install::is_self_contained_bundle(root.path()));
    }

    #[test]
    fn self_contained_bundle_with_all_deps_bundled() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("package.json"),
            br#"{"name":"preset","dependencies":{"@scope/a":"1.0.0"},"optionalDependencies":{"b":"2.0.0"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.path().join("node_modules/@scope/a")).unwrap();
        std::fs::write(
            root.path().join("node_modules/@scope/a/package.json"),
            br#"{"name":"@scope/a"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.path().join("node_modules/b")).unwrap();
        std::fs::write(
            root.path().join("node_modules/b/package.json"),
            br#"{"name":"b"}"#,
        )
        .unwrap();
        assert!(super::install::is_self_contained_bundle(root.path()));
    }

    #[test]
    fn bundle_with_external_dependency_is_not_self_contained() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("package.json"),
            br#"{"name":"preset","dependencies":{"a":"1.0.0","external":"^3.0.0"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.path().join("node_modules/a")).unwrap();
        assert!(!super::install::is_self_contained_bundle(root.path()));
    }

    #[test]
    fn bundle_with_missing_transitive_dependency_is_not_self_contained() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("package.json"),
            br#"{"name":"preset","dependencies":{"a":"1.0.0"}}"#,
        )
        .unwrap();
        let nested = root.path().join("node_modules/a");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            nested.join("package.json"),
            br#"{"name":"a","dependencies":{"missing-transitive":"2.0.0"}}"#,
        )
        .unwrap();
        assert!(!super::install::is_self_contained_bundle(root.path()));
    }

    fn self_contained_dir(root: &std::path::Path, id: &str) -> std::path::PathBuf {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), br#"{"name":"preset"}"#).unwrap();
        dir
    }

    #[test]
    fn fastpath_materializes_only_when_every_needed_bundle_is_self_contained() {
        let root = tempfile::tempdir().unwrap();
        let good = self_contained_dir(root.path(), "good");
        let bad = root.path().join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(
            bad.join("package.json"),
            br#"{"name":"bad","dependencies":{"external":"1.0.0"}}"#,
        )
        .unwrap();
        let need = vec![
            ("good".to_string(), "good".to_string(), root.path().join("entry/good")),
            ("bad".to_string(), "bad".to_string(), root.path().join("entry/bad")),
        ];
        let resolver = |id: &str| match id {
            "good" => Some(good.clone()),
            "bad" => Some(bad.clone()),
            _ => None,
        };
        let mut calls = 0;
        let ok = super::install::try_self_contained_fastpath(
            root.path(),
            &need[..1],
            resolver,
            |_, _| {
                calls += 1;
                Ok(())
            },
        )
        .unwrap();
        assert!(ok);
        assert_eq!(calls, 1);

        // 混合 need（一个自包含 + 一个含外部依赖）不得走快路径。
        let ok = super::install::try_self_contained_fastpath(
            root.path(),
            &need,
            resolver,
            |_, _| {
                calls += 1;
                Ok(())
            },
        )
        .unwrap();
        assert!(!ok);
        assert_eq!(calls, 1);
    }

    #[test]
    fn fastpath_falls_back_to_pnpm_when_materialization_fails() {
        let root = tempfile::tempdir().unwrap();
        let good = self_contained_dir(root.path(), "good");
        let need = vec![(
            "good".to_string(),
            "good".to_string(),
            root.path().join("entry/good"),
        )];
        let ok = super::install::try_self_contained_fastpath(
            root.path(),
            &need,
            |_| Some(good.clone()),
            |_, _| Err("INTERNAL_PLUGIN_OFFLINE_LINK_FAILED: denied".to_string()),
        )
        .unwrap();
        assert!(!ok);
    }
}
