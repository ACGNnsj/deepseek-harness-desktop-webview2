# 02 运行期磁盘累积只读测量 (票 96 / F2)

基线 SHA: 7ecd680553be8fc4ad4273b180e109d575be936e (git rev-parse HEAD, 本地分支 research/perf-map-0357, 票面基线为 93f8fb78, 实测以当前 HEAD 为准)。
测量环境: Windows, APPDATA=C:/Users/ASUS/AppData/Roaming, Tauri identifier=dsh-tauri (apps/desktop/src-tauri/tauri.conf.json:5)。
样本指纹: dependencies 下 7 个目录 (dsh / dsh-0.2.2-rc.3-43434887577 / dsh-0.2.2-rc.4-44205412634 / dsh-0.2.2-rc.5-44422722515 / dsh-0.2.3-alpha.3-46155976809 / dsh-src-0.2.2-rc.2-43074821738 / pnpm); .store.dat 记录 core_asar=false、dsh_pkg_tag=dsh-0.2.3-alpha.2-45029022450 (盘上无此目录, 仅 alpha.3)、active_core=app。测量时间 2026-12-12 23:xx (Asia/Shanghai)。
复跑命令 (全部数字同一口径, 只读不删): pwsh -File .scratch/perf-map-0357/research/disk-measure.ps1
口径说明: 原票指定复用的 .scratch/perf-feature-map/research/scripts/cache-size.mjs 不存在 (该目录为空), 改用等口径只读脚本 disk-measure.ps1 (.NET EnumerateFiles 汇总文件数与逻辑字节)。

## 1. browser guest 数据目录

当前存量: 0。%APPDATA%/dsh-tauri/browser 不存在, %APPDATA%/dsh-tauri/dev/browser 也不存在 (脚本首段输出 MISSING 两行)。复跑: pwsh -File .scratch/perf-map-0357/research/disk-measure.ps1

增长机制 (代码证据, apps/desktop/src-tauri/src/desktop/window.rs):
- 创建: acquire_browser_guest:1017-1141; key 由 authenticated_session_key(webview.label(), workspace) 生成 (:1026), 目录为 app_data_dir()/browser/dsh-browser-{key} (:1035-1040, 直接用 app_data_dir 不经 get_base_dir 的 dev 后缀逻辑, 故 debug 构建也写同一路径), :1042 create_dir_all 后登记 lease (:1050-1063), :1074 挂到 WebviewBuilder.data_directory。同 (label, workspace) 组合跨重启稳定同目录复用, 不新增。
- key 构成: apps/desktop/src-tauri/src/desktop/session_key.rs:33-42 = hex(profile,40)-sanitize(label,40)-hex(sha256(profile+0+label),32); sanitize 规则 :18-27。
- 删除: release_browser_guest:1256-1284 (非共享时 :1278-1280 spawn_blocking 删除整目录); 窗口/宿主清退走 close_browser_guests:507-536 (:534 spawn_blocking 删除, 无其他 lease 共享同目录才删 :514-523)。
- 删除执行体: remove_guest_data_directory:1245-1253, remove_dir_all 重试 20 次每次 50ms, 仍失败静默放弃, 且调用点结果被 let _ 吞掉 (:534、:1280), 无日志无回收重试。

累积速度: 不可测。本票禁前台 acquire/release 实测, 且当前存量为 0 无样本; 稳态上限 = 并发 (label, workspace) 组合数 × 单目录 WebView2 数据量, 单目录量待实测 (待拍板)。

泄漏窗口 (代码证据):
- 进程崩溃/强杀: 无启动清扫, 残留目录永不回收 (全仓 join(browser) 仅 :1039 一处, 无扫删逻辑)。
- 创建失败残留: add_child 失败 (:1115-1124) 与 hide 失败 (:1126-1136) 只删 lease 不删刚建的空目录。
- 删除失败静默: :1245-1253 二十次后放弃且结果被吞 (:534/:1280)。

可回收上限: 当前 0 字节 (无存量)。结构上限见上稳态公式。

## 2. dependencies 槽位存量

