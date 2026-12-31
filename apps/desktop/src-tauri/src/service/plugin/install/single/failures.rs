use super::*;

pub(super) fn registry_dependency(spec: &str) -> bool {
    let spec = spec.trim();
    spec == "latest"
        || (!spec.contains([':', '/', '\\'])
            && crate::service::plugin::compat::range_matches(spec, "0.0.0").is_some())
}


/// 把面板给的升级条目切成 `(id, 目标版本)`：`aaa@1.2.3` 与 `@scope/aaa@1.2.3` 都按最后
/// 一个 `@` 切，`@scope/aaa`（无版本）与 `github:owner/repo` 这类非 registry 版本整条当
/// id——它们的「最新」是提交 SHA，装不了、也不该进发布时长豁免清单。
pub(super) fn split_upgrade_spec(spec: &str) -> (String, Option<String>) {
    let Some((id, version)) = spec.rsplit_once('@') else {
        return (spec.to_string(), None);
    };
    if id.is_empty() {
        return (spec.to_string(), None);
    }
    if !is_registry_version(version) {
        return (id.to_string(), None);
    }
    (id.to_string(), Some(version.to_string()))
}

/// 显式安装被发布时长门禁拦住时，用**我们自己请求的目标**合成拒绝载荷。
///
/// pnpm 在两个阶段报的文本不同（解析形 / lockfile 校验形，见 `super::diagnose`），而
/// 「装不上」这一侧只知道失败。按请求的精确目标如实点名，前端才能照常请用户授权；授权
/// 会写进档案豁免清单，重跑时本批目标全部已授权，于是带上放宽旗标真的装上。
pub(super) fn policy_refusal_from_specs(specs: &[String], failure: &str) -> Option<String> {
    if !failure.contains("ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION")
        && !failure.contains("minimumReleaseAge")
    {
        return None;
    }
    let blocked: Vec<serde_json::Value> = specs
        .iter()
        .filter_map(|spec| {
            let (id, version) = split_upgrade_spec(spec);
            let version = version?;
            Some(serde_json::json!({ "name": id, "version": version }))
        })
        .collect();
    if blocked.is_empty() {
        return None;
    }
    Some(format!(
        "{POLICY_BLOCKED_PREFIX} {}",
        serde_json::Value::Array(blocked)
    ))
}

/// 升级没落地、且只剩「声明把来源钉死」这一种成因时，显式安装目标版本所需的 spec。
///
/// `--latest` 只让 pnpm 越过声明**范围**里的版本；把来源钉死的声明（git ref、`link:`
/// 本地目录、精确版本、catalog 条目）在更新时会被 pnpm 原样保留——git spec 甚至不会被
/// 退化成 semver 范围——于是「用户已经授权过那个精确版本」仍然停在旧版本上。这种情况
/// 只有 `pnpm add <id>@<version>` 会把声明改写到目标版本，由 [`update_many`] 补这一步。
///
/// 只对**已授权过**的目标动手：`retryable` 为真说明用户还没授权，必须先走授权流程，
/// 否则等于替用户绕过发布时长门禁；`latest` 不是 registry 版本（git 提交 / 本地目录）时
/// 没有可安装的版本，显式安装无从谈起。
pub(super) fn force_upgrade_spec(id: &str, failure: &str) -> Option<String> {
    let payload = failure.strip_prefix(UPDATE_HOLD_PREFIX)?;
    let payload: serde_json::Value = serde_json::from_str(payload).ok()?;
    if payload
        .get("retryable")
        .and_then(serde_json::Value::as_bool)
        != Some(false)
    {
        return None;
    }
    let latest = payload.get("latest").and_then(serde_json::Value::as_str)?;
    if !is_registry_version(latest) {
        return None;
    }
    Some(format!("{id}@{latest}"))
}

