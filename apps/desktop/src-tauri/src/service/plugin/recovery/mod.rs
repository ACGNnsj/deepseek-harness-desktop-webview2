//! 插件异常修复（recovery）：启动失败 / 运行期异常时定位问题插件，并提供
//! 「卸除此插件并继续检测」的一键离线修复。
//!
//! 参考 dataelement/dsh-desktop 的插件异常修复模式（PR #94/#96）：
//! - **定位**：从启动日志按错误特征提取插件引用（duplicate route / loader entry /
//!   cannot resolve bundle / no dsh.bundle / slot conflict / failed to import），再
//!   按 profile `package.json` + `node_modules` 归属回配置的根插件——只有拿到确凿
//!   证据才动手，绝不瞎猜（提取见 [`extract`]，归属见 [`ownership`]）。
//! - **卸载**：直接改 profile 清单（`dependencies` + `dsh.profile.bundles`）、删除
//!   `node_modules/<id>`、剥离 `cordis.patch.yml` 中该插件的补丁层、清掉
//!   `pnpm-lock.yaml`（best-effort），保留其它插件与配置（见 [`uninstall`]）。
//!   与 [`super::install`] 走 `dsh plugin` 子进程不同：本模块离线、精准，不需要网络。
//!
//! 卸载成功后由前端 `restart()` 重启并重新检测；若仍有问题，启动失败再次触发
//! 定位，形成「继续检测」循环。
use crate::AppHandle;
use crate::service::workflow::instances::ProfileCtx;

use super::errors;
pub(crate) use super::installed::profile_dir;

pub use dsh_plugin_recovery::{
    PluginRecoveryInfo, is_actionable_plugin_ref, is_core_package,
    is_package_name,
};
pub(crate) use dsh_plugin_recovery::{detect_at, patch_entry_targets};
#[cfg(test)]
pub(crate) use dsh_plugin_recovery::{
    refs_text,
    extract::{
        classify_reason, extract_duplicate_loader_entry, extract_plugin_refs, extract_slot_conflict,
        version_refusals,
    },
    ownership::{resolve_recovery_plugins, version_targets},
    uninstall::{remove_plugin_dir, remove_plugin_from_manifest, strip_cordis_patch_for},
};

/// 定位启动失败的问题插件：给定日志行，返回恢复信息（未定位到则 plugins 为空）。
pub fn detect(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    log_lines: &[String],
) -> PluginRecoveryInfo {
    detect_at(&profile_dir(app_handle, ctx.profile()), &log_lines.join("\n"))
}

