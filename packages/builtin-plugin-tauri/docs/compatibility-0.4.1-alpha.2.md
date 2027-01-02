# Harness 0.4.1-alpha.2 兼容记录

开发依赖与源码对照基线推进到 `dsh-v0.4.1-alpha.2`（`361c7c02f1cdfd9afb63042cbbdf7f909d127754`），最低支持基线保持 `0.4.0-rc.1`（`0.4` 系列向前兼容）。打包发行已核实：pkg 仓库已发布 `dsh-0.4.1-alpha.2-53149319797`（未标记 Pre-release，六平台各提供 asar.zip 与 zip，共 12 个资产）。

## 本轮同步

- `pnpm-workspace.yaml`、`pnpm-lock.yaml`：`catalogs.dsh` 与 `minimumReleaseAgeExclude` 全部 `@deepseek-ai/dsh-*` 条目推进到 `0.4.1-alpha.2`；配套 `@deepseek-ai/cordis` 升级到 `4.3.1-alpha.3`，`cordis-plugin-group` / `cordis-plugin-include` / `cordis-plugin-loader` 升级到 `1.3.1-alpha.3`，`cosmokit` 升级到 `1.11.1-alpha.3`，`schemastery` 升级到 `3.21.1-alpha.3`。
- `apps/desktop/src-tauri/resources/manifest.jsonc` 与各内置插件 `engines.dsh` 保持 `>=0.4.0-rc.1`，不破坏仍在 `0.4.0-rc.1` / `0.4.0-rc.2` 内核上的用户。
- 根 `THIRD_PARTY_NOTICES.md`、四个包内 `THIRD_PARTY_NOTICES.md` 与 `sync-log.md` 当前状态同步至 `dsh-v0.4.1-alpha.2`（`361c7c02f1cdfd9afb63042cbbdf7f909d127754`）。

## 对 0.4.1-alpha.1 / 0.4.1-alpha.2 变更的核对

- **`cordis-fiber-inject`**：仓库内无写入 `fiber.inject` 的调用，均使用声明式静态 `inject`。
- **`workspace-session-delete-client`**：`builtin-plugin-archive` 通过 `Pick<IWorkspaces, 'list' | 'archiveSession' | 'delete'>` 与 `Pick<WorkspaceSnapshot, 'items' | 'archivedSessionIds'>` 窄化契约，不受新增 `deleteSession` / `capabilities` / `deletingSessionIds` 必填字段影响。
- **`api-session-removed-event`**：`builtin-plugin-archive` 仅在永久删除归档会话时触发 `api-session/removed`，与新语义一致。
- **`deepseek-credential-sources`**：仓库内未调用已移除的 `ctx.deepseekAccount.resolveRequestCredential` / `openChatHistoryExport` / 通知方法。