| 目录 | 文件数 | 逻辑字节 | MiB | mtime |
|---|---|---|---|---|
| dsh | 26567 | 770444608 | 734.75 | 2026-12-04 11:16:46 |
| dsh-0.2.2-rc.3-43434887577 | 25806 | 675601662 | 644.30 | 2026-11-15 00:11:29 |
| dsh-0.2.2-rc.4-44205412634 | 25805 | 655982382 | 625.59 | 2026-11-18 09:30:45 |
| dsh-0.2.2-rc.5-44422722515 | 25823 | 708137580 | 675.33 | 2026-11-26 02:49:06 |
| dsh-0.2.3-alpha.3-46155976809 | 26364 | 507901277 | 484.37 | 2026-11-29 00:32:31 |
| dsh-src-0.2.2-rc.2-43074821738 | 24441 | 656780842 | 626.36 | 2026-11-13 00:53:25 |
| pnpm | 449 | 18644360 | 17.78 | 2026-11-11 20:40:20 |
| TOTAL | 155255 | 3993492711 | 3808.49 | - |

复跑: pwsh -File .scratch/perf-map-0357/research/disk-measure.ps1

合计校验: 五个版本槽 (rc.3/rc.4/rc.5/alpha.3/src) = 3204403743 字节; 加激活槽 dsh 770444608 与 pnpm 18644360 得 TOTAL 3993492711, 与脚本输出一致。

槽位形态: rc.3 与 alpha.3 顶层均为 .dsh-mattskillsdeck-cache + node_modules + package.json/package-lock.json (目录型核心, 无 asar 归档)。激活槽 dsh 构成: node_modules 26538 文件/627.37 MiB, .dsh-mattskillsdeck-cache 24 文件/106.78 MiB, .temp 2 文件/0.33 MiB, .graphflow 1 文件, package-lock.json 0.26 MiB。src 槽: node_modules 24433 文件/602.63 MiB, cache 7 文件/23.73 MiB。复跑同上脚本 (构成数由同口径分目录测量得到)。

pnpm 槽位构成 (单槽, 无版本分槽): 合计 449 文件/18644360 字节 (17.78 MiB)。pnpm/dist 442 文件/18626767 字节 (17.76 MiB), pnpm/bin 4 文件/1801 字节, LICENSE 1170 字节, package.json 2216 字节, README.md 12406 字节。复跑: pwsh -File .scratch/perf-map-0357/research/disk-measure.ps1 (pnpm 明细分段)。

隐藏残留: dependencies 下点开头条目 hiddenEntries=0, 无 .installing-/.backup 暂存残留。复跑同上 (脚本末段)。

## 3. 删除/回收路径代码证据

版本槽自动回收 (apps/desktop/src-tauri/src/service/core/version.rs):
- prune_stale_slots:971-1017, 启动时由 apps/desktop/src-tauri/src/desktop/builder.rs:73-78 spawn 调用。保留 SLOT_PRUNE_KEEP=2 (:28), 按 mtime 降序跳过最晚 2 个 (:966-969, :998)。
- 候选门一: has_owned_process 时整轮直接 return Ok 不删 (:973), 静默无日志。
- 候选门二: slot_is_prunable:949-964 要求名以 dsh-数字开头、字符集 [A-Za-z0-9.-]、尾段全数字、非当前 active_tag; .retired- 与 dsh-src- 均为 false (单测 :1382-1383)。
- 候选门三: installed_slot:42-45 要求归档形态与 core_asar 设置一致且入口存在 (:992 过滤, 静默 continue)。
- 执行: remove_dir_with_retry:1010 (定义 apps/desktop/src-tauri/src/service/download/core.rs:340-369, 40 次×250ms), 失败仅 log warn CORE_SLOT_PRUNE_FAILED (:1010-1011)。

手动卸载 (同文件): remove_version:885-947。随包内核拒删 (:893-897), 激活中版本拒删 CORE_ACTIVE_VERSION (:907-914), 路径白名单 fs_guard::validate_id (:905, safe_slot_path:55-62); 快路径 remove_dir_all 一次删 (:923-927), 锁定时停服务后 remove_dir_with_retry 慢路径 (:934-944)。核心列表中每行 removable=true (version.rs:369), 目录型槽 present 靠 legacy 分支 (:367), id 为 app-{tag} 或 app-retired-{tag} (:357-361)。

