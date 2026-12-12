# 票95 复测：alpha.2 抬升后的新增面与拖拽载荷

## 0 基线与环境指纹
- HEAD=7ecd680553be8fc4ad4273b180e109d575be936e（7ecd6805，2026-12-12 21:55:25 +0800）；alpha.2 提交 5f29f20e347360ec0b433245c2eff65b233549c3 经 git merge-base --is-ancestor 确认已并入 HEAD（ancestor-yes），本票在此基线上复测。
- 环境：Windows 本地，node v26.15.0，pnpm 11.7.0，vite v8.4.2；CI 默认 node 22（.github/actions/setup-node-pnpm/action.yml:8），本地/CI 数字不可直接互比，环境差见构建节。
- 样本：新鲜构建只输出到 .temp/perf0357-main 与 .temp/perf0357-shell，未改产品源码与 dist；存量 dist 为 2026-12-09 旧构建（非 HEAD），Dec9→HEAD 间 apps/desktop/src 有 9 个提交，fresh-vs-stored 差不可单独归因 alpha.2。
- 复跑：git rev-parse HEAD；git merge-base --is-ancestor 5f29f20e347360ec0b433245c2eff65b233549c3 HEAD

## 1 alpha.2 本仓新增面：桌面侧仅 +1 行，无可测新增包体面
- 位置：git show 5f29f20e（13 files, +1223/-1531）。桌面侧仅 apps/desktop/src/ui/config/appearance.tsx +1 行（restartPending 重启判定条件）；pnpm-workspace.yaml 为 catalog 0.2.2-rc.2→0.2.3-alpha.2 批量版本替换；其余在 builtin-plugin-model（access-section.tsx 整删 354 行等）与 docs/compatibility-0.2.3-alpha.2.md、THIRD_PARTY_NOTICES.md、pnpm-lock.yaml。
- 判定：本仓可测面无 alpha.2 新增性能面；catalog 整批替换的传递依赖体积在 guest 子模块侧（见第 8 节跨仓项），本票未重建 plugins（AGENTS 插件保护），不给归因数字。
- 复跑：git show --stat 5f29f20e347360ec0b433245c2eff65b233549c3

## 2 前端包体（HEAD 新鲜构建）与 chunk 警告
| 产物 | raw B | gzip B |
| --- | --- | --- |
| main-*.js | 800861 | 218328 |
| ui-*.js | 383411 | 116561 |
| react-*.js | 223436 | 69468 |
| rolldown-runtime-*.js | 590 | 386 |
| main-*.css | 514902 | 50894 |
| index.html | 约 0.72kB | 约 0.38kB |
| shell.mjs（dist.shell） | 2375190 | 507099 |
- JS 四件 raw 合计 1408298B、gzip 合计 404743B；shell 单文件 raw 2375190B / gzip 507099B（vite 报 509.48kB，gzip -c 实测 507099B）。构建规模：2865 modules，main built in 1.07s、shell built in 1.01s（vite v8.4.2）。
- 警告现状：仅 main-*.js（800.86kB）超默认 500kB 阈值，原文 (!) Some chunks are larger than 500 kB after minification... Adjust chunk size limit ... via build.chunkSizeWarningLimit.；css 不计入该警告。shell 另有 [warn] inlineDynamicImports option is deprecated, please use codeSplitting: false instead.（apps/desktop/vite.shell.config.ts:94 仍在用 inlineDynamicImports: true，:84-101 单文件 es/shell.mjs、emptyOutDir=false）。
- 分块规则：apps/desktop/vite.config.ts:10-25 manualChunks 把 @heroui/@react-aria/@react-stately 归 ui、react/react-dom/scheduler 归 react、余归 main；全仓无 chunkSizeWarningLimit 配置，默认警告生效。
- 存量对照（Dec9，非 HEAD）：main js 712169B、ui 382410B、react 233626B、css 501105B、shell.mjs 2570868B；fresh-vs-stored 的 main +88692B、shell -195678B 含 9 个桌面提交与 catalog 替换，不归因 alpha.2 单项。
- 用户可见判定：未测（本票禁前台启动）。本地桌面加载无网络往返，gzip 合计约 456kB（含 css）；500kB 警告为构建面告警，无证据构成用户可见回退。若要主张启动解析耗时，需另票运行时计时。是否调 chunkSizeWarningLimit 或拆 main——待拍板。
- 复跑（apps/desktop 下）：node ../../node_modules/vite/bin/vite.js build（输出重定向 .temp/perf0357-main，须 pipefail 取真 RC）；node ../../node_modules/vite/bin/vite.js build --config vite.shell.config.ts（输出 .temp/perf0357-shell）；gzip -c 产物文件 | wc -c。注：npx vite 解析错、pnpm exec vite 触发 ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY（deps 检查欲 purge），均为本地环境怪癖非性能面。

