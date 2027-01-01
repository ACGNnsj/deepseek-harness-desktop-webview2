use super::PreinstallLogPayload;
use crate::Window;
use crate::utils::{MAX_PROCESS_LINE_BYTES, decode_process_line, read_bounded_line};
use std::io::{BufReader, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) const EMITTER_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// 取出（并清空）共享缓冲区中的全部捕获输出。
pub(crate) fn drain_captured(captured: Arc<Mutex<String>>) -> String {
    captured
        .lock()
        .map(|mut buf| std::mem::take(&mut *buf))
        .unwrap_or_default()
}

/// 在独立线程中逐行读取进程输出：实时通过 `preinstall-log` 事件转发，
/// 同时追加进共享缓冲区。
/// 使用静态泛型约束 `R: Read + Send + 'static` 避免动态派发（Box<dyn Read>）堆分配。
pub(super) fn spawn_line_emitter<R: Read + Send + 'static>(
    reader: R,
    window: Window,
    captured: Arc<Mutex<String>>,
    done: tokio::sync::mpsc::Sender<()>,
) {
    std::thread::spawn(move || {
        read_lines(reader, &captured, |line| {
            let _ = crate::bridge::events::emit(&window.clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: line.to_string(),
                }));
        });
        let _ = done.try_send(());
    });
}

const MAX_CAPTURED_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn append_captured_line(acc: &mut String, line: &str, max_bytes: usize) {
    acc.push_str(line);
    acc.push('\n');
    // 使用高水位阈值（max_bytes + 25%）摊销前段裁剪开销，避免满缓冲后每行都搬移整块内存。
    let compact_at = max_bytes.saturating_add(max_bytes / 4);
    if acc.len() <= compact_at {
        return;
    }
    let excess = acc.len() - max_bytes;
    let cut = acc.as_bytes()[excess..]
        .iter()
        .position(|&b| b == b'\n')
        .map(|offset| excess + offset + 1)
        .unwrap_or_else(|| {
            let mut idx = excess;
            while idx < acc.len() && !acc.is_char_boundary(idx) {
                idx += 1;
            }
            idx
        });
    acc.drain(..cut);
}

pub(super) fn read_lines<R: Read, F: FnMut(&str)>(reader: R, captured: &Mutex<String>, mut on_line: F) {
    let mut buf = BufReader::new(reader);
    let mut acc_buf = Vec::new();
    loop {
        acc_buf.clear();
        match read_bounded_line(&mut buf, &mut acc_buf, MAX_PROCESS_LINE_BYTES) {
            Ok(0) => break,
            Ok(_) => {
                // 非法 UTF-8 不能中断本线程：管道读端一关，子进程写 stderr
                // 就收到 EPIPE，安装进程可能因此以非 0 退出码失败而被误判为
                // 安装失败。解码先走 ANSI 代码页（`decode_process_line`），
                // zh-CN Windows 下 python MCP 插件的 GBK 日志才不会变乱码。
                // 行尾剥离与上游 utils.rs 的 #197 修复一致：只剥 \r\n/\n，
                // 保留行内尾随空白以对齐 BufRead::lines() 语义。
                let line = decode_process_line(&acc_buf);
                let trimmed = line
                    .strip_suffix("\r\n")
                    .or_else(|| line.strip_suffix('\n'))
                    .unwrap_or(&line)
                    .to_string();
                on_line(&trimmed);
                if let Ok(mut acc) = captured.lock() {
                    append_captured_line(&mut acc, &trimmed, MAX_CAPTURED_OUTPUT_BYTES);
                }
            }
            Err(e) => {
                log::error!("Failed to read plugin process output: {}", e);
                break;
            }
        }
    }
}

pub(super) async fn wait_emitters_done(done_rx: &mut tokio::sync::mpsc::Receiver<()>, expected: usize) {
    for _ in 0..expected {
        match tokio::time::timeout(EMITTER_DRAIN_TIMEOUT, done_rx.recv()).await {
            Ok(Some(())) => {}
            _ => return,
        }
    }
}

