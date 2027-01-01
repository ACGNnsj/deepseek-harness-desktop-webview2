
#[cfg(test)]
pub(super) mod tests {
    use super::super::*;

    const WINDOWS_ARM_ASSET_ROW: &str = r#"<li data-view-component="true" class="Box-row d-flex flex-column flex-md-row">
      <div data-view-component="true" class="d-flex flex-justify-start flex-items-center col-12 col-lg-6">
        <span class="d-flex flex-items-start">
          <a href="/dsh-tauri/deepseek-harness-pkg/releases/download/dsh-0.2.2-rc.1-41838008646/deepseek-harness-pkg-windows-arm64.asar.zip" rel="nofollow" data-turbo="false" class="wb-break-all">
            <span class="text-bold">deepseek-harness-pkg-windows-arm64.asar.zip</span>
          </a>
        </span>
      </div>
      <div data-view-component="true" class="d-flex flex-auto flex-justify-end flex-items-center col-md-6">
        <span data-view-component="true" class="Truncate-text">sha256:25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da</span>
        <clipboard-copy aria-label="Copy to clipboard digest for deepseek-harness-pkg-windows-arm64.asar.zip" value="sha256:25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da"></clipboard-copy>
      </div>
    </li>"#;

    #[test]
    fn digest_does_not_leak_from_next_asset_row() {
        let html = format!(
            r#"<li data-view-component="true" class="Box-row d-flex flex-column flex-md-row">
              <a href="/dsh-tauri/deepseek-harness-pkg/releases/download/dsh-0.2.2-rc.1-41838008646/deepseek-harness-pkg-windows.asar.zip" rel="nofollow" data-turbo="false" class="wb-break-all">
                <span class="text-bold">deepseek-harness-pkg-windows.asar.zip</span>
              </a>
            </li>{WINDOWS_ARM_ASSET_ROW}"#
        );
        assert_eq!(
            parse_digest_from_expanded_assets(&html, "deepseek-harness-pkg-windows.asar.zip"),
            None
        );
    }

    #[test]
    fn digest_matches_windows_arm_asset_row() {
        assert_eq!(
            parse_digest_from_expanded_assets(
                WINDOWS_ARM_ASSET_ROW,
                "deepseek-harness-pkg-windows-arm64.asar.zip"
            )
            .as_deref(),
            Some("sha256:25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da")
        );
    }

    #[test]
    fn atom_rejects_out_of_series_releases() {
        let feed = concat!(
            "<feed>",
            r#"<entry><link href="/x/releases/tag/dsh-0.5.0-123"/></entry>"#,
            r#"<entry><link href="/x/releases/tag/dsh-0.3.0-alpha.0-123"/></entry>"#,
            r#"<entry><link href="/x/releases/tag/dsh-0.2.3-123"/></entry>"#,
            r#"<entry><link href="/x/releases/tag/dsh-0.3.0-rc.4-41838008646"/></entry>"#,
            r#"<entry><link href="/x/releases/tag/dsh-0.4.0-alpha.0-41838008646"/></entry>"#,
            r#"<entry><link href="/x/releases/tag/dsh-0.4.0-rc.1-41838008646"/></entry>"#,
            "</feed>"
        );
        assert_eq!(
            first_non_preview_tag_from_atom(feed).as_deref(),
            Some("dsh-0.4.0-rc.1-41838008646")
        );
    }

    #[test]
    fn release_metadata_rejects_missing_asar_asset() {
        for release in [
            serde_json::json!({"assets": []}),
            serde_json::json!({"assets": [{"name": "deepseek-harness-pkg-windows.zip", "browser_download_url": "https://example.invalid/old.zip"}]}),
            serde_json::json!({"assets": [{"name": "deepseek-harness-pkg-windows.asar.zip"}]}),
        ] {
            let error = release_asset_metadata(
                Some(&release),
                "dsh-0.2.2-rc.1-123",
                "deepseek-harness-pkg-windows.asar.zip",
                true,
            )
            .unwrap_err();
            assert!(error.starts_with("DSH_RELEASE_ASSET_MISSING:"), "{error}");
        }
    }

