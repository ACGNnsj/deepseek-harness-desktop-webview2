//! 工具链解析的纯逻辑核心：注入路径与探测结果，便于覆盖选择顺序与边界测试。

use super::{
    CandidateCheck, ProbeOutcome, ToolInfo, ToolSource, ToolchainProbe, ToolchainStatus,
    path_is_in_dir, skip_dir,
};
use crate::config::{ToolTakeoverSetting, ToolchainOverrideSetting};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

const MODE_ALWAYS_BUNDLED: &str = "always_bundled";
const MODE_DSH_ONLY_BUNDLED: &str = "dsh_only_bundled";

#[derive(Debug, Clone)]
pub struct ToolchainInputs {
    pub mode: String,
    pub package_manager: String,
    pub bin_dir: PathBuf,
    pub path_dirs: Vec<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub override_setting: ToolchainOverrideSetting,
    pub selected: ToolchainOverrideSetting,
    pub takeover: ToolTakeoverSetting,
    pub bundled_node: Option<PathBuf>,
    pub bundled_npm_cli: Option<PathBuf>,
    pub bundled_pnpm_cli: Option<PathBuf>,
    pub bundled_node_version: Option<String>,
    pub bundled_npm_version: Option<String>,
    pub bundled_pnpm_version: Option<String>,
}

mod detect;
#[cfg(test)]
mod tests;

pub use detect::detect_user_toolchain;
pub(crate) use detect::node_file_name;
use detect::{
    ProbeFailure, bundled_mode, detect_user_node, detect_user_npm, detect_user_pnpm,
    probe_override_node, probe_override_npm, probe_override_pnpm, push_candidate,
};


fn takeover_flags(
    user_detected: bool,
    preferred: bool,
) -> (bool, bool, bool, Option<String>) {
    if user_detected {
        (false, false, true, Some("system_takeover".to_string()))
    } else {
        (preferred, true, false, None)
    }
}

