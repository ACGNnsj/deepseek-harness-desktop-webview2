use super::super::ProbeOutcome;
use super::*;
use crate::config::{ToolTakeoverSetting, ToolchainOverrideSetting};
use crate::service::toolchain::{ProbeOutcome, ToolchainProbe};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
struct FakeProbe {
    node: HashMap<String, ProbeOutcome>,
    npm: HashMap<String, ProbeOutcome>,
    pnpm: HashMap<String, ProbeOutcome>,
    npm_calls: Mutex<usize>,
    pnpm_calls: Mutex<usize>,
}

fn norm(path: &Path) -> String {
    let text = std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

impl FakeProbe {
    fn node_ok(mut self, path: &Path, version: &str) -> Self {
        self.node.insert(norm(path), ProbeOutcome::ok(version.to_string()));
        self
    }

    fn node_outcome(mut self, path: &Path, outcome: ProbeOutcome) -> Self {
        self.node.insert(norm(path), outcome);
        self
    }

    fn npm_ok(mut self, path: &Path, version: &str) -> Self {
        self.npm.insert(norm(path), ProbeOutcome::ok(version.to_string()));
        self
    }

    fn pnpm_ok(mut self, path: &Path, version: &str) -> Self {
        self.pnpm.insert(norm(path), ProbeOutcome::ok(version.to_string()));
        self
    }
}

impl ToolchainProbe for FakeProbe {
    fn node(&self, path: &Path) -> ProbeOutcome {
        self.node
            .get(&norm(path))
            .cloned()
            .unwrap_or_else(|| ProbeOutcome::failed("not configured", None))
    }

    fn npm(&self, _node: Option<&Path>, cli: &Path) -> ProbeOutcome {
        *self.npm_calls.lock().unwrap() += 1;
        self.npm
            .get(&norm(cli))
            .cloned()
            .unwrap_or_else(|| ProbeOutcome::failed("npm probe failed", None))
    }

    fn pnpm(&self, _node: Option<&Path>, entry: &Path, _native: bool) -> ProbeOutcome {
        *self.pnpm_calls.lock().unwrap() += 1;
        self.pnpm
            .get(&norm(entry))
            .cloned()
            .unwrap_or_else(|| ProbeOutcome::failed("pnpm probe failed", None))
    }
}

fn touch(root: &Path, rel: &str) -> PathBuf {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, b"stub").unwrap();
    path
}

fn touch_node(root: &Path, dir: &str) -> PathBuf {
    touch(root, &format!("{dir}/{}", node_file_name()))
}

fn base_inputs(root: &Path) -> ToolchainInputs {
    ToolchainInputs {
        mode: "auto".to_string(),
        package_manager: "auto".to_string(),
        bin_dir: root.join("dsh-bin"),
        path_dirs: vec![root.join("user-bin")],
        home_dir: Some(root.join("home")),
        override_setting: ToolchainOverrideSetting::default(),
        selected: ToolchainOverrideSetting::default(),
        takeover: ToolTakeoverSetting::default(),
        bundled_node: None,
        bundled_npm_cli: None,
        bundled_pnpm_cli: None,
        bundled_node_version: Some("22.22.0".to_string()),
        bundled_npm_version: None,
        bundled_pnpm_version: None,
    }
}

#[test]
fn selection_order_prefers_override_then_user_then_selected_then_bundled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let override_node = touch_node(root, "override");
    let user_node = touch_node(root, "user-bin");
    let selected_node = touch_node(root, "selected");
    let bundled_node = touch_node(root, "bundled");
    let bundled_npm = touch(root, "bundled/node_modules/npm/bin/npm-cli.js");
    let bundled_pnpm = touch(root, "bundled-pnpm/bin/pnpm.cjs");
    let probe = FakeProbe::default()
        .node_ok(&override_node, "22.20.0")
        .node_ok(&user_node, "24.1.0")
        .node_ok(&selected_node, "22.21.0")
        .node_ok(&bundled_node, "22.22.0")
        .npm_ok(&bundled_npm, "10.9.4")
        .pnpm_ok(&bundled_pnpm, "11.7.0");
    let mut inputs = base_inputs(root);
    inputs.bundled_node = Some(bundled_node.clone());
    inputs.bundled_npm_cli = Some(bundled_npm.clone());
    inputs.bundled_pnpm_cli = Some(bundled_pnpm.clone());
    inputs.selected.node = Some(selected_node.to_string_lossy().into_owned());
    inputs.override_setting.node = Some(override_node.to_string_lossy().into_owned());

    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::Override);
    assert_eq!(status.node.path.as_deref().map(Path::new), Some(override_node.as_path()));

    inputs.override_setting.node = None;
    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::UserEnv);
    assert_eq!(status.node.path.as_deref().map(Path::new), Some(user_node.as_path()));

    inputs.path_dirs = vec![root.join("missing-bin")];
    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::UserSelected);
    assert_eq!(
        status.node.path.as_deref().map(Path::new),
        Some(selected_node.as_path())
    );

    inputs.selected.node = None;
    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::Bundled);
    assert_eq!(
        status.node.path.as_deref().map(Path::new),
        Some(bundled_node.as_path())
    );
    assert_eq!(status.npm.source, ToolSource::Bundled);
    assert_eq!(status.pnpm.source, ToolSource::Bundled);
}