    #[test]
    fn supported_release_tags_stay_within_the_04_series_from_the_manifest_baseline() {
        let baseline = config::manifest::minimum_dsh_version_bundled()
            .expect("manifest declares engines.dsh.minimum");
        for tag in [
            format!("dsh-{baseline}-123"),
            "dsh-0.4.0-rc.2-45029022450".to_string(),
            "dsh-0.4.0-123".to_string(),
            "dsh-0.4.1-123".to_string(),
            "src-0.4.1+build.1".to_string(),
        ] {
            assert!(supported_release_tag(&tag), "{tag}");
        }
        for tag in [
            "dsh-0.2.3-123",
            "dsh-0.3.0-rc.4-123",
            "dsh-0.3.0-123",
            "dsh-0.3.1-123",
            "dsh-0.4.0-alpha.0-123",
            "dsh-0.4.0-alpha.1-123",
            "dsh-0.4.0-alpha.2-45029022450",
            "dsh-0.5.0-123",
            "dsh-1.0.0-123",
            "invalid",
        ] {
            assert!(!supported_release_tag(tag), "{tag}");
        }
    }

    #[tokio::test]
    async fn tag_download_rejects_unsupported_releases_before_network() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        for tag in [
            "dsh-0.2.3-123",
            "dsh-0.3.0-rc.4-123",
            "dsh-0.3.0-123",
            "dsh-0.4.0-alpha.0-123",
            "dsh-0.5.0-123",
            "invalid",
        ] {
            let error = fetch_dsh_pkg_asset(app.handle(), tag, None).await.unwrap_err();
            assert!(error.starts_with("CORE_APP_UNSUPPORTED:"), "{error}");
            assert!(error.contains(&format!("supported {} core series", crate::service::core::supported_core_series())), "{error}");
        }
    }

    fn latest(tag: &str, commit: &str) -> LatestDshPkg {
        LatestDshPkg {
            tag: tag.to_string(),
            commit: commit.to_string(),
            asset_url: "https://example.invalid/dsh.zip".to_string(),
            digest: Some(format!("sha256:{}", "0".repeat(64))),
        }
    }

    #[test]
    fn atom_fallback_download_url_is_pinned_to_resolved_tag() {
        let tag = "dsh-0.2.2-rc.1-41838008646";
        let expected_name = config::dsh_pkg_asset_name(true).unwrap();
        let (url, digest) = release_asset_metadata(None, tag, &expected_name, true).unwrap();
        assert_eq!(digest, None);
        assert!(url.contains(&format!("/releases/download/{tag}/")));
        assert!(!url.contains("/releases/latest/download/"));
        assert!(
            url.ends_with("deepseek-harness-pkg-windows.asar.zip")
                || url.ends_with("deepseek-harness-pkg-windows-arm64.asar.zip")
                || url.ends_with("deepseek-harness-pkg-linux.asar.zip")
                || url.ends_with("deepseek-harness-pkg-linux-arm64.asar.zip")
                || url.ends_with("deepseek-harness-pkg-macos-arm64.asar.zip")
                || url.ends_with("deepseek-harness-pkg-macos-x64.asar.zip")
        );
    }

    #[test]
    fn commit_fallback_extracts_build_id_from_tag() {
        assert_eq!(
            commit_fallback_from_tag("dsh-0.1.0-rc.8-32331963388"),
            "32331963388"
        );
        // 无 build-id 的 tag 兜底取最后一段，仍为非空稳定标识，避免空 commit 破坏比对
        assert_eq!(commit_fallback_from_tag("dsh-0.2.0"), "0.2.0");
    }

    #[test]
    fn digest_requires_exact_asset_filename() {
        assert_eq!(
            parse_digest_from_expanded_assets(
                WINDOWS_ARM_ASSET_ROW,
                "deepseek-harness-pkg-windows.asar.zip"
            ),
            None
        );
        let signature_row =
            WINDOWS_ARM_ASSET_ROW.replace("windows-arm64.asar.zip", "windows-arm64.asar.zip.asc");
        assert_eq!(
            parse_digest_from_expanded_assets(
                &signature_row,
                "deepseek-harness-pkg-windows-arm64.asar.zip"
            ),
            None
        );
    }

    #[test]
    fn digest_handles_long_utf8_asset_rows() {
        let html = WINDOWS_ARM_ASSET_ROW.replace(
            "<span data-view-component=",
            &format!("{}<span data-view-component=", "中".repeat(1500)),
        );
        assert_eq!(
            parse_digest_from_expanded_assets(&html, "deepseek-harness-pkg-windows-arm64.asar.zip")
                .as_deref(),
            Some("sha256:25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da")
        );
    }

    #[test]
    fn digest_rejects_invalid_hash_lengths() {
        for hash in [
            "abc",
            "25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9daa",
        ] {
            let html = WINDOWS_ARM_ASSET_ROW.replace(
                "25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da",
                hash,
            );
            assert_eq!(
                parse_digest_from_expanded_assets(
                    &html,
                    "deepseek-harness-pkg-windows-arm64.asar.zip"
                ),
                None
            );
        }
    }

    #[test]
    fn release_metadata_selects_windows_arm_asar_url_and_digest() {
        let release = serde_json::json!({"assets": [
            {"name": "deepseek-harness-pkg-windows.asar.zip", "browser_download_url": "https://example.invalid/x64", "digest": "sha256:wrong-platform"},
            {"name": "deepseek-harness-pkg-windows-arm64.asar.zip", "browser_download_url": "https://github.com/dsh-tauri/deepseek-harness-pkg/releases/download/dsh-0.2.2-rc.1-41838008646/deepseek-harness-pkg-windows-arm64.asar.zip", "digest": "sha256:25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da"}
        ]});
        assert_eq!(release_asset_metadata(Some(&release), "dsh-0.2.2-rc.1-41838008646", "deepseek-harness-pkg-windows-arm64.asar.zip", true).unwrap(), (
            "https://github.com/dsh-tauri/deepseek-harness-pkg/releases/download/dsh-0.2.2-rc.1-41838008646/deepseek-harness-pkg-windows-arm64.asar.zip".to_string(),
            Some("sha256:25cc1ab0a88818f30034e9d806d95bd743445eb9ce0e8ac62806ab6b51e6c9da".to_string())
        ));
    }

    #[test]
    fn release_metadata_follows_the_configured_core_format() {
        let release = serde_json::json!({"assets": [
            {"name": "deepseek-harness-pkg-windows.asar.zip", "browser_download_url": "https://example.invalid/asar", "digest": "sha256:asar"},
            {"name": "deepseek-harness-pkg-windows.zip", "browser_download_url": "https://example.invalid/directory", "digest": "sha256:directory"}
        ]});
        let tag = "dsh-0.2.2-rc.1-41838008646";
        assert_eq!(
            release_asset_metadata(Some(&release), tag, "deepseek-harness-pkg-windows.asar.zip", true).unwrap(),
            ("https://example.invalid/asar".to_string(), Some("sha256:asar".to_string()))
        );
        assert_eq!(
            release_asset_metadata(Some(&release), tag, "deepseek-harness-pkg-windows.zip", false).unwrap(),
            (
                "https://example.invalid/directory".to_string(),
                Some("sha256:directory".to_string())
            )
        );
        assert!(
            release_asset_metadata(Some(&release), tag, "deepseek-harness-pkg-windows-arm64.zip", false)
                .unwrap_err()
                .starts_with("DSH_RELEASE_ASSET_MISSING:")
        );
    }

    #[test]
    fn parse_version_from_tag_formats() {
        assert_eq!(
            parse_version_from_tag("dsh-0.1.0-rc.7-32054485373").as_deref(),
            Some("0.1.0-rc.7")
        );
        assert_eq!(
            parse_version_from_tag("dsh-0.1.0-rc.6-31773193667").as_deref(),
            Some("0.1.0-rc.6")
        );
        assert_eq!(parse_version_from_tag("dsh-0.2.0"), None);
        assert_eq!(parse_version_from_tag("0.1.0-rc.7-abc"), None);
        assert_eq!(parse_version_from_tag(""), None);
        assert_eq!(
            parse_version_from_tag("src-0.1.2-alpha.1").as_deref(),
            Some("0.1.2-alpha.1")
        );
        assert_eq!(
            parse_version_from_tag("dsh-src-0.1.2-alpha.1-33260039971").as_deref(),
            Some("0.1.2-alpha.1")
        );
    }

    #[test]
    fn preview_tag_detection_by_version_marker() {
        // 预览标记：preview/beta/alpha/canary/next → 预览版
        assert!(is_preview_tag("dsh-0.2.0-preview.1-32490000001"));
        assert!(is_preview_tag("dsh-0.2.0-beta.1-32490000002"));
        assert!(is_preview_tag("dsh-0.2.0-alpha.2-32490000003"));
        assert!(is_preview_tag("dsh-0.2.0-canary.1-32490000004"));
        assert!(is_preview_tag("dsh-0.2.0-next.3-32490000005"));
        // 已提升为正式发行的预览版本号按稳定版处理（取值同随包清单基线）
        let promoted = promoted_preview_versions()
            .first()
            .expect("manifest declares the promoted baseline");
        assert!(!is_preview_tag(&format!("dsh-{promoted}-41838008646")));
        assert!(is_preview_tag("dsh-0.3.0-alpha.1-41838008646"));
        assert!(is_preview_tag("dsh-0.2.3-alpha.4-47535103983"));
        assert!(is_preview_tag("dsh-0.2.3-alpha.3-46155976809"));
        // rc 不算预览版：pkg 仓库的 rc 发布会正常推送用户更新
        assert!(!is_preview_tag("dsh-0.1.1-rc.2-32485170079"));
        assert!(!is_preview_tag("dsh-0.1.0-rc.8-32342588166"));
        // 正式版 / 无法解析的 tag 均不算预览版
        assert!(!is_preview_tag("dsh-0.2.0-32490000006"));
        assert!(!is_preview_tag("dsh-0.2.0"));
        assert!(!is_preview_tag(""));
    }

    #[test]
    fn release_page_parser_filters_series_preserves_labels_and_deduplicates_links() {
        let html = concat!(
            r#"<a href="/x/releases/tag/dsh-0.4.0-1">Release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.3.0-rc.3-1">Release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.4.0-rc.2-1">Pre-release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.4.0-rc.1-1">Release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.4.0-rc.3-1">Release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.4.0-rc.4-1">Pre-release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.4.0-rc.4-1">same release</a>"#,
            r#"<a href="/x/releases/tag/dsh-0.4.0-rc.5-1">Release</a>"#,
        );
        let releases = parse_release_list_from_html(html);
        assert_eq!(releases.len(), 6);
        assert!(releases.iter().all(|release| release.tag.starts_with("dsh-0.4.")));
        assert_eq!(releases[0].tag, "dsh-0.4.0-1");
        assert!(!releases[0].prerelease);
        assert_eq!(releases[1].tag, "dsh-0.4.0-rc.2-1");
        assert!(releases[1].prerelease);
        assert_eq!(releases[2].tag, "dsh-0.4.0-rc.1-1");
        assert!(!releases[2].prerelease);
        assert_eq!(releases[3].tag, "dsh-0.4.0-rc.3-1");
        assert!(!releases[3].prerelease);
        assert_eq!(releases[4].tag, "dsh-0.4.0-rc.4-1");
        assert!(releases[4].prerelease);
        assert_eq!(releases[5].tag, "dsh-0.4.0-rc.5-1");
        assert!(!releases[5].prerelease);
    }

    #[test]
    fn non_preview_selection_skips_unsupported_tags_and_preview_labels() {
        let releases = [
            ("dsh-0.4.0-rc.1-41838008646", false),
            ("dsh-0.4.0-123", false),
            ("dsh-0.4.0-rc.2-45029022450", true),
            ("dsh-0.3.1-alpha.2-45029022450", false),
            ("dsh-0.3.0-rc.1-41838008646", false),
            ("dsh-0.4.0-rc.3-123", true),
        ]
        .map(|(tag, prerelease)| DshPkgReleaseMeta {
            tag: tag.to_string(),
            prerelease,
        });
        assert_eq!(
            latest_supported_non_preview_tag(&releases),
            Some("dsh-0.4.0-rc.1-41838008646")
        );
        assert_eq!(
            latest_supported_non_preview_tag(&releases[1..2]),
            Some("dsh-0.4.0-123")
        );
        assert_eq!(latest_supported_non_preview_tag(&releases[2..]), None);
        assert_eq!(latest_supported_non_preview_tag(&[]), None);
        // 旧 0.3 系列与低于基线的 0.4 alpha 不进入候选；0.4 rc 非预览标签可推送更新
        assert!(!supported_release_tag("dsh-0.3.1-alpha.2-45029022450"));
        assert!(!supported_release_tag("dsh-0.4.0-alpha.2-123"));
        assert!(supported_release_tag("dsh-0.4.0-rc.1-41838008646"));
        assert_eq!(latest_supported_non_preview_tag(&releases[2..3]), None);
    }

    #[test]
    fn atom_fallback_skips_preview_and_picks_next_non_preview() {
        // 最新条目是预览版 → 必须跳过，取下一条非预览版（rc）
        let feed = concat!(
            "<feed>",
            "<entry><link rel=\"alternate\" href=\"/x/deepseek-harness-pkg/releases/tag/dsh-0.4.0-preview.1-32490000001\"/></entry>",
            "<entry><link rel=\"alternate\" href=\"/x/deepseek-harness-pkg/releases/tag/dsh-0.3.0-rc.1-41838008646\"/></entry>",
            "<entry><link rel=\"alternate\" href=\"/x/deepseek-harness-pkg/releases/tag/dsh-0.4.0-rc.1-41838008646\"/></entry>",
            "</feed>"
        );
        assert_eq!(
            first_non_preview_tag_from_atom(feed).as_deref(),
            Some("dsh-0.4.0-rc.1-41838008646")
        );
        // 全部是预览版 → None（调用方按「无可用 release」处理，不推更新）
        let all_preview = concat!(
            "<feed>",
            "<entry><link rel=\"alternate\" href=\"/x/deepseek-harness-pkg/releases/tag/dsh-0.4.0-preview.1-32490000001\"/></entry>",
            "<entry><link rel=\"alternate\" href=\"/x/deepseek-harness-pkg/releases/tag/dsh-0.4.0-beta.1-32490000002\"/></entry>",
            "</feed>"
        );
        assert_eq!(first_non_preview_tag_from_atom(all_preview), None);
        let old_only = concat!(
            "<feed>",
            "<entry><link rel=\"alternate\" href=\"/x/deepseek-harness-pkg/releases/tag/dsh-0.3.0-rc.1-41838008646\"/></entry>",
            "</feed>"
        );
        assert_eq!(first_non_preview_tag_from_atom(old_only), None);
        // 空 feed → None
        assert_eq!(first_non_preview_tag_from_atom(""), None);
    }

    #[test]
    fn resolve_matching_commit_is_up_to_date() {
        let latest = latest(
            "dsh-0.1.0-rc.7-32054485373",
            "6c659bb2636b3ad396a204c4c6ff110276fa3a09",
        );
        let decision = resolve_update(
            Some("6c659bb2636b3ad396a204c4c6ff110276fa3a09"),
            Some("dsh-0.1.0-rc.7-32054485373"),
            Some("0.1.0-rc.7"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpToDate);
    }

    #[test]
    fn resolve_build_id_record_vs_real_sha_latest_is_up_to_date() {
        // issue #92 现场：限流期安装把 build-id 写进记录，API 恢复后的检查解析出
        // 完整 SHA——同一 release（dsh-0.1.1-rc.2-32485170079）的两种标识互不相等，
        // 必须归一化判定为无更新，而不是每次启动都误报「同版本热修」。
        let latest = latest(
            "dsh-0.1.1-rc.2-32485170079",
            "1eed6dd6c0780000000000000000000000000000",
        );
        let decision = resolve_update(
            Some("32485170079"), // 记录 commit：限流期写入的 build-id
            Some("dsh-0.1.1-rc.2-32485170079"),
            Some("0.1.1-rc.2"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpToDate);
    }

    #[test]
    fn resolve_real_sha_record_vs_build_id_latest_is_up_to_date() {
        // 反向翻转：记录是完整 SHA，本次检查因 API 限流兜底出 build-id。
        // record_tag 与 latest.tag 相同即同一发布，不得误报更新。
        let latest = latest(
            "dsh-0.1.1-rc.2-32485170079",
            "32485170079", // 本次检查限流，commit 兜底为 build-id
        );
        let decision = resolve_update(
            Some("1eed6dd6c0780000000000000000000000000000"), // 记录：完整 SHA
            Some("dsh-0.1.1-rc.2-32485170079"),
            Some("0.1.1-rc.2"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpToDate);
    }

    #[test]
    fn resolve_different_installed_version_is_update() {
        let latest = latest(
            "dsh-0.1.0-rc.7-32054485373",
            "6c659bb2636b3ad396a204c4c6ff110276fa3a09",
        );
        let decision = resolve_update(
            Some("564019027fd9469991aef6e57bb0a96325491c4e"),
            Some("dsh-0.1.0-rc.6-31773193667"),
            Some("0.1.0-rc.6"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }

    #[test]
    fn resolve_same_version_hotfix_is_update() {
        // 记录正确（与文件一致），最新 release 是同版本热修：应提示更新
        let latest = latest(
            "dsh-0.1.0-rc.6-31773193667",
            "564019027fd9469991aef6e57bb0a96325491c4e",
        );
        let decision = resolve_update(
            Some("995e261e117617780dc50db16c70d445255978fd"),
            Some("dsh-0.1.0-rc.6-31762761461"),
            Some("0.1.0-rc.6"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }

    #[test]
    fn resolve_stale_record_behind_files_heals() {
        // 用户现场：记录停留在 rc.6，文件已是 rc.7 → 修正记录、免打扰
        let latest = latest(
            "dsh-0.1.0-rc.7-32054485373",
            "6c659bb2636b3ad396a204c4c6ff110276fa3a09",
        );
        let decision = resolve_update(
            Some("564019027fd9469991aef6e57bb0a96325491c4e"),
            Some("dsh-0.1.0-rc.6-31773193667"),
            Some("0.1.0-rc.7"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::HealUpToDate);
    }

    #[test]
    fn resolve_legacy_record_without_tag_heals_via_tags_lookup() {
        // 老记录没有 tag：反查 tags 列表发现记录版本低于文件版本 → 修正
        let latest = latest(
            "dsh-0.1.0-rc.7-32054485373",
            "6c659bb2636b3ad396a204c4c6ff110276fa3a09",
        );
        let tags = vec![(
            "dsh-0.1.0-rc.6-31773193667".to_string(),
            "564019027fd9469991aef6e57bb0a96325491c4e".to_string(),
        )];
        let decision = resolve_update(
            Some("564019027fd9469991aef6e57bb0a96325491c4e"),
            None,
            Some("0.1.0-rc.7"),
            &latest,
            &tags,
        );
        assert_eq!(decision, UpdateCheck::HealUpToDate);
    }

    #[test]
    fn resolve_legacy_same_version_still_updates() {
        // 老记录无 tag 但反查为同版本热修：仍应提示
        let latest = latest(
            "dsh-0.1.0-rc.6-31773193667",
            "564019027fd9469991aef6e57bb0a96325491c4e",
        );
        let tags = vec![(
            "dsh-0.1.0-rc.6-31762761461".to_string(),
            "995e261e117617780dc50db16c70d445255978fd".to_string(),
        )];
        let decision = resolve_update(
            Some("995e261e117617780dc50db16c70d445255978fd"),
            None,
            Some("0.1.0-rc.6"),
            &latest,
            &tags,
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }

    #[test]
    fn resolve_without_version_metadata_falls_back_to_update() {
        // 最新 tag 无法解析出版本时回退旧行为：记录不一致即提示
        let latest = latest("0.1.0-rc.7", "6c659bb2636b3ad396a204c4c6ff110276fa3a09");
        let decision = resolve_update(
            Some("564019027fd9469991aef6e57bb0a96325491c4e"),
            None,
            Some("0.1.0-rc.7"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }

    #[test]
    fn resolve_rc7_installed_rc8_released_is_update() {
        // 用户现场（已实测真实网络）：已装 rc.7，上游发布 rc.8。仓库 rc 发布会
        // 重打同一 git commit（/commits/{tag} 解析出的 rc.8 commit 与 rc.7 完全相同
        // 6c659bb...），因此 commit 相等不能当作“无更新”——版本号 rc.8 > rc.7
        // 才是有更新。正是这个 commit 相等快路径导致更新提示被吞。
        let latest = latest(
            "dsh-0.1.0-rc.8-32331963388",
            "6c659bb2636b3ad396a204c4c6ff110276fa3a09", // 与已装记录相同 commit
        );
        let decision = resolve_update(
            Some("6c659bb2636b3ad396a204c4c6ff110276fa3a09"), // rc.7 记录
            Some("dsh-0.1.0-rc.7-32054485373"),
            Some("0.1.0-rc.7"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }

    #[test]
    fn resolve_rc9_record_behind_rc10_heals() {
        // 回归（CodeRabbit）：字符串序会把 rc.9 判为大于 rc.10（'9' > '1'），
        // 从而把「记录滞后于 rc.10」误判成同版本热修。语义化比较应识别为滞后。
        let latest = latest(
            "dsh-0.1.0-rc.10-40000000000",
            "aabbccddeeff00112233445566778899aabbccdd",
        );
        let decision = resolve_update(
            Some("112233445566778899aabbccddeeff0011223344"),
            Some("dsh-0.1.0-rc.9-39000000000"),
            Some("0.1.0-rc.10"),
            &latest,
            &[],
        );
        assert_eq!(decision, UpdateCheck::HealUpToDate);
    }

    #[test]
    fn resolve_legacy_tag_match_latest_tag_is_up_to_date() {
        // 回归：record_tag 缺失 + record_commit 为完整 SHA（API 正常时安装写入），
        // 本次检查 API 限流 → latest.commit 兜底成 build-id。两种 commit 形态互不相等，
        // `record_matches_latest_release` 提前判定为不匹配；进入 legacy_tags 反查后
        // 必须再对齐一次 tag（同名即同一发布），不再盲目按「同版本热修」误报更新。
        let latest = latest(
            "dsh-0.1.2-rc.1-33729514615",
            "33729514615", // 限流兜底
        );
        let tags = vec![(
            "dsh-0.1.2-rc.1-33729514615".to_string(),
            "abc123def4567890abcdef1234567890abcdef12".to_string(),
        )];
        let decision = resolve_update(
            Some("abc123def4567890abcdef1234567890abcdef12"),
            None,
            Some("0.1.2-rc.1"),
            &latest,
            &tags,
        );
        assert_eq!(decision, UpdateCheck::UpToDate);
    }

    #[test]
    fn resolve_legacy_tag_older_build_is_still_hotfix_update() {
        // 反向回归：legacy_tags 反查到的是真正的同版本旧 build（不是 latest），
        // 必须仍然报告 UpdateAvailable（hotfix），不能让上面的修复误伤这一支。
        let latest = latest("dsh-0.1.2-rc.1-33729514615", "33729514615");
        let tags = vec![(
            "dsh-0.1.2-rc.1-33600000000".to_string(), // 旧 build，不是 latest
            "11122233344455556666777788899900aaaabbbb".to_string(),
        )];
        let decision = resolve_update(
            Some("11122233344455556666777788899900aaaabbbb"),
            None,
            Some("0.1.2-rc.1"),
            &latest,
            &tags,
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }
    #[test]
    fn resolve_legacy_tag_match_not_first_in_list_is_up_to_date() {
        // 顺序无关：legacy_tags 把匹配项放在末尾，前面的非匹配项不能让 `.find()`
        // 提前截走、必须仍然识别为同一发布。
        let latest = latest("dsh-0.1.2-rc.1-33729514615", "33729514615");
        let tags = vec![
            (
                "unrelated/v0.0.1".to_string(),
                "fff000fff000fff000fff000fff000fff000f0000".to_string(),
            ),
            (
                "dsh-0.1.2-rc.1-33729514615".to_string(),
                "abc123def4567890abcdef1234567890abcdef12".to_string(),
            ),
        ];
        let decision = resolve_update(
            Some("abc123def4567890abcdef1234567890abcdef12"),
            None,
            Some("0.1.2-rc.1"),
            &latest,
            &tags,
        );
        assert_eq!(decision, UpdateCheck::UpToDate);
    }

    #[test]
    fn resolve_legacy_tag_multiple_matches_is_update_available() {
        // 防御：同一 commit 被多个 tag 指向（stable / latest 别名、不同命名规范的
        // 同源 tag），反查不唯一 → 模糊场景，按更新提示以免漏报。
        let latest = latest("dsh-0.1.2-rc.1-33729514615", "33729514615");
        let tags = vec![
            (
                "dsh-0.1.2-rc.1-stable".to_string(),
                "abc123def4567890abcdef1234567890abcdef12".to_string(),
            ),
            (
                "dsh-0.1.2-rc.1-33729514615".to_string(),
                "abc123def4567890abcdef1234567890abcdef12".to_string(),
            ),
        ];
        let decision = resolve_update(
            Some("abc123def4567890abcdef1234567890abcdef12"),
            None,
            Some("0.1.2-rc.1"),
            &latest,
            &tags,
        );
        assert_eq!(decision, UpdateCheck::UpdateAvailable);
    }
}