## 3 构建链：NODE_OPTIONS 之外的吃内存/耗时点
- typecheck 主导前端构建耗时：apps/desktop 下 node ../../node_modules/typescript/bin/tsc --noEmit 返回 RC 0 无输出，墙钟 26284ms（run_code 层含调度），而 vite 两段各约 1s；package.json:8 build=tsc && vite build && pnpm build:shell，tsc 为必经第一步。
- 三平台堆上限：.github/workflows/build-windows.yml:43、build-linux.yml:38、build-macos.yml:55 均为 NODE_OPTIONS=--max-old-space-size=8192（与 lead 前提一致）。
- 插件串行构建：apps/desktop/src-tauri/tauri.conf.json:7 beforeBuildCommand=pnpm -w build:plugins && pnpm build；根 package.json:36 build:plugins=tsx scripts/build-plugins.ts，以 spawnSync 串行跑 8 个插件 tsdown，再 materializeTree 解引用复制 pnpm 虚拟仓到 src-tauri/resources/node_modules（脚本内注释记 Node 22.17+ fs.cpSync dereference 失效背景）。对照：根 package.json:15 dev:plugins 为 -r --parallel（开发并行、生产串行）。
- Rust 终链接：apps/desktop/src-tauri/Cargo.toml:127-132 [profile.release] codegen-units=1、lto=true、panic=abort、strip=true，为 release 构建耗时/内存大头候选；本票未跑 cargo（只读面），无耗时数字。
- 工作流上限与缓存：build-windows.yml:44 timeout-minutes 60 且未见 Swatinem/rust-cache（冷构建最重）；build-linux.yml:39 timeout 60、:56 rust-cache@v2；build-macos.yml:58 timeout 120、:97 rust-cache（:56-58 注释 intel runner 冷缓存单步 45min+、2026-12-11 beta.2 两次被 60min 截断）；build-desktop.yml:32 timeout 120、:50 rust-cache。矩阵为 win x64+arm64、linux x64+arm64@ubuntu-22.04、mac aarch64+x86_64 原生 runner。
- 用户可见判定：全为构建/CI 面（发版时长与 runner 成本），非终端用户运行时；Windows 缺 rust-cache 是否补——待拍板。本地 node 26 vs CI node 22 的数字差不构成功能问题，但对比构建耗时须对齐版本。
- 复跑：rg -n max-old-space-size .github/workflows；rg -n rust-cache .github/workflows；rg -n timeout-minutes .github/workflows

