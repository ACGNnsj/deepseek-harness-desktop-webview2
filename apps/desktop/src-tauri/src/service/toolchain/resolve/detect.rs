use super::super::{CandidateCheck, ProbeOutcome, ToolchainProbe, path_is_in_dir, skip_dir};
use super::{MODE_ALWAYS_BUNDLED, MODE_DSH_ONLY_BUNDLED, ToolchainInputs};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub(super) fn push_candidate(
    list: &mut Vec<CandidateCheck>,
    path: &Path,
    outcome: &ProbeOutcome,
) {
    let reason = if outcome.compatible {
        format!(
            "compatible {}",
            outcome.version.as_deref().unwrap_or("(unknown)")
        )
    } else {
        outcome
            .reason
            .clone()
            .unwrap_or_else(|| "incompatible".to_string())
    };
    list.push(CandidateCheck {
        path: path.to_string_lossy().into_owned(),
        reason,
    });
}

pub(crate) fn node_file_name() -> &'static str {
    if cfg!(windows) {
        "node.exe"
    } else {
        "node"
    }
}

fn is_wrapper_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "cmd" | "bat" | "ps1"))
}

pub(super) fn detect_user_node(
    inputs: &ToolchainInputs,
    probe: &dyn ToolchainProbe,
    candidates: &mut Vec<CandidateCheck>,
) -> (Option<(PathBuf, String)>, Option<PathBuf>) {
    let mut present: Option<PathBuf> = None;
    for dir in &inputs.path_dirs {
        if skip_dir(dir, &inputs.bin_dir) {
            continue;
        }
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.clone());
        let candidate = dir.join(node_file_name());
        if !candidate.is_file() {
            continue;
        }
        if crate::service::cli::is_generated_shim(&candidate) {
            candidates.push(CandidateCheck {
                path: candidate.to_string_lossy().into_owned(),
                reason: "generated DSH shim skipped".to_string(),
            });
            continue;
        }
        let outcome = probe.node(&candidate);
        if !outcome.electron && present.is_none() {
            present = Some(candidate.clone());
        }
        push_candidate(candidates, &candidate, &outcome);
        if outcome.compatible {
            present = Some(candidate.clone());
            return (
                Some((candidate, outcome.version.unwrap_or_default())),
                present,
            );
        }
    }
    (None, present)
}

fn npm_candidates_for_dir(dir: &Path) -> Vec<PathBuf> {
    vec![
        dir.join("node_modules").join("npm").join("bin").join("npm-cli.js"),
        dir.join("lib").join("node_modules").join("npm").join("bin").join("npm-cli.js"),
        dir.join("..").join("lib").join("node_modules").join("npm").join("bin").join("npm-cli.js"),
        dir.join("..").join("node_modules").join("npm").join("bin").join("npm-cli.js"),
    ]
}

pub(super) fn detect_user_npm(
    inputs: &ToolchainInputs,
    probe: &dyn ToolchainProbe,
    user_node: Option<&Path>,
    probe_node: Option<&Path>,
    candidates: &mut Vec<CandidateCheck>,
) -> (Option<(PathBuf, String)>, Option<PathBuf>) {
    let mut present: Option<PathBuf> = None;
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(node) = user_node
        && let Some(parent) = node.parent()
    {
        dirs.push(parent.to_path_buf());
    }
    for dir in &inputs.path_dirs {
        if skip_dir(dir, &inputs.bin_dir) {
            continue;
        }
        dirs.push(std::path::absolute(dir).unwrap_or_else(|_| dir.clone()));
    }
    let mut seen = HashSet::new();
    for dir in dirs {
        let mut saw_wrapper = false;
        for name in ["npm.cmd", "npm.exe", "npm.bat", "npm"] {
            if dir.join(name).is_file() {
                saw_wrapper = true;
                break;
            }
        }
        for candidate in npm_candidates_for_dir(&dir) {
            let key = candidate.to_string_lossy().to_ascii_lowercase();
            if !seen.insert(key) {
                continue;
            }
            if !candidate.is_file() || crate::service::cli::is_generated_shim(&candidate) {
                continue;
            }
            let outcome = probe.npm(probe_node, &candidate);
            push_candidate(candidates, &candidate, &outcome);
            if outcome.version.is_some() && present.is_none() {
                present = Some(candidate.clone());
            }
            if outcome.compatible {
                present = Some(candidate.clone());
                return (
                    Some((candidate, outcome.version.unwrap_or_default())),
                    present,
                );
            }
        }
        if saw_wrapper {
            candidates.push(CandidateCheck {
                path: dir.join("npm").to_string_lossy().into_owned(),
                reason: "wrapper has no resolvable npm-cli.js (existence is not enough)".to_string(),
            });
        }
    }
    (None, present)
}