/// 升级没生效的前缀：`PLUGIN_UPDATE_NO_CHANGE: <JSON>`。
pub(super) const UPDATE_HOLD_PREFIX: &str = "PLUGIN_UPDATE_NO_CHANGE:";

/// 版本兼容性拒绝的前缀：`PLUGIN_VERSION_INCOMPATIBLE: <JSON 数组 [{name, version, runtime_version}]>`
/// （与批量安装路径共用同一形状）。
pub(super) const INCOMPATIBLE_PREFIX: &str = "PLUGIN_VERSION_INCOMPATIBLE:";

/// 发布时长门禁拒绝的前缀：`PLUGIN_POLICY_BLOCKED: <JSON 数组>`（与批量安装路径共用同一形状）。
pub(super) const POLICY_BLOCKED_PREFIX: &str = "PLUGIN_POLICY_BLOCKED:";

/// 升级里其余失败的前缀：`PLUGIN_UPDATE_FAILED: <JSON 数组 [{name, message}]>`。
pub(super) const UPDATE_FAILED_PREFIX: &str = "PLUGIN_UPDATE_FAILED:";

/// 一条升级失败，以及它归谁。
///
/// 批量升级依次走两段（显式安装、隐式 `update --latest`），每段都是一次子进程调用、都可能
/// 整段失败。只把失败拼成字符串的话两段结算会互相顶掉：后段整段失败会让前段已经装上的目标
/// 也跟着报失败，前段的失败又会在后段失败时被直接丢掉。带上 id 之后前端才能逐项归因
/// （见 [`update_failure_payload`]）。
pub(super) struct UpdateFailure {
    /// 归因到的插件 id；无法逐项归因时为空串。
    id: String,
    /// 失败消息（可能是 `PLUGIN_UPDATE_NO_CHANGE:` 或 `PLUGIN_POLICY_BLOCKED:` 载荷）。
    message: String,
}

impl UpdateFailure {
    /// 逐项核验的失败：明确归因到这一个 id。
    pub(super) fn new(id: &str, message: String) -> Self {
        Self {
            id: id.to_string(),
            message,
        }
    }

    /// 整段子进程调用的失败：逐项核验尚未开始（或整批无法区分），归因到这一段点到的每个
    /// spec。发布时长门禁的拒绝同样在这里按**本次请求的目标**合成精确三元组——pnpm 两个阶段
    /// 报的文本不同，前端要的是「哪个包、哪个版本」（见 [`policy_refusal_from_specs`]）。
    /// 版本兼容性拒绝不做合成：dsh 点名的是它自己解析出来的版本，改写它等于伪造一份用户
    /// 没见过的授权清单，原样保留（见 [`update_failure_payload`]）。
    pub(super) fn stage(specs: &[String], message: String) -> Vec<Self> {
        let message = policy_refusal_from_specs(specs, &message).unwrap_or(message);
        specs
            .iter()
            .map(|spec| Self {
                id: split_upgrade_spec(spec).0,
                message: message.clone(),
            })
            .collect()
    }
}

/// 升级结算载荷里的一条真实失败：与 `PLUGIN_UPDATE_FAILED:` 的 JSON 数组同构。
#[derive(serde::Serialize)]
pub(super) struct UpdateStageFailure {
    name: String,
    message: String,
}

