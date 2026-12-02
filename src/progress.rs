//! 轻量进度显示（零外部依赖，仅用 std）。
//!
//! 设计取舍（对齐项目定位：纯同步、单文件零 DLL）：
//! - 主逻辑保持**同步**——fastboot 协议是顺序请求/响应，传输必须在主线程顺序完成。
//! - 进度条渲染放在**独立 OS 线程**上，读取主线程写入的 `Arc<AtomicU64>` 计数器，
//!   以 ~40ms 频率重绘。两条路径互不阻塞：传输走主线程，显示走渲染线程——
//!   即「主同步 + 异步进度条」。
//!
//! 两种模式：
//! - 确定性进度条（`Progress::new`）：用于已知总字节数的传输（如 flash），显示
//!   百分比 / 速度 / 已传 MiB。
//! - 不确定指示器（`Progress::spinner`）：用于无进度信息的操作（如 erase），显示
//!   旋转符 + 已用时间。
//!
//! 非 TTY（管道 / 文件重定向）时不启动渲染线程，避免污染输出。

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub struct Progress {
    total: u64,
    sent: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    indeterminate: bool,
}

impl Progress {
    /// 确定性进度条：label 为操作描述，total 为总字节数。
    pub fn new(label: &str, total: u64) -> Self {
        Self::spawn(label, total, false)
    }

    /// 不确定指示器（旋转器）：用于无进度信息的操作（如 erase）。
    pub fn spinner(label: &str) -> Self {
        Self::spawn(label, 0, true)
    }

    fn spawn(label: &str, total: u64, indeterminate: bool) -> Self {
        let sent = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));
        // 仅在 TTY 上启动实时渲染线程：管道 / 重定向场景不画动态条，避免污染输出。
        let handle = if io::stderr().is_terminal() {
            let sent_t = Arc::clone(&sent);
            let done_t = Arc::clone(&done);
            let label = label.to_string();
            Some(thread::spawn(move || {
                let start = Instant::now();
                let frames = ['-', '\\', '|', '/'];
                let mut spin = 0u8;
                loop {
                    if done_t.load(Ordering::Relaxed) {
                        break;
                    }
                    if indeterminate {
                        let secs = start.elapsed().as_secs_f64();
                        eprint!("\r{} {} {:.1}s", frames[spin as usize % 4], label, secs);
                    } else {
                        let cur = sent_t.load(Ordering::Relaxed);
                        draw_bar(&label, cur, total, start);
                    }
                    let _ = io::stderr().flush();
                    spin = spin.wrapping_add(1);
                    thread::sleep(Duration::from_millis(40));
                }
                // 完成后清掉当前行，避免残留进度条
                eprint!("\r{: <80}\r", "");
                let _ = io::stderr().flush();
            }))
        } else {
            None
        };
        Progress {
            total,
            sent,
            done,
            handle,
            indeterminate,
        }
    }

    /// 返回共享的字节计数器，交给传输层在发送数据时累加。
    pub fn counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.sent)
    }

    /// 结束进度显示：置完成标志并等待渲染线程退出（Drop 也兜底，可省略）。
    pub fn finish(mut self) {
        self.done.store(true, Ordering::Relaxed);
        if !self.indeterminate {
            self.sent.store(self.total, Ordering::Relaxed);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        // 兜底：即使调用方忘记 finish()，也终止渲染线程，避免泄露。
        self.done.store(true, Ordering::Relaxed);
        if !self.indeterminate {
            self.sent.store(self.total, Ordering::Relaxed);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn draw_bar(label: &str, cur: u64, total: u64, start: Instant) {
    const W: u64 = 30;
    let pct = (cur * 100).checked_div(total).map_or(100, |v| v as u32);
    let filled = (cur * W).checked_div(total).map_or(W, |v| v.min(W));
    let mut bar = String::with_capacity(W as usize);
    for i in 0..W {
        bar.push(if i < filled { '#' } else { '-' });
    }
    let secs = start.elapsed().as_secs_f64();
    let mib = cur as f64 / (1024.0 * 1024.0);
    let speed = if secs > 0.0 { mib / secs } else { 0.0 };
    eprint!(
        "\r{} [{}] {:3}% {:.2}/{:.2} MiB {:.2} MiB/s",
        label,
        bar,
        pct,
        mib,
        total as f64 / (1024.0 * 1024.0),
        speed
    );
}