pub fn resolve_with_probe(
    inputs: &ToolchainInputs,
    probe: &dyn ToolchainProbe,
) -> ToolchainStatus {
    let mut node_candidates = Vec::new();
    let (user_node, user_node_present) = detect_user_node(inputs, probe, &mut node_candidates);

    let node_probe_bundled = inputs.bundled_node.as_deref();
    let node_probe_fallback = user_node
        .as_ref()
        .map(|(path, _)| path.as_path())
        .or(node_probe_bundled);
    let mut npm_candidates = Vec::new();
    let (user_npm, user_npm_present) = detect_user_npm(
        inputs,
        probe,
        user_node.as_ref().map(|(path, _)| path.as_path()),
        node_probe_fallback,
        &mut npm_candidates,
    );
    let mut pnpm_candidates = Vec::new();
    let (user_pnpm, user_pnpm_present) = detect_user_pnpm(
        inputs,
        probe,
        node_probe_fallback,
        &mut pnpm_candidates,
    );

    // --- Node 最终解析 ---
    let mut node_failure_reason = None;
    let mut node_stderr = None;
    let mut node: Option<(PathBuf, String, ToolSource)> = None;
    if let Some(override_path) = inputs.override_setting.node.as_deref().map(Path::new) {
        match probe_override_node(override_path, probe, &mut node_candidates) {
            Ok((path, version)) => node = Some((path, version, ToolSource::Override)),
            Err(failure) => {
                node_failure_reason = Some(failure.reason);
                node_stderr = failure.stderr;
            }
        }
    }
    if node.is_none() && bundled_mode(&inputs.mode) {
        if let Some(bundled) = inputs.bundled_node.as_deref() {
            let outcome = probe.bundled_node(bundled);
            push_candidate(&mut node_candidates, bundled, &outcome);
            if outcome.compatible {
                node = Some((
                    bundled.to_path_buf(),
                    outcome
                        .version
                        .or_else(|| inputs.bundled_node_version.clone())
                        .unwrap_or_default(),
                    ToolSource::Bundled,
                ));
            } else if node_failure_reason.is_none() {
                node_failure_reason = outcome.reason;
                node_stderr = outcome.stderr;
            }
        }
    }
    if node.is_none()
        && let Some((path, version)) = &user_node
    {
        node = Some((path.clone(), version.clone(), ToolSource::UserEnv));
    }
    if node.is_none()
        && let Some(selected) = inputs.selected.node.as_deref().map(Path::new)
    {
        match probe_override_node(selected, probe, &mut node_candidates) {
            Ok((path, version)) => node = Some((path, version, ToolSource::UserSelected)),
            Err(failure) => {
                if node_failure_reason.is_none() {
                    node_failure_reason = Some(failure.reason);
                    node_stderr = failure.stderr;
                }
            }
        }
    }
    if node.is_none()
        && let Some(bundled) = inputs.bundled_node.as_deref()
    {
        let outcome = probe.bundled_node(bundled);
        push_candidate(&mut node_candidates, bundled, &outcome);
        if outcome.compatible {
            node = Some((
                bundled.to_path_buf(),
                outcome
                    .version
                    .or_else(|| inputs.bundled_node_version.clone())
                    .unwrap_or_default(),
                ToolSource::Bundled,
            ));
        } else if node_failure_reason.is_none() {
            node_failure_reason = outcome.reason;
            node_stderr = outcome.stderr;
        }
    }

    let selected_node_path = node.as_ref().map(|(path, _, _)| path.as_path());
    let probe_node_for_cli = selected_node_path
        .or_else(|| user_node.as_ref().map(|(path, _)| path.as_path()))
        .or(node_probe_bundled);

    // --- npm 最终解析 ---
    let mut npm_failure_reason = None;
    let mut npm_stderr = None;
    let mut npm: Option<(PathBuf, String, ToolSource)> = None;
    if let Some(override_path) = inputs.override_setting.npm.as_deref().map(Path::new) {
        match probe_override_npm(override_path, probe_node_for_cli, probe, &mut npm_candidates) {
            Ok((path, version)) => npm = Some((path, version, ToolSource::Override)),
            Err(failure) => {
                npm_failure_reason = Some(failure.reason);
                npm_stderr = failure.stderr;
            }
        }
    }
    if npm.is_none() && bundled_mode(&inputs.mode) {
        if let Some(bundled) = inputs.bundled_npm_cli.as_deref() {
            let outcome = probe.npm(probe_node_for_cli, bundled);
            push_candidate(&mut npm_candidates, bundled, &outcome);
            if outcome.compatible {
                npm = Some((
                    bundled.to_path_buf(),
                    outcome
                        .version
                        .or_else(|| inputs.bundled_npm_version.clone())
                        .unwrap_or_default(),
                    ToolSource::Bundled,
                ));
            } else if npm_failure_reason.is_none() {
                npm_failure_reason = outcome.reason;
                npm_stderr = outcome.stderr;
            }
        }
    }
    if npm.is_none()
        && let Some((path, version)) = &user_npm
    {
        npm = Some((path.clone(), version.clone(), ToolSource::UserEnv));
    }
    if npm.is_none()
        && let Some(selected) = inputs.selected.npm.as_deref().map(Path::new)
    {
        match probe_override_npm(selected, probe_node_for_cli, probe, &mut npm_candidates) {
            Ok((path, version)) => npm = Some((path, version, ToolSource::UserSelected)),
            Err(failure) => {
                if npm_failure_reason.is_none() {
                    npm_failure_reason = Some(failure.reason);
                    npm_stderr = failure.stderr;
                }
            }
        }
    }
    if npm.is_none()
        && let Some(bundled) = inputs.bundled_npm_cli.as_deref()
    {
        let outcome = probe.npm(probe_node_for_cli, bundled);
        push_candidate(&mut npm_candidates, bundled, &outcome);
        if outcome.compatible {
            npm = Some((
                bundled.to_path_buf(),
                outcome
                    .version
                    .or_else(|| inputs.bundled_npm_version.clone())
                    .unwrap_or_default(),
                ToolSource::Bundled,
            ));
        } else if npm_failure_reason.is_none() {
            npm_failure_reason = outcome.reason;
            npm_stderr = outcome.stderr;
        }
    }

    // --- pnpm 最终解析 ---
    let mut pnpm_failure_reason = None;
    let mut pnpm_stderr = None;
    let mut pnpm: Option<(PathBuf, String, ToolSource, bool)> = None;
    if let Some(override_path) = inputs.override_setting.pnpm.as_deref().map(Path::new) {
        match probe_override_pnpm(override_path, probe_node_for_cli, probe, &mut pnpm_candidates) {
            Ok((path, version, native)) => {
                pnpm = Some((path, version, ToolSource::Override, native))
            }
            Err(failure) => {
                pnpm_failure_reason = Some(failure.reason);
                pnpm_stderr = failure.stderr;
            }
        }
    }
    if pnpm.is_none() && bundled_mode(&inputs.mode) {
        if let Some(bundled) = inputs.bundled_pnpm_cli.as_deref() {
            let outcome = probe.pnpm(probe_node_for_cli, bundled, false);
            push_candidate(&mut pnpm_candidates, bundled, &outcome);
            if outcome.compatible {
                pnpm = Some((
                    bundled.to_path_buf(),
                    outcome
                        .version
                        .or_else(|| inputs.bundled_pnpm_version.clone())
                        .unwrap_or_default(),
                    ToolSource::Bundled,
                    false,
                ));
            } else if pnpm_failure_reason.is_none() {
                pnpm_failure_reason = outcome.reason;
                pnpm_stderr = outcome.stderr;
            }
        }
    }
    if pnpm.is_none()
        && let Some((path, version, native)) = &user_pnpm
    {
        pnpm = Some((path.clone(), version.clone(), ToolSource::UserEnv, *native));
    }
    if pnpm.is_none()
        && let Some(selected) = inputs.selected.pnpm.as_deref().map(Path::new)
    {
        match probe_override_pnpm(selected, probe_node_for_cli, probe, &mut pnpm_candidates) {
            Ok((path, version, native)) => {
                pnpm = Some((path, version, ToolSource::UserSelected, native))
            }
            Err(failure) => {
                if pnpm_failure_reason.is_none() {
                    pnpm_failure_reason = Some(failure.reason);
                    pnpm_stderr = failure.stderr;
                }
            }
        }
    }
    if pnpm.is_none()
        && let Some(bundled) = inputs.bundled_pnpm_cli.as_deref()
    {
        let outcome = probe.pnpm(probe_node_for_cli, bundled, false);
        push_candidate(&mut pnpm_candidates, bundled, &outcome);
        if outcome.compatible {
            pnpm = Some((
                bundled.to_path_buf(),
                outcome
                    .version
                    .or_else(|| inputs.bundled_pnpm_version.clone())
                    .unwrap_or_default(),
                ToolSource::Bundled,
                false,
            ));
        } else if pnpm_failure_reason.is_none() {
            pnpm_failure_reason = outcome.reason;
            pnpm_stderr = outcome.stderr;
        }
    }

    let node_info = make_tool_info(
        "node",
        node.as_ref()
            .map(|(path, version, source)| (path.as_path(), version.as_str(), *source)),
        selected_node_path.map(|path| path.to_path_buf()),
        inputs.override_setting.node.is_some(),
        user_node_present,
        inputs.takeover.node,
        node_candidates,
        node_failure_reason,
        node_stderr,
    );
    let npm_info = make_tool_info(
        "npm",
        npm.as_ref()
            .map(|(path, version, source)| (path.as_path(), version.as_str(), *source)),
        selected_node_path.map(|path| path.to_path_buf()),
        inputs.override_setting.npm.is_some(),
        user_npm_present,
        inputs.takeover.npm,
        npm_candidates,
        npm_failure_reason,
        npm_stderr,
    );
    let mut pnpm_info = make_tool_info(
        "pnpm",
        pnpm.as_ref()
            .map(|(path, version, source, _)| (path.as_path(), version.as_str(), *source)),
        selected_node_path.map(|path| path.to_path_buf()),
        inputs.override_setting.pnpm.is_some(),
        user_pnpm_present,
        inputs.takeover.pnpm,
        pnpm_candidates,
        pnpm_failure_reason,
        pnpm_stderr,
    );
    pnpm_info.native = pnpm.as_ref().is_some_and(|(_, _, _, native)| *native);

    let node_path = node_info.path.clone();
    let npm_cli = npm_info.path.clone();
    let pnpm_cli = pnpm_info.path.clone();
    let compatible = node_info.compatible && npm_info.compatible && pnpm_info.compatible;

    let mut diagnostics = BTreeMap::new();
    diagnostics.insert("mode".to_string(), inputs.mode.clone());
    diagnostics.insert(
        "node_source".to_string(),
        node_info.source.as_str().to_string(),
    );
    diagnostics.insert(
        "npm_source".to_string(),
        npm_info.source.as_str().to_string(),
    );
    diagnostics.insert(
        "pnpm_source".to_string(),
        pnpm_info.source.as_str().to_string(),
    );
    diagnostics.insert(
        "package_manager".to_string(),
        inputs.package_manager.as_str().to_string(),
    );

    ToolchainStatus {
        mode: inputs.mode.clone(),
        package_manager: inputs.package_manager.clone(),
        override_paths: inputs.override_setting.clone(),
        node: node_info,
        npm: npm_info,
        pnpm: pnpm_info,
        node_path,
        npm_cli,
        pnpm_cli,
        compatible,
        modified_local_commands: false,
        bin_dir: inputs.bin_dir.to_string_lossy().into_owned(),
        cli_link_enabled: false,
        path_registered: false,
        managed_commands: Vec::new(),
        last_applied_at: None,
        migration_diffs: Vec::new(),
        diagnostics,
    }
}