/// 把逐项核验的失败汇成一条错误消息。
///
/// 多个 id 各自没生效时**不能**把每条 `PLUGIN_UPDATE_NO_CHANGE:` 用换行拼起来：前端把前缀
/// 之后的内容整体当成一份载荷，多份 JSON 拼在一起不再合法，解析失败会让整批退化成
/// 「升级插件 X 失败」，把「授权一下就能装的版本」说成损坏（见
/// `src/store/modules/plugins/utils.ts` 的 `parseUpdateHold`）。因此把每个没生效的条目收进
/// 一个 JSON 数组一次性带出去，前端就能逐项归因：能授权的进授权流程，钉死来源的中性提示。
/// 真正的失败（入口构建、网络、整段子进程失败……）同样逐条带上 id：前端据 `name` 只判
/// 点到的那些插件，同一批里已经装上的目标照旧报成功（见 [`UpdateFailure`]）。
pub(super) fn update_failure_payload(failures: Vec<UpdateFailure>) -> Option<String> {
    let mut incompatible = Vec::new();
    let mut blocked = Vec::new();
    let mut holds = Vec::new();
    let mut others = Vec::new();
    let push_blocked = |entries: Vec<PolicyBlockedVersion>,
                        blocked: &mut Vec<PolicyBlockedVersion>| {
        for entry in entries {
            if !blocked.contains(&entry) {
                blocked.push(entry);
            }
        }
    };
    let push_incompatible =
        |entries: Vec<IncompatibleVersion>, incompatible: &mut Vec<IncompatibleVersion>| {
            for entry in entries {
                if !incompatible.contains(&entry) {
                    incompatible.push(entry);
                }
            }
        };
    for failure in failures {
        // 版本兼容性拒绝照原样提升到顶层：前端只认这一行里的载荷来挂「授权后重跑」的按钮，
        // 落进下面的逐项失败里用户就只能看着一条纯文本，无从授权（与批量安装路径同形状）。
        // 载荷里的版本是 dsh 自己解析出来的那个，不改写——用户授权的是他看得见的东西。
        if let Some(payload) = failure.message.strip_prefix(INCOMPATIBLE_PREFIX)
            && let Ok(entries) = serde_json::from_str::<Vec<IncompatibleVersion>>(payload)
        {
            push_incompatible(entries, &mut incompatible);
            continue;
        }
        if let Some(payload) = failure.message.strip_prefix(POLICY_BLOCKED_PREFIX)
            && let Ok(entries) = serde_json::from_str::<Vec<PolicyBlockedVersion>>(payload)
        {
            push_blocked(entries, &mut blocked);
            continue;
        }
        let policy = policy_blocked_versions(&failure.message);
        if !policy.is_empty() {
            push_blocked(policy, &mut blocked);
            continue;
        }
        let payload = failure
            .message
            .strip_prefix(UPDATE_HOLD_PREFIX)
            .and_then(|payload| serde_json::from_str::<serde_json::Value>(payload).ok());
        match payload {
            Some(value) => holds.push(value),
            None => others.push(UpdateStageFailure {
                name: failure.id,
                message: failure.message,
            }),
        }
    }
    let mut messages = Vec::new();
    if !incompatible.is_empty() {
        messages.push(format!(
            "{INCOMPATIBLE_PREFIX} {}",
            serde_json::to_string(&incompatible).unwrap_or_default()
        ));
    }
    if !blocked.is_empty() {
        messages.push(format!(
            "{POLICY_BLOCKED_PREFIX} {}",
            serde_json::to_string(&blocked).unwrap_or_default()
        ));
    }
    if !holds.is_empty() {
        messages.push(format!(
            "{UPDATE_HOLD_PREFIX} {}",
            serde_json::Value::Array(holds)
        ));
    }
    if !others.is_empty() {
        messages.push(format!(
            "{UPDATE_FAILED_PREFIX} {}",
            serde_json::to_string(&others).unwrap_or_default()
        ));
    }
    if messages.is_empty() {
        None
    } else {
        Some(messages.join("\n"))
    }
}

