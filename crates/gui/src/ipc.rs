//! 单实例守卫 + 本地指令通道。
//!
//! - 对用户级锁文件加 `flock(LOCK_EX | LOCK_NB)`，保证同一用户只会有一个主实例；
//!   锁文件的 fd 由 `OnceLock` 持有到进程结束，退出时内核自动释放，不会残留死锁。
//! - 主实例监听 Unix domain socket；后来的实例连上后发送 `show` 指令唤起已有窗口并自行退出，
//!   既限制「只能开一个实例」，也保证桌面入口被再次点击时仍有可见反馈。
//! - 托盘菜单、界面按钮与二次启动复用同一套 `Command`，统一经 Slint 事件循环分发。

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::time::Duration;

/// 可由托盘、界面按钮或第二个进程触发的界面指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Show,
    Toggle,
    Hide,
    Scan,
    Quit,
}

impl Command {
    fn as_str(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Toggle => "toggle",
            Self::Hide => "hide",
            Self::Scan => "scan",
            Self::Quit => "quit",
        }
    }

    fn parse(line: &str) -> Option<Self> {
        match line {
            "show" => Some(Self::Show),
            "toggle" => Some(Self::Toggle),
            "hide" => Some(Self::Hide),
            "scan" => Some(Self::Scan),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

pub enum Acquire {
    Primary,
    Secondary,
}

/// 持有 flock 的文件描述符，直到进程退出（避免函数返回即释放锁）。
static LOCK_FILE: OnceLock<std::fs::File> = OnceLock::new();
/// 标记本进程正在让位给「窗口重建」的新进程，退出时不得再删它刚建的 socket。
static RESPAWNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return p;
        }
    }
    PathBuf::from("/tmp")
}

/// 纯 Rust 读取当前 uid，用于隔离不同用户的锁与 socket，无需额外依赖。
fn uid() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .map(str::to_string)
        })
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "default".into()))
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join(format!("kylin-cleaner-{}.sock", uid()))
}

fn lock_path() -> PathBuf {
    runtime_dir().join(format!("kylin-cleaner-{}.lock", uid()))
}

/// 尝试成为主实例。返回 `Secondary` 时调用方应打印提示并直接退出。
pub fn acquire(tx: Sender<Command>) -> std::io::Result<Acquire> {
    let lp = lock_path();
    if let Some(parent) = lp.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        // 锁文件只用于 flock，不写内容，显式禁止截断以表明这是有意为之。
        .truncate(false)
        .open(&lp)?;
    let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if !held {
        notify(&socket_path(), Command::Show);
        return Ok(Acquire::Secondary);
    }
    let _ = LOCK_FILE.set(file);

    // 已持有互斥锁，此时残留的 socket 一定属于已退出进程，可安全清理。
    let sp = socket_path();
    if sp.exists() {
        let _ = std::fs::remove_file(&sp);
    }
    let listener = UnixListener::bind(&sp)?;
    std::thread::spawn(move || serve(listener, tx));
    Ok(Acquire::Primary)
}

fn serve(listener: UnixListener, tx: Sender<Command>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_ok() {
            if let Some(cmd) = Command::parse(line.trim()) {
                let _ = tx.send(cmd);
            }
        }
        let _ = stream.write_all(b"ok\n");
    }
}

/// 通知主实例；主实例刚拿到锁、socket 尚未 bind 完成时做短暂重试。
fn notify(path: &Path, cmd: Command) -> bool {
    for _ in 0..10 {
        if let Ok(mut stream) = UnixStream::connect(path) {
            let _ = writeln!(stream, "{}", cmd.as_str());
            let _ = stream.flush();
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// 主动释放 flock（fd 仍由 OnceLock 持有，进程结束时会再次自动释放）。
/// 供「Wayland 下窗口销毁后重建 GUI 进程」使用：新进程必须能成为主实例。
pub fn release_lock() {
    if let Some(file) = LOCK_FILE.get() {
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub fn mark_respawning() {
    RESPAWNING.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_respawning() -> bool {
    RESPAWNING.load(std::sync::atomic::Ordering::Relaxed)
}

/// 退出时清理 socket 文件；锁文件保留（flock 随 fd 关闭自动释放，删除反而会产生竞态）。
pub fn cleanup() {
    if !is_respawning() {
        let _ = std::fs::remove_file(socket_path());
    }
}
