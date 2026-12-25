use super::*;

#[cfg(test)]
pub(super) mod tests {
    use super::super::*;

    #[test]
    fn half_installed_selection_reports_package_names_instead_of_preset_ids() {
        let targets = vec![InstallTarget {
            id: "preset-id".to_string(),
            name: Some("package-name".to_string()),
            spec: "package-name".to_string(),
        }];
        let before = std::collections::HashSet::from(["other".to_string()]);
        let now =
            std::collections::HashSet::from(["other".to_string(), "package-name".to_string()]);
        assert_eq!(
            half_installed_plugins(&targets, Some(&before), Some(&now)),
            vec!["package-name".to_string()]
        );
    }

    #[test]
    fn half_installed_selection_skips_previously_installed_packages() {
        let targets = vec![InstallTarget {
            id: "preset-id".to_string(),
            name: Some("package-name".to_string()),
            spec: "package-name".to_string(),
        }];
        let installed = std::collections::HashSet::from(["package-name".to_string()]);
        assert!(half_installed_plugins(&targets, Some(&installed), Some(&installed)).is_empty());
    }

    #[test]
    fn half_installed_selection_skips_unreadable_manifests() {
        let targets = vec![InstallTarget {
            id: "preset-id".to_string(),
            name: Some("package-name".to_string()),
            spec: "package-name".to_string(),
        }];
        let installed = std::collections::HashSet::from(["package-name".to_string()]);
        assert!(half_installed_plugins(&targets, None, Some(&installed)).is_empty());
        assert!(half_installed_plugins(&targets, Some(&installed), None).is_empty());
    }

    #[test]
    fn plugin_cli_carrier_is_used_for_directory_and_asar_cores() {
        let node = Path::new("node");
        for bridge in [None, Some(Path::new("asar-native.cjs"))] {
            let args = plugin_cli_carrier_args(&RuntimeCaches::default(), bridge, node);
            let values: Vec<String> = args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let carrier = values
                .iter()
                .position(|arg| arg == "--input-type=module")
                .expect("Desktop carrier must be present for every core layout");
            assert!(
                values
                    .get(carrier + 1)
                    .is_some_and(|arg| arg.starts_with("--eval=")
                        && arg.contains("data:text/javascript;base64,")),
                "Desktop carrier eval entry is missing: {values:?}"
            );
            if let Some(expected_bridge) = bridge {
                let require = values
                    .iter()
                    .position(|arg| arg == "--require")
                    .expect("asar bridge must stay before the carrier");
                assert!(require < carrier);
                assert_eq!(
                    values.get(require + 1).map(String::as_str),
                    expected_bridge.to_str()
                );
            } else {
                assert!(
                    !values.iter().any(|arg| arg == "--require"),
                    "directory core does not need the asar bridge"
                );
            }
        }
    }

    // ---- 本地目录 spec 的安装目标解析 ----

