//! 僵尸进程诊断（僵尸不可直接 kill，只能促使父进程 waitpid）
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZombieProcess {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    pub parent_comm: String,
    pub state: char,
}

fn proc_comm(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{}/comm", pid))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "?".to_string())
}

/// 从 /proc/<pid>/stat 解析状态与 ppid
fn parse_stat(content: &str) -> Option<(char, u32)> {
    let rparen = content.rfind(')')?;
    let rest = content[rparen + 1..].trim();
    let mut it = rest.split_whitespace();
    let state = it.next()?.chars().next()?;
    let ppid = it.next()?.parse::<u32>().ok()?;
    Some((state, ppid))
}

pub fn scan_zombies() -> Vec<ZombieProcess> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else { return out };
    for e in entries.flatten() {
        let name = e.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", pid)) else { continue };
        let Some((state, ppid)) = parse_stat(&stat) else { continue };
        if state == 'Z' {
            let comm = stat
                .split_once('(')
                .and_then(|(_, r)| r.rsplit_once(')'))
                .map(|(c, _)| c.to_string())
                .unwrap_or_else(|| proc_comm(pid));
            out.push(ZombieProcess {
                pid,
                ppid,
                comm,
                parent_comm: proc_comm(ppid),
                state,
            });
        }
    }
    out.sort_by_key(|z| z.pid);
    out
}

/// 僵尸进程处置建议（分级，不直接杀僵尸）
pub fn advice(z: &ZombieProcess) -> &'static str {
    if z.ppid <= 1 {
        "父进程为 PID 1 / init，僵尸由系统回收，请勿操作"
    } else {
        "一级：向父进程发送 SIGCHLD 促其 waitpid；二级：确认父进程非关键后谨慎终止"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stat_含括号与空格的comm() {
        // /proc/<pid>/stat 中 comm 被括号包裹，且可能含空格与右括号
        let stat = "1234 (my (weird) proc) Z 1 0 0 0";
        assert_eq!(parse_stat(stat), Some(('Z', 1)));
        assert_eq!(parse_stat("42 (kworker/0:1) S 2 0 0"), Some(('S', 2)));
        assert_eq!(parse_stat("bad line"), None);
        assert_eq!(parse_stat(""), None);
    }

    #[test]
    fn 僵尸建议_区分pid1与普通父进程() {
        let init_z = ZombieProcess { pid: 9, ppid: 1, comm: "a".into(), parent_comm: "init".into(), state: 'Z' };
        assert!(advice(&init_z).contains("请勿操作"));
        let user_z = ZombieProcess { pid: 10, ppid: 2000, comm: "b".into(), parent_comm: "bash".into(), state: 'Z' };
        assert!(advice(&user_z).contains("SIGCHLD"));
    }
}