fn windows_extra_dirs(dirs: &mut Vec<PathBuf>) {
    if !cfg!(windows) {
        return;
    }
    let mut append = |dir: PathBuf| {
        if dir.is_absolute() && !dirs.iter().any(|existing| existing == &dir) {
            dirs.push(dir);
        }
    };
    if let Some(appdata) = std::env::var_os("APPDATA") {
        append(PathBuf::from(appdata).join("npm"));
    }
    for variable in ["PNPM_HOME", "NPM_CONFIG_PREFIX", "npm_config_prefix"] {
        if let Some(value) = std::env::var_os(variable) {
            append(PathBuf::from(value));
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        append(PathBuf::from(local_app_data).join("pnpm"));
    }
}

fn unix_mise_dirs(dirs: &mut Vec<PathBuf>, home: Option<&Path>) {
    if cfg!(windows) {
        return;
    }
    let mise_data = std::env::var_os("MISE_DATA_DIR").map(PathBuf::from);
    let xdg_data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let candidates = [
        mise_data.map(|path| path.join("shims")),
        xdg_data.map(|path| path.join("mise/shims")),
        home.map(|path| path.join(".local/share/mise/shims")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_absolute() && !dirs.iter().any(|existing| existing == &candidate) {
            dirs.push(candidate);
        }
    }
}

fn pnpm_candidates_for_dir(dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut candidates = vec![
        (
            dir.join("node_modules").join("pnpm").join("bin").join("pnpm.cjs"),
            false,
        ),
        (
            dir.join("..").join("lib").join("node_modules").join("pnpm").join("bin").join("pnpm.cjs"),
            false,
        ),
        (
            dir.join("..").join("node_modules").join("pnpm").join("bin").join("pnpm.cjs"),
            false,
        ),
        (dir.join("pnpm.cjs"), false),
        (dir.join("bin").join("pnpm.cjs"), false),
    ];
    if cfg!(windows) {
        candidates.push((dir.join("pnpm.exe"), true));
    } else {
        candidates.push((dir.join("pnpm"), true));
    }
    candidates
}

pub(super) fn detect_user_pnpm(
    inputs: &ToolchainInputs,
    probe: &dyn ToolchainProbe,
    probe_node: Option<&Path>,
    candidates: &mut Vec<CandidateCheck>,
) -> (Option<(PathBuf, String, bool)>, Option<PathBuf>) {
    let mut present: Option<PathBuf> = None;
    let mut dirs = Vec::new();
    for dir in &inputs.path_dirs {
        if skip_dir(dir, &inputs.bin_dir) {
            continue;
        }
        dirs.push(std::path::absolute(dir).unwrap_or_else(|_| dir.clone()));
    }
    windows_extra_dirs(&mut dirs);
    unix_mise_dirs(&mut dirs, inputs.home_dir.as_deref());

    let mut seen = HashSet::new();
    for dir in dirs {
        if path_is_in_dir(&dir, &inputs.bin_dir) {
            continue;
        }
        let mut saw_wrapper = false;
        if cfg!(windows) {
            saw_wrapper = dir.join("pnpm.cmd").is_file() || dir.join("pnpm.bat").is_file();
        }
        for (candidate, native) in pnpm_candidates_for_dir(&dir) {
            let key = candidate.to_string_lossy().to_ascii_lowercase();
            if !seen.insert(key) {
                continue;
            }
            if !candidate.is_file() || crate::service::cli::is_generated_shim(&candidate) {
                continue;
            }
            if !native && is_wrapper_extension(&candidate) {
                continue;
            }
            let outcome = probe.pnpm(probe_node, &candidate, native);
            push_candidate(candidates, &candidate, &outcome);
            if outcome.version.is_some() && present.is_none() {
                present = Some(candidate.clone());
            }
            if outcome.compatible {
                present = Some(candidate.clone());
                return (
                    Some((candidate, outcome.version.unwrap_or_default(), native)),
                    present,
                );
            }
        }
        if saw_wrapper {
            candidates.push(CandidateCheck {
                path: dir.join("pnpm.cmd").to_string_lossy().into_owned(),
                reason: "wrapper has no resolvable pnpm entry (existence is not enough)"
                    .to_string(),
            });
        }
    }
    (None, present)
}

pub(super) struct ProbeFailure {
    pub(super) reason: String,
    pub(super) stderr: Option<String>,
}

pub(super) fn probe_override_node(
    path: &Path,
    probe: &dyn ToolchainProbe,
    candidates: &mut Vec<CandidateCheck>,
) -> Result<(PathBuf, String), ProbeFailure> {
    if !path.is_file() {
        return Err(ProbeFailure {
            reason: format!("override node not found: {}", path.display()),
            stderr: None,
        });
    }
    let outcome = probe.node(path);
    push_candidate(candidates, path, &outcome);
    if outcome.compatible {
        Ok((
            path.to_path_buf(),
            outcome.version.unwrap_or_default(),
        ))
    } else {
        Err(ProbeFailure {
            reason: outcome
                .reason
                .unwrap_or_else(|| "incompatible override node".to_string()),
            stderr: outcome.stderr,
        })
    }
}

pub(super) fn probe_override_npm(
    path: &Path,
    node: Option<&Path>,
    probe: &dyn ToolchainProbe,
    candidates: &mut Vec<CandidateCheck>,
) -> Result<(PathBuf, String), ProbeFailure> {
    if is_wrapper_extension(path) {
        return Err(ProbeFailure {
            reason: "override npm must be the npm CLI entry, not a .cmd wrapper".to_string(),
            stderr: None,
        });
    }
    if !path.is_file() {
        return Err(ProbeFailure {
            reason: format!("override npm cli not found: {}", path.display()),
            stderr: None,
        });
    }
    let outcome = probe.npm(node, path);
    push_candidate(candidates, path, &outcome);
    if outcome.compatible {
        Ok((path.to_path_buf(), outcome.version.unwrap_or_default()))
    } else {
        Err(ProbeFailure {
            reason: outcome
                .reason
                .unwrap_or_else(|| "incompatible override npm".to_string()),
            stderr: outcome.stderr,
        })
    }
}

pub(super) fn probe_override_pnpm(
    path: &Path,
    node: Option<&Path>,
    probe: &dyn ToolchainProbe,
    candidates: &mut Vec<CandidateCheck>,
) -> Result<(PathBuf, String, bool), ProbeFailure> {
    if is_wrapper_extension(path) {
        return Err(ProbeFailure {
            reason: "override pnpm must be the pnpm CLI entry, not a .cmd wrapper".to_string(),
            stderr: None,
        });
    }
    if !path.is_file() {
        return Err(ProbeFailure {
            reason: format!("override pnpm entry not found: {}", path.display()),
            stderr: None,
        });
    }
    let native = !path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "cjs" | "js" | "mjs"));
    let outcome = probe.pnpm(node, path, native);
    push_candidate(candidates, path, &outcome);
    if outcome.compatible {
        Ok((path.to_path_buf(), outcome.version.unwrap_or_default(), native))
    } else {
        Err(ProbeFailure {
            reason: outcome
                .reason
                .unwrap_or_else(|| "incompatible override pnpm".to_string()),
            stderr: outcome.stderr,
        })
    }
}

pub(super) fn bundled_mode(mode: &str) -> bool {
    matches!(mode, MODE_ALWAYS_BUNDLED | MODE_DSH_ONLY_BUNDLED)
}

/// 只探测真实用户 PATH：不读取覆盖/选定/模式，返回兼容的用户 Node 与伴随 npm CLI。
pub fn detect_user_toolchain(
    inputs: &ToolchainInputs,
    probe: &dyn ToolchainProbe,
) -> (
    Option<(PathBuf, String)>,
    Option<(PathBuf, String)>,
) {
    let mut node_candidates = Vec::new();
    let (user_node, _) = detect_user_node(inputs, probe, &mut node_candidates);
    let mut npm_candidates = Vec::new();
    let (user_npm, _) = detect_user_npm(
        inputs,
        probe,
        user_node.as_ref().map(|(path, _)| path.as_path()),
        user_node
            .as_ref()
            .map(|(path, _)| path.as_path())
            .or(inputs.bundled_node.as_deref()),
        &mut npm_candidates,
    );
    (user_node, user_npm)
}