#[test]
fn detects_compatible_user_node_and_accompanying_npm() {
    let root = tempfile::tempdir().unwrap();
    let node = touch_node(root.path(), "user-bin");
    let npm = touch(root.path(), "user-bin/node_modules/npm/bin/npm-cli.js");
    let inputs = base_inputs(root.path());
    let probe = FakeProbe::default()
        .node_ok(&node, "24.24.0")
        .npm_ok(&npm, "11.8.0");
    let (found_node, found_npm) = detect_user_toolchain(&inputs, &probe);
    assert_eq!(found_node.map(|(path, _)| path), Some(node.clone()));
    assert_eq!(found_npm.map(|(path, _)| path), Some(npm));

    let no_npm = FakeProbe::default().node_ok(&node, "24.24.0");
    let (found_node, found_npm) = detect_user_toolchain(&inputs, &no_npm);
    assert_eq!(found_node.map(|(path, _)| path), Some(node));
    assert!(found_npm.is_none());
}

#[test]
fn always_bundled_mode_uses_bundled_runtime_even_when_user_env_exists() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let user_node = touch_node(root, "user-bin");
    let bundled_node = touch_node(root, "bundled");
    let bundled_npm = touch(root, "bundled/node_modules/npm/bin/npm-cli.js");
    let bundled_pnpm = touch(root, "bundled-pnpm/bin/pnpm.cjs");
    let probe = FakeProbe::default()
        .node_ok(&user_node, "24.1.0")
        .node_ok(&bundled_node, "22.22.0")
        .npm_ok(&bundled_npm, "10.9.4")
        .pnpm_ok(&bundled_pnpm, "11.7.0");
    let mut inputs = base_inputs(root);
    inputs.mode = "always_bundled".to_string();
    inputs.bundled_node = Some(bundled_node.clone());
    inputs.bundled_npm_cli = Some(bundled_npm.clone());
    inputs.bundled_pnpm_cli = Some(bundled_pnpm.clone());

    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::Bundled);
    assert_eq!(status.node.path.as_deref().map(Path::new), Some(bundled_node.as_path()));
    assert_eq!(status.npm.source, ToolSource::Bundled);
    // 用户安装仍被识别，环境页继续显示系统接管并禁用开关。
    assert!(status.node.user_detected);
    assert!(status.node.takeover_disabled);
    assert!(!status.node.takeover_enabled);
}

#[test]
fn incompatible_user_node_falls_back_to_bundled_and_keeps_details() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let user_node = touch_node(root, "user-bin");
    let bundled_node = touch_node(root, "bundled");
    let bundled_npm = touch(root, "bundled/node_modules/npm/bin/npm-cli.js");
    let probe = FakeProbe::default()
        .node_outcome(
            &user_node,
            ProbeOutcome {
                version: Some("18.20.0".to_string()),
                compatible: false,
                reason: Some("unsupported Node.js version 18.20.0".to_string()),
                stderr: Some("raw node stderr".to_string()),
                electron: false,
            },
        )
        .node_ok(&bundled_node, "22.22.0")
        .npm_ok(&bundled_npm, "10.9.4");
    let mut inputs = base_inputs(root);
    inputs.bundled_node = Some(bundled_node);
    inputs.bundled_npm_cli = Some(bundled_npm);

    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::Bundled);
    assert!(status.node.user_detected);
    assert!(!status.node.takeover_enabled);
    assert!(status.node.takeover_disabled);
    assert!(status.node.candidates_checked.iter().any(|candidate| {
        candidate.path.contains("user-bin") && candidate.reason.contains("18.20.0")
    }));
}

