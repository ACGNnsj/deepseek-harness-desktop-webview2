use super::*;

/// 解析 `pnpm-workspace.yaml` 文本，并把「多文档」形态归一化成单个映射文档。
///
/// pnpm（js-yaml `load`）与 serde_yaml_ng 都只接受**单文档** YAML：pnpm 报
/// `expected a single document in the stream, but found more`，serde_yaml_ng 报
/// `deserializing from YAML containing more than one document is not supported`。
/// 手工编辑或工具拼接留下的 `---` 分隔符会让 `dsh plugin` 与档案策略注入同时失败，
/// 而失败阶段是「Plugin installation」，报错又不含路径，很难定位到是哪个文件
/// （issue #526）。
///
/// 多文档在这里没有额外语义（也没有可合并的键冲突规则），因此按顺序合并成一个映射
/// 文档（后者覆盖前者同名键），并标记「需要回写」让调用方把归一化结果落盘——这样
/// 文件会自愈成 pnpm 也能读的单文档。非映射文档（list/scalar）无法安全合并，保留
/// 原始解析错误交给调用方诊断。
pub(crate) fn parse_workspace_document(content: &str) -> Result<(Value, bool), String> {
    match serde_yaml_ng::from_str::<Value>(content) {
        Ok(value) => Ok((value, false)),
        Err(single_err) => {
            // 单文档解析失败：区分「多文档」（可自愈）与「真语法错误」（保持报错）。
            let mut documents = Vec::new();
            for document in serde_yaml_ng::Deserializer::from_str(content) {
                match Value::deserialize(document) {
                    Ok(value) => documents.push(value),
                    // 任一份文档本身不合法 → 原始错误更准确，不带病归一化。
                    Err(_) => return Err(single_err.to_string()),
                }
            }
            if documents.len() < 2 {
                return Err(single_err.to_string());
            }
            let mut merged = Mapping::new();
            for document in documents {
                // 非映射文档无法安全合并：原始解析错误更准确，交调用方诊断。
                let Some(mapping) = document.as_mapping() else {
                    return Err(single_err.to_string());
                };
                for (key, value) in mapping {
                    merged.insert(key.clone(), value.clone());
                }
            }
            Ok((Value::Mapping(merged), true))
        }
    }
}

/// 保证档案具备桌面端预设所需的发布时长策略豁免（见 [`PROFILE_MINIMUM_RELEASE_AGE_EXCLUDES`]）。
pub(crate) fn ensure_profile_pnpm_policy(
    app_handle: &AppHandle,
    profile: &str,
) -> Result<(), String> {
    let entries: Vec<String> = PROFILE_MINIMUM_RELEASE_AGE_EXCLUDES
        .iter()
        .map(|package| (*package).to_string())
        .collect();
    release_age_excludes_at(&profile_dir_of(app_handle, profile), &entries)
}

/// 档案的 `minimumReleaseAgeExclude` 里是否已经有这个精确 `包名@版本`。
///
/// 用来区分「升级没落地」的两种成因：已经授权过这个版本还是不动，说明瓶颈不是发布时长
/// 策略（而是档案把来源钉死），界面就不该再提供「授权」这个没用的动作。档案缺失或读不出
/// 来时返回 false（宁可多给一次授权机会，也不替用户判定成钉死）。
pub(crate) fn profile_release_age_excluded(
    app_handle: &AppHandle,
    entry: &str,
    profile: &str,
) -> bool {
    let path = profile_dir_of(app_handle, profile).join("pnpm-workspace.yaml");
    let Ok(content) = fs::read_to_string(&path) else {
        return false;
    };
    let Ok((document, _)) = parse_workspace_document(&content) else {
        return false;
    };
    let Some(sequence) = document
        .as_mapping()
        .and_then(|mapping| mapping.get(Value::String("minimumReleaseAgeExclude".to_string())))
        .and_then(|value| value.as_sequence())
    else {
        return false;
    };
    release_age_excluded(sequence, entry)
}

pub(super) fn release_age_package(entry: &str) -> Option<(&str, &str)> {
    static NAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?:@[a-zA-Z0-9._-]+/)?[a-zA-Z0-9._-]+$").unwrap()
    });
    let (name, versions) = entry.rsplit_once('@')?;
    (NAME.is_match(name) && versions.split("||").all(|part| !part.trim().is_empty()))
        .then_some((name, versions))
}