旧目录核心退休 (apps/desktop/src-tauri/src/service/core/legacy.rs): retire_directory_core:66-115 只改名 .retired-{tag}[-N] (:35/:37, :92-100) 不删除, 并回写默认 dsh 映射清 dsh_pkg_tag (:102-113); 回收靠后续手动 remove_version(app-retired-...) 且要求 is_directory_core (:918-920)。调用点 builder.rs:69-71。

安装暂存回收 (apps/desktop/src-tauri/src/service/download/core.rs): staging_path:494-500 (.​{leaf}.installing-{pid}-{seq}), remove_stale_staging:508-532 同 leaf 前缀扫删, ensure_extract:563 安装前先清、:566-571 失败自清; commit_staged_install:427-471 旧版改名 .{leaf}.backup 后删除, 备份删除失败仅 warn (:466-469)。磁盘实测 hiddenEntries=0, 该路径当前无残留。

依赖根解析 (apps/desktop/src-tauri/src/config/dependencies.rs): deps_root:233-245 (自定义绝对路径优先, 否则 base/dependencies), active_root:315-345, record 唯一写入口:204-225。base 目录逻辑 apps/desktop/src-tauri/src/config/runtime.rs:20-39 (debug 加 dev/ 后缀) 仅作用于 dependencies 根, 不作用于 guest browser 目录。

## 4. 应删未删: prune 未生效 (磁盘事实 + 代码双门)

磁盘事实: 四个版本槽 rc.3/rc.4/rc.5/alpha.3 的 mtime 为 2026-11-15 至 2026-11-29, 存活至测量时 (2026-12-12) 未被回收; %APPDATA%/dsh-tauri/logs 中无 Removed stale 与 CORE_SLOT_PRUNE_FAILED 记录。复跑: pwsh -File .scratch/perf-map-0357/research/disk-measure.ps1 (槽位仍在)。

代码双门 (两条静默跳过路径均无日志, 与磁盘现象一致):
- 门一 version.rs:973 has_owned_process 整轮 return: 启动 spawn 时若已有自有进程在跑, 整轮不删。
- 门三 version.rs:42-45/:992 installed_slot 形态门: 候选须归档形态与 core_asar=false 一致且入口存在; 四个盘上槽均为目录型核心 (见第 2 节形态), 是否全部被 :992 过滤掉, 只读测量无法区分, 需运行时日志实测确认 (待拍板)。

按 slot_is_prunable 口径, 符合回收命名规则的仅 rc.3/rc.4/rc.5/alpha.3 四槽 = 2547622901 字节 (103798 个文件, 约 2429.6 MiB); 按 keep=2 应删最旧两槽 rc.3 + rc.4 = 1331584044 字节 (51611 个文件, 1269.89 MiB) 为自动回收可回收上限。dsh-src-0.2.2-rc.2-43074821738 (656780842 字节) 永不被 prune (命名不合 :949-964 且单测 :1383 断言), 仅可走手动 remove_version(app-retired-dsh-src-...) (:899/:918-920 需 is_directory_core)。dsh 激活槽 770444608 字节与 pnpm 18644360 字节不在版本槽回收范围。

## 5. 待拍板

- 待拍板: prune 是否应覆盖目录型核心槽 (门三 installed_slot 是否放行目录形态), 还是目录型槽只走 legacy 手动卸载。
- 待拍板: .store.dat 中悬空 dsh_pkg_tag=dsh-0.2.3-alpha.2-45029022450 (盘上无此目录) 是否清理回落。
- 待拍板: dsh-src 槽 656780842 字节是否手动卸载或改名纳入自动修剪。
- 待拍板: SLOT_PRUNE_KEEP=2 (version.rs:28) 是否保留。
- 待拍板: guest 无启动清扫 (window.rs:1039 唯一写入点) 与创建失败残留目录 (:1115-1136) 是否立项补回收; 单目录 WebView2 数据量待前台实测。

## 6. 结论

browser guest 当前存量 0, 无累积实测样本; 代码稳态为每 (label, workspace) 一持久目录、release 时非共享即删, 泄漏只剩崩溃/强杀、创建失败残留与删除失败静默三窗。dependencies 总量 3993492711 字节中真正的累积在版本槽: 自动回收上限 1331584044 字节 (rc.3+rc.4) 长期未生效, 另有 dsh-src 656780842 字节结构性永不回收。以上每项数字复跑: pwsh -File .scratch/perf-map-0357/research/disk-measure.ps1
