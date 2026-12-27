//! 发行版 / 内核 / glibc / 架构 / KYSEC / 权限探测
use serde::{Deserialize, Serialize};
use std::fs;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemEnv {
    pub os_pretty: String,
    pub os_id: String,
    pub kernel: String,
    pub arch: String,
    pub glibc: String,
    pub uid: u32,
    pub is_root: bool,
    pub kysec_status: String,
    pub pkexec_available: bool,
    pub desktop: String,
}

fn cmd_output(prog: &str, args: &[&str]) -> String {
    Command::new(prog)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// 按字符安全截断（直接按字节切片会在中文字符中间 panic）
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max).collect() }
}

fn os_release_value(key: &str) -> String {
    fs::read_to_string("/etc/os-release")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_once('='))
        .map(|(_, v)| v.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

pub fn detect() -> SystemEnv {
    let glibc = cmd_output("ldd", &["--version"])
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .last()
        .unwrap_or("unknown")
        .to_string();

    let kysec_status = if cmd_output("getstatus", &[]).is_empty() {
        "未启用或未安装 getstatus".to_string()
    } else {
        let raw = Command::new("getstatus")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        truncate_chars(&raw, 240)
    };

    let desktop = match std::env::var("XDG_CURRENT_DESKTOP") {
        Ok(v) if !v.is_empty() => v,
        _ => "UKUI/DDE".to_string(),
    };

    SystemEnv {
        os_pretty: os_release_value("PRETTY_NAME"),
        os_id: os_release_value("ID"),
        kernel: cmd_output("uname", &["-r"]),
        arch: cmd_output("uname", &["-m"]),
        glibc,
        uid: unsafe { libc_uid() },
        is_root: unsafe { libc_uid() } == 0,
        kysec_status,
        pkexec_available: !cmd_output("which", &["pkexec"]).is_empty(),
        desktop,
    }
}

unsafe fn libc_uid() -> u32 {
    // 直接读 getuid() 的 libc 符号，避免额外依赖
    extern "C" { fn getuid() -> u32; }
    getuid()
}

/// 生成环境摘要（供 UI 与 CLI 展示）
pub fn summary(e: &SystemEnv) -> String {
    format!(
        "{} | {} | 内核 {} | glibc {} | UID {} | 桌面 {}",
        e.os_pretty, e.arch, e.kernel, e.glibc, e.uid, e.desktop
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_chars_中文不panic且按字符计数() {
        let s = "银河麒麟安全中心".repeat(40);
        let out = truncate_chars(&s, 240);
        assert_eq!(out.chars().count(), 240);
        assert_eq!(truncate_chars("你好", 10), "你好");
        assert_eq!(truncate_chars("", 5), "");
    }

}