    /// 造一个真实存在的本地插件目录：本地 spec 的解析会 canonicalize，只有落盘
    /// 路径才能覆盖「尾斜杠 / 混用分隔符 / 短名」这些形态。
    fn local_plugin_fixture(
        tag: &str,
        manifest: Option<&str>,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        // nosemgrep
        let base = std::env::temp_dir().join(format!("dsh-local-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("plugin");
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(manifest) = manifest {
            std::fs::write(dir.join("package.json"), manifest).unwrap();
        }
        // `temp_dir()` 在 Windows 上是 8.3 短名（`IUUUUU~1`），而安装 spec 按设计
        // 展开成真实长名——夹具必须站在同一口径上比较。
        let base = dunce::simplified(&std::fs::canonicalize(&base).unwrap()).to_path_buf();
        let dir = base.join("plugin");
        (base, dir)
    }

    #[test]
    fn local_target_emits_link_absolute_spec_and_manifest_name() {
        let (base, dir) = local_plugin_fixture(
            "manifest",
            Some("{\"name\":\"dsh-reverse-skill\",\"version\":\"1.0.2\"}"),
        );

        let target = local_target(std::path::Path::new("./plugin"), &base).unwrap();

        assert_eq!(target.id, "dsh-reverse-skill");
        assert_eq!(target.name.as_deref(), Some("dsh-reverse-skill"));
        assert_eq!(target.spec, format!("link:{}", spec::forward_slashes(&dir)));
        assert!(target.spec.starts_with("link:"));
        assert!(
            !target.spec.contains('\\'),
            "pnpm 只接受正斜杠形态: {}",
            target.spec
        );
        assert!(!target.spec.ends_with('/'));
        assert!(
            std::path::Path::new(target.spec.trim_start_matches("link:")).is_absolute(),
            "相对输入必须绝对化：pnpm 的 cwd 是 dsh 安装目录，不是调用方目录: {}",
            target.spec
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_target_falls_back_to_directory_name_without_manifest() {
        // 无 package.json 时不在这里报错：dsh 会把这类依赖装成普通依赖（非 profile
        // 层），pnpm 的目录名就是唯一可用的标识，也是产物核验要看的目录。
        let (base, dir) = local_plugin_fixture("bare", None);

        let target = local_target(std::path::Path::new("./plugin"), &base).unwrap();

        assert_eq!(target.id, "plugin");
        assert_eq!(target.name.as_deref(), Some("plugin"));
        assert_eq!(target.spec, format!("link:{}", spec::forward_slashes(&dir)));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_target_rejects_missing_directory_before_pnpm_runs() {
        // 目录缺失必须在这里拦下：交给 pnpm 只会得到 ERR_PNPM_LINKED_PKG_DIR_NOT_FOUND
        // 或一个空联接，用户看不出到底哪里不对。
        let (base, _) = local_plugin_fixture("missing", None);

        let err = local_target(std::path::Path::new("./absent"), &base).unwrap_err();

        assert!(err.starts_with("PLUGIN_LOCAL_DIR_MISSING"), "{err}");
        assert!(err.contains("absent"), "错误里要给出解析后的路径: {err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_target_rejects_a_file_path() {
        // 粘贴到文件（而非目录）同样要提前拒绝，否则 pnpm 装出一个没有清单的联接，
        // 产物核验只会报「命令成功但没有产物」这种与真实原因无关的错误。
        let (base, dir) = local_plugin_fixture("file", None);
        let file = dir.join("index.js");
        std::fs::write(&file, "").unwrap();

        let err = local_target(&file, &base).unwrap_err();

        assert!(err.starts_with("PLUGIN_LOCAL_DIR_MISSING"), "{err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_target_honours_absolute_paths_verbatim() {
        // 绝对路径不受 base 影响：用户从别的盘粘过来的插件目录必须指向它自己。
        let (base, _) = local_plugin_fixture("absolute", None);
        let (other_base, other_dir) = local_plugin_fixture("absolute-other", None);

        let target = local_target(&other_dir, &base).unwrap();

        assert_eq!(
            target.spec,
            format!("link:{}", spec::forward_slashes(&other_dir))
        );
        assert_ne!(
            target.spec,
            format!("link:{}", spec::forward_slashes(&base.join("plugin")))
        );

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&other_base);
    }

    #[test]
    fn locked_release_age_exemptions_require_every_blocked_entry_to_be_locked() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-heal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      dshmarket:\n        specifier: ^2.12.0\n        version: 2.12.0\npackages:\n  dshmarket@2.12.0: {}\n  transitive@1.0.0: {}\n  transitive@1.1.0: {}\n  '@scope/pkg@2.0.0(peer@1.0.0)': {}\n  transitive@1.2.0-extra: {}\n  missing@1.0.0suffix: {}\n",
        )
        .unwrap();

        let locked = PolicyBlockedVersion {
            name: "dshmarket".to_string(),
            version: "2.12.0".to_string(),
        };
        let newer = PolicyBlockedVersion {
            name: "dshmarket".to_string(),
            version: "2.13.0".to_string(),
        };
        let absent = PolicyBlockedVersion {
            name: "elsewhere".to_string(),
            version: "1.0.0".to_string(),
        };

        assert_eq!(
            locked_release_age_exemptions(&dir, std::slice::from_ref(&locked)),
            Some(vec!["dshmarket@2.12.0".to_string()])
        );
        let transitive = PolicyBlockedVersion {
            name: "transitive".to_string(),
            version: "1.0.0".to_string(),
        };
        let second = PolicyBlockedVersion {
            name: "transitive".to_string(),
            version: "1.1.0".to_string(),
        };
        let scoped = PolicyBlockedVersion {
            name: "@scope/pkg".to_string(),
            version: "2.0.0".to_string(),
        };
        assert_eq!(
            locked_release_age_exemptions(&dir, &[transitive.clone(), second, scoped]),
            Some(vec![
                "transitive@1.0.0".to_string(),
                "transitive@1.1.0".to_string(),
                "@scope/pkg@2.0.0".to_string()
            ])
        );
        assert_eq!(
            locked_release_age_exemptions(&dir, &[transitive.clone(), newer.clone()]),
            None
        );
        assert_eq!(
            locked_release_age_exemptions(&dir, &[transitive, absent.clone()]),
            None
        );
        for (name, version) in [
            ("transitive", "1.2.0"),
            ("missing", "1.0.0"),
            ("@scope/pkg", "2.1.0"),
        ] {
            assert_eq!(
                locked_release_age_exemptions(
                    &dir,
                    &[PolicyBlockedVersion {
                        name: name.to_string(),
                        version: version.to_string()
                    }]
                ),
                None
            );
        }
        assert_eq!(locked_release_age_exemptions(&dir, &[newer]), None);
        assert_eq!(locked_release_age_exemptions(&dir, &[absent]), None);
        assert_eq!(locked_release_age_exemptions(&dir, &[]), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_output_retains_earlier_retry_diagnostics() {
        let mut output = String::new();
        append_command_output(&mut output, "ERR_PNPM_IGNORED_BUILDS");
        append_command_output(&mut output, "");

        assert_eq!(output, "ERR_PNPM_IGNORED_BUILDS");
    }

    #[test]
    fn transient_fs_failure_detects_uv_unknown_exit_code() {
        assert!(is_transient_fs_install_failure(-4094, ""));
        assert!(is_transient_fs_install_failure(
            -4094,
            "some unrelated output"
        ));
    }

    #[test]
    fn transient_fs_failure_detects_unknown_error_open_message() {
        // 与 issue #264 报告中一致的特征串：Node fs.open 通过刚重建的 junction
        // 读回 package.json 时随机 `UV_UNKNOWN`。
        let output = "[UNKNOWN] unknown error, open 'C:\\Users\\x\\.dsh\\profiles\\web\\node_modules\\dsh-tauri\\package.json'";
        assert!(is_transient_fs_install_failure(1, output));
        // `[unknown]` / `unknown error` 大小写不敏感
        assert!(is_transient_fs_install_failure(
            1,
            &output.to_ascii_lowercase()
        ));
    }

    #[test]
    fn capped_backoff_preserves_zero_and_shift_limit_boundaries() {
        for (retry, base, cap, seconds) in [
            (0, 1, 64, 1),
            (0, 5, 30, 5),
            (3, 5, 30, 20),
            (63, 1, 64, 64),
            (65, 1, 64, 64),
            (65, 5, 30, 30),
        ] {
            assert_eq!(
                capped_backoff(retry, base, cap),
                std::time::Duration::from_secs(seconds),
                "retry={retry}, base={base}, cap={cap}"
            );
        }
    }

    #[test]
    fn transient_fs_retry_delay_uses_exponential_backoff() {
        assert_eq!(
            transient_fs_retry_delay(1),
            std::time::Duration::from_secs(1)
        );
        assert_eq!(
            transient_fs_retry_delay(2),
            std::time::Duration::from_secs(2)
        );
        assert_eq!(
            transient_fs_retry_delay(8),
            std::time::Duration::from_secs(64)
        );
    }

    #[test]
    fn policy_verification_retry_delay_uses_capped_exponential_backoff() {
        assert_eq!(
            policy_verification_retry_delay(1),
            std::time::Duration::from_secs(5)
        );
        assert_eq!(
            policy_verification_retry_delay(2),
            std::time::Duration::from_secs(10)
        );
        assert_eq!(
            policy_verification_retry_delay(4),
            std::time::Duration::from_secs(30)
        );
    }

    #[test]
    fn transient_fs_retry_is_disabled_under_enforced_redirection_guard() {
        let output =
            "[UNKNOWN] unknown error, open 'C:\\dsh\\node_modules\\dsh-tauri\\package.json'";
        assert!(should_retry_transient_fs_failure(0, -4094, output, false));
        assert!(!should_retry_transient_fs_failure(0, -4094, output, true));
        assert!(!should_retry_transient_fs_failure(
            TRANSIENT_FS_RETRIES,
            -4094,
            output,
            false
        ));
    }

    #[test]
    fn transient_fs_retry_skips_successful_exit() {
        assert!(!should_retry_transient_fs_failure(
            0,
            0,
            "[UNKNOWN] unknown error, open 'x'",
            false
        ));
    }

    #[test]
    fn transient_fs_failure_rejects_ordinary_failures() {
        assert!(!is_transient_fs_install_failure(
            1,
            "ERR_PNPM_SPEC_NOT_SUPPORTED"
        ));
        assert!(!is_transient_fs_install_failure(
            254,
            "ENOENT: no such file"
        ));
        assert!(!is_transient_fs_install_failure(
            3,
            "ERR_PNPM_FETCH_404 registry error"
        ));
    }

    #[test]
    fn transient_fs_failure_treats_exit_zero_output_as_transient_detection_only() {
        // 检测函数只看输出特征；是否为「失败」由调用方用 exit_code != 0 判定。
        // 假成功（exit 0）场景交由产物核验分支处理，不会因这里返回真而误重试。
        assert!(is_transient_fs_install_failure(0, "unknown error, open"));
    }

    #[tokio::test]
    async fn sleep_or_cancelled_returns_immediately_when_cancelled() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let wait = sleep_or_cancelled(std::time::Duration::from_secs(30), Some(&rx));
        // 退避远长于测试：只有被取消打断才来得及在这里断言（否则本测试会挂 30 秒）。
        let cancel = async {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let _ = tx.send(true);
        };

        let (cancelled, ()) = tokio::join!(wait, cancel);

        assert!(cancelled);
    }

    #[tokio::test]
    async fn sleep_or_cancelled_waits_out_the_delay_without_a_cancel_signal() {
        let (_tx, rx) = tokio::sync::watch::channel(false);

        // 值一直是 false（未取消）→ 等满退避后返回 false
        assert!(!sleep_or_cancelled(std::time::Duration::from_millis(10), Some(&rx)).await);
        // 没有取消通道（单插件路径传 None）→ 等价于普通 sleep
        assert!(!sleep_or_cancelled(std::time::Duration::from_millis(10), None).await);
    }

    #[tokio::test]
    async fn sleep_or_cancelled_ignores_false_updates_during_the_wait() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let started = std::time::Instant::now();
        // 等待期间两次写入 false：`watch` 的每次写入都会唤醒 `changed()`，若把它当成
        // 「已取消/已结束」，退避会被缩短到 40ms 左右。
        let wait = sleep_or_cancelled(std::time::Duration::from_millis(150), Some(&rx));
        let noise = async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = tx.send(false);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = tx.send(false);
        };

        let (cancelled, ()) = tokio::join!(wait, noise);

        assert!(!cancelled);
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(120),
            "false 唤醒不得缩短退避，实际等了 {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn cancellation_interrupts_pending_compatibility_lookup() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let sender = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let _ = tx.send(true);
        });

        let err = with_cancel(std::future::pending::<()>(), Some(&rx))
            .await
            .unwrap_err();

        assert!(err.starts_with("PLUGIN_OPERATION_CANCELLED:"), "{err}");
        sender.await.unwrap();
    }

    #[tokio::test]
    async fn pre_cancelled_operation_skips_compatibility_lookup() {
        let (_tx, rx) = tokio::sync::watch::channel(true);

        let err = with_cancel(std::future::pending::<()>(), Some(&rx))
            .await
            .unwrap_err();

        assert!(err.starts_with("PLUGIN_OPERATION_CANCELLED:"), "{err}");
    }

    #[tokio::test]
    async fn compatibility_lookup_returns_value_without_cancel_signal() {
        assert_eq!(with_cancel(async { "ok" }, None).await.unwrap(), "ok");
    }
}