#[test]
fn compatible_user_tool_disables_takeover_switch_and_reports_system_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let user_node = touch_node(root, "user-bin");
    let user_npm = touch(root, "user-bin/node_modules/npm/bin/npm-cli.js");
    let probe = FakeProbe::default()
        .node_ok(&user_node, "24.24.0")
        .npm_ok(&user_npm, "11.21.3");
    let inputs = base_inputs(root);

    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.node.source, ToolSource::UserEnv);
    assert_eq!(status.npm.source, ToolSource::UserEnv);
    assert_eq!(status.npm.path.as_deref().map(Path::new), Some(user_npm.as_path()));
    assert!(status.node.user_detected);
    assert!(status.npm.user_detected);
    assert!(!status.node.takeover_enabled);
    assert!(status.node.takeover_disabled);
    assert_eq!(status.node.takeover_reason.as_deref(), Some("system_takeover"));
    assert!(!status.npm.takeover_enabled);
    assert!(status.npm.takeover_disabled);
}

#[test]
fn npm_cmd_wrapper_without_cli_entry_is_not_accepted_as_user_install() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let user_node = touch_node(root, "user-bin");
    let _npm_wrapper = touch(root, "user-bin/npm.cmd");
    let probe = FakeProbe::default().node_ok(&user_node, "24.24.0");
    let inputs = base_inputs(root);

    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.npm.source, ToolSource::Missing);
    assert!(!status.npm.user_detected);
    assert!(*probe.npm_calls.lock().unwrap() == 0);
    assert!(status.npm.candidates_checked.iter().any(|candidate| {
        candidate.reason.contains("existence is not enough")
    }));
}

#[test]
fn dsh_generated_directory_is_skipped_during_user_detection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let shim_node = touch_node(root, "dsh-bin");
    let probe = FakeProbe::default().node_ok(&shim_node, "24.24.0");
    let mut inputs = base_inputs(root);
    inputs.path_dirs = vec![root.join("dsh-bin")];

    let status = resolve_with_probe(&inputs, &probe);
    assert!(!status.node.user_detected);
    assert_eq!(status.node.source, ToolSource::Missing);
}

#[test]
fn user_pnpm_resolves_global_cli_layout_and_rejects_outdated_major() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let user_node = touch_node(root, "user-bin");
    let pnpm_cli = touch(root, "user-bin/node_modules/pnpm/bin/pnpm.cjs");
    let probe = FakeProbe::default()
        .node_ok(&user_node, "24.24.0")
        .pnpm_ok(&pnpm_cli, "11.7.0");
    let inputs = base_inputs(root);
    let status = resolve_with_probe(&inputs, &probe);
    assert_eq!(status.pnpm.source, ToolSource::UserEnv);
    assert_eq!(status.pnpm.path.as_deref().map(Path::new), Some(pnpm_cli.as_path()));
    assert!(status.pnpm.user_detected);
    assert!(status.pnpm.takeover_disabled);

    let outdated_entry = touch(root, "other/pnpm.cjs");
    let mut outdated_probe = FakeProbe::default().node_ok(&user_node, "24.24.0");
    outdated_probe.pnpm.insert(
        norm(&outdated_entry),
        ProbeOutcome {
            version: Some("9.15.0".to_string()),
            compatible: false,
            reason: Some("pnpm 9.15.0 is below the required major 10".to_string()),
            stderr: None,
            electron: false,
        },
    );
    let mut inputs = base_inputs(root);
    inputs.path_dirs = vec![root.join("other")];
    let status = resolve_with_probe(&inputs, &outdated_probe);
    assert_eq!(status.pnpm.source, ToolSource::Missing);
    assert!(status.pnpm.user_detected);
    assert!(status.pnpm.takeover_disabled);
}

#[test]
fn structured_env_contains_matching_paths_versions_sources_and_compatibility() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let user_node = touch_node(root, "user-bin");
    let user_npm = touch(root, "user-bin/node_modules/npm/bin/npm-cli.js");
    let probe = FakeProbe::default()
        .node_ok(&user_node, "24.24.0")
        .npm_ok(&user_npm, "11.21.3");
    let inputs = base_inputs(root);
    let status = resolve_with_probe(&inputs, &probe);
    let env = status.structured_env();
    assert_eq!(
        env.get("DSH_TOOLCHAIN_NODE").map(Path::new),
        Some(user_node.as_path())
    );
    assert_eq!(
        env.get("DSH_NPM_CLI").map(Path::new),
        Some(user_npm.as_path())
    );
    assert_eq!(env.get("DSH_TOOLCHAIN_NODE_SOURCE").map(String::as_str), Some("user_env"));
    assert_eq!(env.get("DSH_TOOLCHAIN_NODE_VERSION").map(String::as_str), Some("24.24.0"));
    assert_eq!(env.get("DSH_TOOLCHAIN_NODE_COMPATIBLE").map(String::as_str), Some("1"));
    let json: serde_json::Value = serde_json::from_str(env.get("DSH_TOOLCHAIN").unwrap()).unwrap();
    assert_eq!(json["npm"]["version"], "11.21.3");
}