fn make_tool_info(
    tool: &str,
    resolved: Option<(&Path, &str, ToolSource)>,
    node_path: Option<PathBuf>,
    _has_override: bool,
    user_path: Option<PathBuf>,
    takeover_pref: bool,
    candidates: Vec<CandidateCheck>,
    failure_reason: Option<String>,
    stderr: Option<String>,
) -> ToolInfo {
    let (path, version, source) = match resolved {
        Some((path, version, source)) => (
            Some(path.to_string_lossy().into_owned()),
            Some(version.to_string()),
            source,
        ),
        None => (None, None, ToolSource::Missing),
    };
    let user_detected = user_path.is_some();
    let (takeover_enabled, takeover_available, takeover_disabled, takeover_reason) =
        takeover_flags(user_detected, takeover_pref);
    let compatible = source != ToolSource::Missing;
    ToolInfo {
        tool: tool.to_string(),
        path,
        node_path: node_path.map(|path| path.to_string_lossy().into_owned()),
        version,
        source,
        compatible,
        reason: if compatible {
            None
        } else {
            failure_reason.or_else(|| Some("no compatible runtime found".to_string()))
        },
        user_detected,
        user_path: user_path.map(|path| path.to_string_lossy().into_owned()),
        native: false,
        takeover_enabled,
        takeover_available,
        takeover_disabled,
        takeover_reason,
        candidates_checked: candidates,
        stderr,
        last_effective_at: None,
    }
}
