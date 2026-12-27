//! 统一执行流水线：扫描 → 计划(带风险) → 预览 → 确认 → 备份 → 执行 → 审计
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{autostart, memory, process, scanner, services, Risk};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanItem {
    pub id: String,
    pub module: String,
    pub title: String,
    pub detail: String,
    pub estimate: String,
    pub risk: Risk,
    pub command: String,
    pub needs_root: bool,
}

/// 根据只读体检结果生成按风险三级排序的建议清单
pub fn build_advice(
    mem: &memory::MemoryInfo,
    zombies: &[process::ZombieProcess],
    caches: &scanner::CacheSummary,
    autostarts: &[autostart::AutostartEntry],
    services: &[services::ServiceEntry],
) -> Vec<PlanItem> {
    let mut out = Vec::new();
    let reclaim = mem.reclaimable_kb();
    if reclaim > 64 * 1024 {
        out.push(PlanItem {
            id: "mem.drop_caches".into(),
            module: "内存释放".into(),
            title: format!("释放可回收缓存 {}", memory::format_kb(reclaim)),
            detail: "仅清理干净的 PageCache / dentry / inode，不影响应用数据，执行前先 sync".into(),
            estimate: memory::format_kb(reclaim),
            risk: Risk::Low,
            command: memory::drop_caches_plan(1),
            needs_root: true,
        });
    }
    for c in &caches.entries {
        if c.size_bytes > 10 * 1024 * 1024 {
            out.push(PlanItem {
                id: format!("cache.{}", c.name),
                module: "大文件与垃圾".into(),
                title: format!("清理{} ({})", c.name, scanner::format_bytes(c.size_bytes)),
                detail: format!("路径 {}；默认移入回收站，可还原", c.path),
                estimate: scanner::format_bytes(c.size_bytes),
                risk: c.risk,
                command: format!("trash-put {}", c.path),
                needs_root: c.path.starts_with("/var"),
            });
        }
    }
    if !zombies.is_empty() {
        // 只报告父进程分布，不生成批量 kill 命令：向未知父进程（可能为 root）发信号
        // 需要提权且与"分级处置"设计矛盾，具体处置交由进程页逐个评估
        let parents: String = zombies.iter()
            .map(|z| format!("{}({})", z.ppid, z.parent_comm))
            .collect::<Vec<_>>().join(", ");
        out.push(PlanItem {
            id: "proc.zombie".into(),
            module: "僵尸进程".into(),
            title: format!("发现 {} 个僵尸进程", zombies.len()),
            detail: format!("僵尸不可直接 kill；父进程: {}。需逐个评估：向父进程发 SIGCHLD 促其 waitpid，或确认非关键后终止父进程", parents),
            estimate: format!("{} 个 PID", zombies.len()),
            risk: Risk::Medium,
            command: "(在进程页逐个评估处置，不批量执行)".into(),
            needs_root: false,
        });
    }
    let disabled_count = autostarts.iter().filter(|a| a.enabled && !a.protected).count();
    if disabled_count > 0 {
        out.push(PlanItem {
            id: "autostart.review".into(),
            module: "启动项管理".into(),
            title: format!("{} 项可评估的开机自启", disabled_count),
            detail: "用户级 XDG 采用 Hidden=true 可逆覆盖，不删除原文件".into(),
            estimate: format!("{} 项", disabled_count),
            risk: Risk::Low,
            command: "写入 ~/.config/autostart/<name>.desktop (Hidden=true)".into(),
            needs_root: false,
        });
    }
    let idle_running = services.iter().filter(|s| s.active_state == "active" && !s.enabled && !s.protected).count();
    if idle_running > 0 {
        out.push(PlanItem {
            id: "service.run_once".into(),
            module: "系统服务管理".into(),
            title: format!("{} 个一次性运行服务可评估停止", idle_running),
            detail: "运行态 stop 与自启态 enable/disable 正交，默认不 mask".into(),
            estimate: format!("{} 项", idle_running),
            risk: Risk::Medium,
            command: "org.freedesktop.systemd1.Manager.StopUnit".into(),
            needs_root: true,
        });
    }
    // 按风险排序：低风险在前，高风险在后
    out.sort_by_key(|p| match p.risk { Risk::Low => 0, Risk::Medium => 1, Risk::High => 2 });
    out
}

pub fn backup_dir() -> PathBuf {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    PathBuf::from(format!("/var/backups/kylin-cleaner/{}", ts))
}

pub fn append_audit(line: &str) -> std::io::Result<()> {
    let dir = "/var/log/kylin-cleaner";
    fs::create_dir_all(dir)?;
    use std::io::Write;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(format!("{}/audit.log", dir))?;
    writeln!(f, "{} {}", timestamp(), line)
}

fn timestamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{}", secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Risk;

    #[test]
    fn build_advice_按风险升序且僵尸不生成批量kill() {
        let mem = memory::MemoryInfo { total_kb: 8_000_000, available_kb: 4_000_000,
            buffers_kb: 100_000, cached_kb: 100_000, sreclaimable_kb: 50_000, ..Default::default() };
        let zombies = vec![process::ZombieProcess { pid: 100, ppid: 999, comm: "z".into(),
            parent_comm: "bash".into(), state: 'Z' }];
        let caches = scanner::CacheSummary { entries: vec![scanner::CacheEntry {
            name: "APT 缓存".into(), path: "/var/cache/apt/archives".into(), size_bytes: 100 * 1024 * 1024,
            risk: Risk::Medium }], total_bytes: 100 * 1024 * 1024 };
        let advice = build_advice(&mem, &zombies, &caches, &[], &[]);
        assert!(advice.len() >= 3);
        // 风险排序非递减
        let rank = |r: Risk| match r { Risk::Low => 0, Risk::Medium => 1, Risk::High => 2 };
        assert!(advice.windows(2).all(|w| rank(w[0].risk) <= rank(w[1].risk)));
        // 僵尸建议不含 kill 命令
        let z = advice.iter().find(|p| p.id == "proc.zombie").unwrap();
        assert!(!z.command.contains("kill "));
        assert!(z.detail.contains("SIGCHLD"));
    }
}