/// 修复模式卸载：精准删除指定插件（离线、不破坏其它插件）。
pub fn uninstall(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str) -> Result<(), String> {
    dsh_plugin_recovery::uninstall_at(&profile_dir(app_handle, ctx.profile()), id)?;
    if let Err(e) = errors::clear(app_handle, id) {
        log::warn!("failed to clear plugin error for {id} during recovery: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version_profile() -> tempfile::TempDir {
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(
            profile.path().join("package.json"),
            r#"{"dsh":{"profile":{"bundles":["one","@scope/two","@deepseek-ai/core","missing"]}}}"#,
        )
        .unwrap();
        for name in ["one", "@scope/two", "@deepseek-ai/core", "leaf"] {
            let dir = profile.path().join("node_modules").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = serde_json::json!({
                "name": name, "version": "1.2.3", "dependencies": { "leaf": "*" }
            });
            std::fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        }
        profile
    }

    #[test]
    fn version_refusal_only_targets_exact_installed_roots() {
        let profile = version_profile();
        let versions = [
            "one", "@scope/two", "one", "leaf", "missing", "@deepseek-ai/core",
        ]
        .map(|name| {
            serde_json::json!({"name": name, "version": "1.2.3", "runtime_version": "0.3.0-rc.1"})
        });
        let payload = serde_json::to_string(&versions).unwrap();
        for depth in 0..=2 {
            let prefix = "INTERNAL_PLUGIN_INSTALL_FAILED: ".repeat(depth);
            let log = format!("error: unrelated\n{prefix}PLUGIN_VERSION_INCOMPATIBLE: {payload}");
            let info = detect_at(profile.path(), &log);
            assert_eq!(info.reason, "version_incompatible");
            assert_eq!(info.plugins, ["one", "@scope/two"]);
            assert!(info.raw_error.contains("@scope/two@1.2.3"));
            assert!(info.raw_error.contains("0.3.0-rc.1"));
        }
    }

    #[test]
    fn version_refusal_recognizes_cli_and_profile_diagnostics() {
        let profile = version_profile();
        let message = "Plugin one@1.2.3 is incompatible with dsh 0.3.0-rc.1: requirements {}.";
        for prefix in [
            "",
            "[stderr] dsh: installation rejected: ",
            "dsh: skipping profile bundle \"one\": Error: ",
            "dsh: disabling profile plugin row \"abc\": ",
        ] {
            let log = format!("unrelated error\n{prefix}{message}");
            let info = detect_at(profile.path(), &log);
            assert_eq!(info.plugins, ["one"], "{log}");
            assert_eq!(info.reason, "version_incompatible");
            assert!(info.raw_error.contains("one@1.2.3"));
        }
    }

    #[test]
    fn version_refusal_rejects_unsafe_or_unrelated_targets() {
        let profile = version_profile();
        for log in [
            "warning about Plugin one@1.2.3 is incompatible with dsh 0.3.0: requirements {}.",
            "Plugin one@9.9.9 is incompatible with dsh 0.3.0: requirements {}.",
            "Plugin one@1.2.3 is incompatible with dsh 0.3.0\nPlugin one@9.9.9 is incompatible with dsh 0.3.0",
            "Plugin one@1.2.3 is incompatible with dsh 0.3.0: Exact-version exemption: active.",
            "Plugin leaf@1.2.3 is incompatible with dsh 0.3.0: peerDependencies {}.",
            "dsh: skipping profile bundle \"other\": Error: Plugin one@1.2.3 is incompatible with dsh 0.3.0: requirements {}.",
            r#"PLUGIN_VERSION_INCOMPATIBLE: [{"name":"one","version":"1.2.3"}]"#,
            r#"PLUGIN_VERSION_INCOMPATIBLE: [{"name":"one","version":"1.2.3","runtime_version":"unknown"}]"#,
            r#"example PLUGIN_VERSION_INCOMPATIBLE: [{"name":"one","version":"1.2.3","runtime_version":"0.3.0"}]"#,
        ] {
            assert!(detect_at(profile.path(), log).plugins.is_empty(), "{log}");
        }
    }

    #[test]
    fn core_package_predicate_preserves_exact_prefix_boundary() {
        for (name, expected) in [
            ("@deepseek-ai/pkg", true),
            ("@deepseek-ai/", true),
            ("@deepseek-ai", false),
            ("@deepseek-ai-extra/pkg", false),
            (" @deepseek-ai/pkg", false),
            ("@Deepseek-ai/pkg", false),
            ("dshmarket", false),
            ("", false),
        ] {
            assert_eq!(is_core_package(name), expected, "{name}");
        }
    }

    #[test]
    fn package_name_validation() {
        assert!(is_package_name("dshmarket"));
        assert!(is_package_name("@scope/pkg"));
        assert!(is_package_name("dsh-better-sidebar"));
        assert!(!is_package_name(""));
        assert!(!is_package_name("has space"));
        assert!(!is_package_name("with:colon"));
        assert!(!is_package_name("@bare"));
        assert!(!is_package_name("foo/../../target"));
        assert!(!is_package_name("@scope/../../target"));
        assert!(!is_package_name("@scope/pkg/extra"));
        assert!(!is_package_name(r"foo\..\target"));
        assert!(!is_package_name(r"@scope\pkg"));
        assert!(!is_package_name("@scope/@pkg"));
        assert!(!is_package_name("@scope/.."));
        assert!(!is_package_name("@scope/."));
        assert!(!is_package_name(".pnpm"));
        assert!(!is_package_name(".hidden"));
        assert!(!is_package_name("foo."));
        assert!(!is_package_name("@.scope/pkg"));
        assert!(!is_package_name("@scope/.hidden"));
        assert!(!is_package_name("@scope/foo."));
        assert!(is_package_name("foo.bar"));
        assert!(is_package_name("@scope/pkg.name"));
        // dshmarket 是第三方市场插件，可卸载（不应被当作核心保护包）
        assert!(is_actionable_plugin_ref("dshmarket"));
        assert!(is_actionable_plugin_ref("dsh-better-sidebar"));
    }

    #[test]
    fn official_packages_remain_non_actionable() {
        assert!(is_package_name("@deepseek-ai/dsh-base"));
        assert!(is_package_name("@deepseek-ai/dsh-client-ui-chat"));
        assert!(!is_actionable_plugin_ref("@deepseek-ai/dsh-base"));
        assert!(!is_actionable_plugin_ref("@deepseek-ai/dsh-client-ui-chat"));
    }

    #[test]
    fn recovery_info_serializes_camel_case_fields() {
        let info = PluginRecoveryInfo {
            plugins: vec!["dsh-tauri".to_string()],
            reason: "load_failed".to_string(),
            detail: String::new(),
            raw_error: "failed to apply loader entry 644301cc (dsh-tauri)".to_string(),
        };
        let json = serde_json::to_value(&info).expect("serialize recovery info");

        assert_eq!(
            json["rawError"],
            "failed to apply loader entry 644301cc (dsh-tauri)"
        );
        assert_eq!(json["plugins"][0], "dsh-tauri");
        assert_eq!(json["reason"], "load_failed");
        // 前端只认 camelCase：snake_case 字段一旦出现，修复界面的原始错误将被静默丢弃
        assert!(json.get("raw_error").is_none());
    }
}
