// 每个文档加载有独立的时间原点，用它做基数：后端按窗口保存的序号在文档重载后不清零，
// 若序号每次从 1 重新数，新文档的第一条导航会被当成过期请求丢掉。微秒级基数 + 页内
// 自增计数保证跨重载单调递增，且仍在 JS 安全整数与 Rust u64 范围内。
const base = Math.floor(
  (typeof performance !== 'undefined' && typeof performance.timeOrigin === 'number'
    ? performance.timeOrigin
    : Date.now()) * 1000,
)
let lastOffset = 0

/**
 * 下一次远端/本地文档切换导航的单调请求序号；后端按窗口只接受序号最新的请求，
 * 用来丢弃乱序晚到的旧导航（`useRemote` 与壳层设置入口共用同一序列）。
 */
export function nextRemoteNavigationSeq(): number {
  lastOffset += 1
  return base + lastOffset
}