/// 升级时转发给 pnpm 的参数：每个 id 后各跟一个 `--latest`。
///
/// `update` 动词不写在这里：它由 [`single_plugin_args`] 作为动作统一放在参数最前，
/// 重复一次会变成 `pnpm update update <id>`（见该函数的说明）。
///
/// `--latest` 不能省：profile 里的依赖 spec 通常是范围（`catalog:` 或 `^x.y.z`），
/// 裸 `pnpm update` 只在声明范围内取值——档案的 spec 是 `catalog:` 时范围来自
/// `pnpm-workspace.yaml` 的 catalog 条目，条目钉在旧版本上（`^0.18.1` 之于 0.19.0，
/// 0.x 的 caret 不含次版本）就会直接打印 `Already up to date` 并以 0 退出，桌面端
/// 据此报「升级成功」而版本纹丝不动。加 `--latest` 才允许 pnpm 越过声明范围，并由
/// pnpm 自己把 catalog 条目改写到新版本；git spec 不受影响（`--latest` 不会把
/// `github:owner/repo` 退化成 semver 范围，实测原样保留）。
pub(super) fn update_pnpm_args(ids: &[String]) -> Vec<String> {
    ids.iter()
        .flat_map(|id| [id.clone(), "--latest".to_string()])
        .collect()
}

/// registry 版本形状：数字开头且含 `.`。git 托管插件的「最新」是提交 SHA、`next`
/// 这类 ref 都不是版本，不能进发布时长豁免清单。
pub(super) fn is_registry_version(value: &str) -> bool {
    value.contains('.') && value.starts_with(|c: char| c.is_ascii_digit())
}

/// 依赖的「解析指纹」：profile `pnpm-lock.yaml` 当前 importer（`importers["."]`）
/// 中该直接依赖的 `specifier @ version`；该依赖不在 lock 里时回落到
/// `node_modules/<id>/package.json` 的实际版本。
///
/// 用途是核验升级是否真的落地（见 [`verify_update_landed`]）：pnpm 可能以 0
/// 退出却什么都没装，而「什么都没装」在两种依赖上表现不同——registry 依赖是版本号
/// 不变，git 依赖是版本号本来就可能不变（插件不 bump version）而只有 lock 里的
/// codeload 提交变化。因此指纹取 lock 的解析结果，两种依赖都能识别。
/// 两侧都读不到时返回 `None`，调用方跳过核验：绝不用不确定的读数误报升级失败。
pub(super) fn dependency_fingerprint(profile: &Path, id: &str) -> Option<String> {
    if let Some(entry) = lock_dependency_entry(profile, id) {
        return Some(entry);
    }
    installed_package_version(profile, id).map(|version| format!("{id}@{version}"))
}

/// `pnpm-lock.yaml` 当前 importer 中该直接依赖的 `specifier @ version`。
///
/// 必须经 importer 归属（与 [`super::update`] 读取 Git 锁定提交的口径一致）：全局
/// 扫描会把同名传递依赖的解析结果算进来，指纹就会因无关依赖变动而抖动。
/// lock 缺失、损坏或结构不是预期形态时返回 `None`（交由调用方跳过核验）。
pub(super) fn lock_dependency_entry(profile: &Path, id: &str) -> Option<String> {
    lock_dependency(profile, id).map(|(specifier, version)| format!("{specifier} @ {version}"))
}

/// importer 中该依赖的 `specifier` 与解析出的精确版本。
pub(super) fn lock_dependency(profile: &Path, id: &str) -> Option<(String, String)> {
    let text = std::fs::read_to_string(profile.join("pnpm-lock.yaml")).ok()?;
    let lockfile: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).ok()?;
    let dependency = lockfile
        .get("importers")?
        .get(".")?
        .get("dependencies")?
        .get(id)?;
    let specifier = dependency
        .get("specifier")
        .and_then(serde_yaml_ng::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let version = dependency
        .get("version")
        .and_then(serde_yaml_ng::Value::as_str)
        .unwrap_or_default()
        .to_string();
    Some((specifier, version))
}

/// `node_modules/<id>/package.json` 声明的版本（缺失或损坏返回 `None`）。
pub(super) fn installed_package_version(profile: &Path, id: &str) -> Option<String> {
    let path = profile.join("node_modules").join(id).join("package.json");
    let content = std::fs::read_to_string(path).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&content).ok()?;
    manifest.get("version")?.as_str().map(String::from)
}