## 4 拖拽大载荷：Rust 二进制直传，base64 +33% 在 guest 侧
- 上限与位置：apps/desktop/src-tauri/src/bridge/drop.rs:19 const LIMIT: u64 = 32*1024*1024，:25-27 metadata.len()>LIMIT 返回 DROP_BYTES_TOO_LARGE，整文件 fs::read 后 :34 Response::new(bytes) 二进制返回——Rust→前端无 base64 膨胀。
- 注入消费：apps/desktop/src-tauri/src/desktop/browser.js.inc:295 internals.invoke(read_dropped_file_bytes,{path})，:296-304 ArrayBuffer→Uint8Array→new File([bytes],name,{type})；注意 :291 仅 image/* 走读字节路径，非图片 :312-314 只造空 File 并登记路径映射，故 32MiB 上限实际只约束图片拖拽。
- 膨胀层（跨仓）：guest 子模块 source/deepseek-harness/packages/client/file-upload/src/client/runtime.ts:216 data: bytesToBase64(data)，实现 source/deepseek-harness/packages/util/crypto/src/index.ts:20-27（0x8000 分块 String.fromCharCode 拼 binary 串后 btoa，避免参数上限）；base64 为 4/3 膨胀，32MiB 文件 → 约 42.7MiB 字符串（派生值 32*4/3），峰值内存含原始 bytes+binary 串+base64 串多份拷贝。
- 用户可见判定：常态拖拽无感；在接近 32MiB 的大图拖拽时为一次性多拷贝+编码开销，无计时证据（禁前台启动未测），量级判定为极端值才可能可感。是否改流式/分片上传——待拍板（改造面在 guest 子模块，见第 8 节）。
- 复跑：rg -n LIMIT apps/desktop/src-tauri/src/bridge/drop.rs；rg -n read_dropped_file_bytes apps/desktop/src-tauri/src/desktop/browser.js.inc

## 5 clipboard 载荷：文本无上限，图片先全图解码再缩到 2560/JPEG85
- 文本：apps/desktop/src-tauri/src/bridge/clipboard.rs:2-14 read_clipboard_text、:93-103 write_clipboard_text 均无大小上限，量级由系统剪贴板决定。
- 图片：:121 PASTE_IMAGE_MAX_EDGE=2560、:124 PASTE_IMAGE_JPEG_QUALITY=85；:258-282 encode_paste_image 超 2560 等比 Triangle 缩小+白底 flatten+JPEG85 后只回字节；但 :223-229 decode_paste_dib 先把整位图解成 RgbaImage，峰值内存=W*H*4（派生：7680x4320 位图约 127MiB，解码瞬间）；:149-159 read_clipboard_paste_image 在 Windows 返回 Response，非 Windows 返回空 Vec。
- 注入消费：browser.js.inc:559 deliverNativeImagePaste 并行 invoke(read_clipboard_paste_image)+invoke(read_clipboard_text)，:589 new File([bytes],clipboard.jpg,image/jpeg) 合成粘贴事件。
- 用户可见判定：常规截图粘贴无感；超大位图（8K 屏拷）解码峰值可达百 MiB 级，为瞬时内存尖峰，无运行时剖析证据。非 Windows 平台该命令恒空响应属功能面而非性能面。是否在解码前先取 DIB 尺寸早缩——待拍板。
- 复跑：rg -n PASTE_IMAGE apps/desktop/src-tauri/src/bridge/clipboard.rs；rg -n deliverNativeImagePaste apps/desktop/src-tauri/src/desktop/browser.js.inc

## 6 service/run logs 载荷：常态 16KiB 尾读，run 日志整文件读入为隐患点
- 常态尾读：apps/desktop/src/store/modules/harness/constants.ts:54 LOG_TAIL_MAX_BYTES=16*1024，utils.ts:164-176 readServiceLogTail() 以此 invoke(read_service_logs)；后端 apps/desktop/src-tauri/src/bridge/system_os.rs:236-250 默认 64KiB，:210-233 read_file_tail_bytes 按字节 seek 尾读+UTF-8 边界回退，非整文件读——此路径量级健康（16KiB 常态）。
- 隐患路径：system_os.rs:300-358 read_run_logs 的 read_tail(:360-371) 为整文件 read_to_string 后取尾行（MAX_LINES=100 :306、FRONTEND_MAX_LINES=50 :308），其内存峰值=该文件大小，与 seek 尾读不一致。
- 轮转边界：apps/desktop/src-tauri/src/logger/mod.rs:24-25 MAX_LOG_BYTES=5MiB、MAX_BACKUPS=3 只约束桌面自身日志（约活动 5MiB+3 备份）；service 日志由 config/runtime.rs:544 get_service_log_path 指向外部 harness 进程输出，不归 desktop logger 轮转。
- 用户可见判定：常态 16KiB 路径无感；若外部 service 日志长大，复制/查看运行日志时整文件读入可能造成可感卡顿，量级=文件大小。是否把 read_tail 改 seek 尾读——待拍板（优先级建议高于 chunk 警告）。
- 复跑：rg -n LOG_TAIL_MAX_BYTES apps/desktop/src；rg -n read_file_tail_bytes apps/desktop/src-tauri/src/bridge/system_os.rs

## 7 插件 dist 存量体积（Dec9，未重建）
| 插件 | raw B | gzip B |
| --- | --- | --- |
| remote | 489173 | 123875 |
| extension | 346060 | 79916 |
| model | 21544 | 6295 |
| archive | 18134 | 4843 |
| tauri | 7441 | 2724 |
| rightclick | 4034 | 1651 |
| notification | 3252 | 1611 |
| ui | 1468 | 689 |
- 合计 raw 约 891kB，remote+extension 占约 835kB（94%）；样本为 Dec9 旧 dist，alpha.2 的 plugin-model 删减未反映在本数字内。
- 用户可见判定：为插件加载面量级，未测加载耗时；remote 489kB 若热加载路径同步解析才可感——待拍板后再测。
- 复跑：ls -l packages/builtin-plugin-*/dist/index.js

## 8 跨仓前置项（单独标注，不在本仓改）
- guest file-upload 与 util-crypto 在子模块 source/deepseek-harness（packages/client/file-upload、packages/util/crypto），bytesToBase64 膨胀与上传协议在此仓，本仓仅经 ACL 放行命令（apps/desktop/src-tauri/gen/schemas/acl-manifests.json allow-harness-commands 含 read_dropped_file_bytes/read_clipboard_paste_image/read_clipboard_text/write_clipboard_text，window.rs 测试锁定 guest 可达性）。
- catalog 0.2.3-alpha.2 的传递依赖与 guest 包体在 catalog 源与子模块锁定版本决定，本仓 pnpm-workspace.yaml/pnpm-lock.yaml 仅引用；任何 guest 侧优化需上游 lane，非本图预算。

## 9 待拍板汇总
- chunkSizeWarningLimit：保持默认警告、调高阈值或拆分 main（800.86kB）——待拍板。
- vite.shell.config.ts:94 inlineDynamicImports 已被上游标记 deprecated，建议改 codeSplitting:false——待拍板。
- Windows 工作流补 Swatinem/rust-cache（现状冷构建无缓存）——待拍板。
- read_run_logs 的 read_tail 整文件读改为 seek 尾读（量级=文件大小）——待拍板。
- 拖拽 32MiB 图片的 guest base64 +33% 是否流式化、clipboard 大位图解码前早缩——待拍板（均跨仓 guest 面）。

## 附：关键复跑命令
git rev-parse HEAD
git show --stat 5f29f20e347360ec0b433245c2eff65b233549c3
cd apps/desktop; node ../../node_modules/typescript/bin/tsc --noEmit
cd apps/desktop; node ../../node_modules/vite/bin/vite.js build
cd apps/desktop; node ../../node_modules/vite/bin/vite.js build --config vite.shell.config.ts
gzip -c 产物文件 | wc -c
rg -n max-old-space-size .github/workflows