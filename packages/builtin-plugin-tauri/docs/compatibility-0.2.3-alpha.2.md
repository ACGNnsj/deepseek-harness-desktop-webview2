# Harness 0.2.3-alpha.2 兼容记录

推荐核心和开发依赖为 `0.2.3-alpha.2`，最低支持仍为 `0.2.2-rc.1`。源码对照固定到 `dsh-v0.2.3-alpha.2`（`4b399c39a6d1479cd84ca591b4d7c88e24d38a96`），历史派生来源保留。

## 本轮变更范围

`pnpm-workspace.yaml` 的 `minimumReleaseAgeExclude`（82 条）与 `catalogs.dsh`（32 条）由 `0.2.2-rc.2` 推进到 `0.2.3-alpha.2`；根 `THIRD_PARTY_NOTICES.md` 的 reference version 同步更新。最低支持基线未移动：`manifest.jsonc` 的 `engines.dsh.minimum`、`core_supports_bundled_plugins` 下限与各包 `engines.dsh` 仍是 `0.2.2-rc.1`；`source/deepseek-harness` 指针仍指 `b830ec950f`，未随推荐版推进。

alpha.2 引入的三处最小适配：删除 remote client 从未渲染的 access 死组件与 `REMOTE_TAB_ACCESS` 默认 tab（默认改 machines）；`mintAuthenticatedUrl` 改为恒返 `undefined`（alpha.2 连接面只有 `admit` 校验、无铸造面，401 不再重铸、无凭据转发即 403）；mcp-auth 的 credentials 改用本地结构类型 `McpAuthCredentialStore` 直接接宿主字段（上游靠 `@deepseek-ai/dsh-credentials` 模块增强补字段，该包未进 extension 依赖，alpha.2 下站不住）。

## 契约核对边界

本轮没有在本地重做 rc.2 → alpha.2 的逐字节核对：`source/deepseek-harness` 子模块指针尚未推进到 `4b399c39`。因此本文不声称任何宿主契约在 alpha.2 有新增或变更，也不声称其逐字节未变；指针推进后需补一次对照。

## 验证范围

本轮重生成 `pnpm-lock.yaml`（alpha.2 全部依赖解析成功、rc.2 残留 0），并在 alpha.2 依赖上跑通仓库 typecheck（0 错误）。未验证真实模型请求、发布包压缩锚点与完整桌面浏览器交互，不能把源码对照等同于这些运行验证。