pub(super) fn release_age_excluded(sequence: &[Value], entry: &str) -> bool {
    let Some((name, version)) = release_age_package(entry) else {
        return false;
    };
    sequence.iter().filter_map(Value::as_str).any(|item| {
        release_age_package(item).is_some_and(|(package, versions)| {
            package == name && versions.split("||").any(|part| part.trim() == version)
        })
    })
}

pub(super) fn normalize_release_age_excludes(sequence: &[Value]) -> Vec<Value> {
    let mut result = Vec::with_capacity(sequence.len());
    let mut packages = std::collections::HashMap::<String, usize>::new();
    for item in sequence {
        let Some((name, versions)) = item.as_str().and_then(release_age_package) else {
            if !result.contains(item) {
                result.push(item.clone());
            }
            continue;
        };
        let index = *packages.entry(name.to_string()).or_insert_with(|| {
            result.push(Value::String(format!("{name}@")));
            result.len() - 1
        });
        let value = result[index].as_str().unwrap();
        let mut merged: Vec<&str> = value[name.len() + 1..]
            .split("||")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        for version in versions.split("||").map(str::trim) {
            if !merged.contains(&version) {
                merged.push(version);
            }
        }
        result[index] = Value::String(format!("{name}@{}", merged.join(" || ")));
    }
    result
}

pub(crate) fn allow_profile_release_age(
    profile: &str,
    app_handle: &AppHandle,
    entries: &[String],
    expected_profile: Option<&str>,
) -> Result<(), String> {
    if entries.is_empty() {
        return Err("PROFILE_RELEASE_AGE_EMPTY: no release-age exemption to record".to_string());
    }
    if expected_profile.is_some_and(|expected| expected != profile) {
        return Err(
            "PROFILE_RELEASE_AGE_CHANGED: active profile changed before authorization".to_string(),
        );
    }
    release_age_excludes_at(&profile_dir_of(app_handle, profile), entries)
}

/// 把 `entries` 并入**指定档案目录** `pnpm-workspace.yaml` 的 `minimumReleaseAgeExclude`
/// （按需落盘）。
///
/// 收目录而不是 `AppHandle`：调用方可能持有「操作开始时捕获」的档案路径，半途用户切了
/// 当前档案时，写入不能被改道到新档案（档案迁移即如此）。
pub(crate) fn release_age_excludes_at(dir: &Path, entries: &[String]) -> Result<(), String> {
    let path = dir.join("pnpm-workspace.yaml");
    let existing = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            PROFILE_PNPM_WORKSPACE.to_string()
        }
        Err(error) => return Err(format!("PROFILE_WORKSPACE_READ: {error}")),
    };
    // 错误里带上文件路径：issue #526 的报错只有解析错误文本，用户无从知道要修哪个文件。
    let (mut document, normalized) = parse_workspace_document(&existing)
        .map_err(|e| format!("PROFILE_WORKSPACE_INVALID_YAML: {}: {e}", path.display()))?;
    if normalized {
        log::warn!(
            "PROFILE_WORKSPACE_MULTI_DOCUMENT: normalized {} to a single YAML document",
            path.display()
        );
    }
    let mapping = document.as_mapping_mut().ok_or_else(|| {
        "PROFILE_WORKSPACE_NOT_MAP: pnpm-workspace.yaml must be a mapping".to_string()
    })?;
    let key = Value::String("minimumReleaseAgeExclude".to_string());
    let excludes = mapping
        .entry(key)
        .or_insert_with(|| Value::Sequence(Vec::new()));
    let sequence = excludes.as_sequence_mut().ok_or_else(|| {
        "PROFILE_WORKSPACE_POLICY_INVALID: minimumReleaseAgeExclude must be a sequence".to_string()
    })?;
    let mut combined = sequence.clone();
    combined.extend(entries.iter().cloned().map(Value::String));
    let merged = normalize_release_age_excludes(&combined);
    let changed = normalized || *sequence != merged;
    *sequence = merged;
    if changed {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("PROFILE_WORKSPACE_MKDIR: {e}"))?;
        }
        let rendered = serde_yaml_ng::to_string(&document)
            .map_err(|e| format!("PROFILE_WORKSPACE_RENDER: {e}"))?;
        fs::write(&path, rendered).map_err(|e| format!("PROFILE_WORKSPACE_WRITE: {e}"))?;
        log::info!(
            "Ensured profile pnpm release-age policy: {}",
            path.display()
        );
    }
    Ok(())
}
