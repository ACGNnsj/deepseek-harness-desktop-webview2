# 冷启动补测定性（A 批前置，#102）

## 结论
- debug exe 十次：context_ready 中位 3541ms（values 3486,3273,3341,3560,3427,3748,3522,3593,3914,4333），logger_ready 中位 3ms。
- release exe 单次同隔离法：context_ready 324ms，logger_ready 4ms。
- 旧基线 2026-12-08 六样本 context_ready 中位 280ms（271,274,277,283,286,287）与本次 release 单次同量级；debug 十次中位为其约 12.6 倍。
- 定性：百倍差距不成立为产品回退。debug 构建下 generate_context! 需在运行时枚举/嵌入 debug 资源（resources/node_modules 1473 文件 25.5MB），generate_context_ms 约 3.3-4.3s 与 context_ready 几乎重合（run-05：restore_env 18ms、generate_context 3407ms、context_ready 3427ms）；release 下该步约 0.3s。
- 判定：门槛回填以 release 形态为准（发布形态即 release），debug 十次只作定性证据，不进入 Q19 中位比较。

## 门槛回填（Q19 规则）
- 旧中位 280ms，50% 线为 420ms。
- 本次 release 单次 324ms < 420ms，不立项启动优化。
- 正式验收仍按规格：有人值守 release 十次取中位与 280ms 比较，超 420ms 才立项；本轮单次值只作前置定性，不冒充十次验收。

## 证据与复跑
- debug 十跑：.scratch/perf-map-0357/baselines/20261213-coldstart-debugA/run-01..10/app-data/dev/logs/desktop.log 与同级 stderr.txt；progress.txt 逐跑 ok。
- 复跑：python .scratch/perf-map-0357/research/scripts/parse-startup-logs.py @(Get-ChildItem '.scratch/perf-map-0357/baselines/20261213-coldstart-debugA/run-*/app-data/dev/logs/desktop.log').FullName
- release 对比：.scratch/perf-map-0357/baselines/20261213-coldstart-releaseA/run-01（context_ready 324ms）。
- 首跑两例 28439ms/32717ms 为冷缓存首启（debug exe 首次运行 + 资源枚举冷盘），不计入十跑中位；十跑为同机连续热缓存。
