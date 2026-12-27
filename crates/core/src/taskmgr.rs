//! 任务管理器数据采集 —— 适配麒麟 V10 / UOS（Linux `/proc` 与 `/sys`）
//!
//! 参考 Argus（AGPL-3.0，Windows 任务管理器）的**信息架构**（概况带迷你曲线、
//! 进程表、性能详情、连接表），但指标口径按 Linux 内核暴露的计数重新实现：
//!
//! | 指标 | 数据源 | 口径 |
//! | --- | --- | --- |
//! | CPU 总/每核占用 | `/proc/stat` | 两次采样 `1 - Δidle/Δtotal`，USER_HZ 不参与 |
//! | 进程 CPU | `/proc/<pid>/stat` utime+stime | `(Δticks / 100) / Δ秒 * 100`，多核可 >100% |
//! | 内存 | `/proc/meminfo` | 已用 = MemTotal - MemAvailable；含缓存口径单列 |
//! | 进程内存 | `/proc/<pid>/status` VmRSS | 常驻集（含共享页，非 Windows 专用工作集） |
//! | 网络速率 | `/proc/net/dev` | 排除 `lo`，`Δbytes/Δ秒` |
//! | 磁盘速率 | `/proc/diskstats` | `Δsectors × 512 / Δ秒`，排除 loop/ram |
//! | 连接 | `/proc/net/{tcp,tcp6,udp,udp6}` + `/proc/<pid>/fd` | inode → `socket:[inode]` 反查所属进程 |
//! | 温度/频率 | `/sys/class/thermal`、`cpufreq` | 缺失时返回 None（信创机型常无传感器） |
//! | 分区容量 | `df -P -B1` | 排除 tmpfs/devtmpfs |
//!
//! 全部只读；`sample()` 内部保存上一次样本用于差分，首次调用给出 0 值。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;

/// Linux USER_HZ（麒麟 V10 SP1 aarch64 / x86_64 均为 100）。
const USER_HZ: f64 = 100.0;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CpuInfo {
    pub total_pct: f32,
    pub per_core_pct: Vec<f32>,
    pub freq_mhz: Option<u32>,
    pub temp_c: Option<f32>,
    pub cores: u32,
    pub loadavg: [f32; 3],
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemInfo {
    pub total_kb: u64,
    pub available_kb: u64,
    pub used_kb: u64,
    pub cached_kb: u64,
    pub buffers_kb: u64,
    pub swap_total_kb: u64,
    pub swap_used_kb: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IoInfo {
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub net_iface: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessEntry {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    pub cmdline: String,
    pub state: char,
    pub state_label: String,
    pub cpu_pct: f32,
    pub mem_kb: u64,
    pub threads: u32,
    pub fds: u32,
    pub nice: i32,
    pub uid: u32,
    pub user: String,
    /// PID 1 / 内核线程（ppid=2）等不可结束项，Helper 侧还有二次校验
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connection {
    pub proto: String,
    pub local: String,
    pub remote: String,
    pub state: String,
    pub inode: u64,
    pub pid: Option<u32>,
    pub comm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskUsage {
    pub mount: String,
    pub fs: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub cpu: CpuInfo,
    pub mem: MemInfo,
    pub io: IoInfo,
    pub processes: Vec<ProcessEntry>,
    pub connections: Vec<Connection>,
    pub disks: Vec<DiskUsage>,
    pub process_count: usize,
    pub thread_count: u64,
    pub fd_count: u64,
    pub tcp_count: usize,
    pub listen_count: usize,
}

/// socket inode → (PID, 进程名)，由 /proc/<pid>/fd 的 socket:[inode] 反查得到
type SocketMap = HashMap<u64, (u32, String)>;
/// PID → 累计 utime+stime，用于两次采样算进程 CPU
type TickMap = HashMap<u32, u64>;
type ProcessScan = (Vec<ProcessEntry>, SocketMap, TickMap);

#[derive(Default)]
struct Prev {
    instant: Option<Instant>,
    cpu: HashMap<String, (u64, u64)>,
    proc_ticks: TickMap,
    net: (u64, u64),
    disk: (u64, u64),
}

static PREV: Mutex<Option<Prev>> = Mutex::new(None);

const PROCESS_LIMIT: usize = 400;
const CONNECTION_LIMIT: usize = 600;

/// 一次性采集全部指标；两次调用间隔用于计算速率（建议 1 秒）。
pub fn sample() -> Snapshot {
    let mut prev_guard = PREV.lock().unwrap_or_else(|e| e.into_inner());
    let prev = prev_guard.take().unwrap_or_default();
    let elapsed = prev.instant.map(|t| t.elapsed().as_secs_f64()).unwrap_or(1.0).max(0.2);

    let (cpu_ticks, cpu) = read_cpu(&prev);
    let mem = read_mem();
    let (net_now, net_iface) = read_net_dev();
    let disk_now = read_diskstats();
    let io = IoInfo {
        disk_read_bps: rate(disk_now.0, prev.disk.0, elapsed),
        disk_write_bps: rate(disk_now.1, prev.disk.1, elapsed),
        net_rx_bps: rate(net_now.0, prev.net.0, elapsed),
        net_tx_bps: rate(net_now.1, prev.net.1, elapsed),
        net_iface,
    };

    let (processes, socket_map, proc_ticks) = read_processes(&prev, elapsed);
    let connections = read_connections(&socket_map);
    let disks = read_disks();

    let process_count = processes.len();
    let thread_count = processes.iter().map(|p| p.threads as u64).sum();
    let fd_count = processes.iter().map(|p| p.fds as u64).sum();
    let tcp_count = connections.iter().filter(|c| c.proto.starts_with("TCP")).count();
    let listen_count = connections.iter().filter(|c| c.state == "监听").count();

    *prev_guard = Some(Prev {
        instant: Some(Instant::now()),
        cpu: cpu_ticks,
        proc_ticks,
        net: net_now,
        disk: disk_now,
    });
    drop(prev_guard);

    Snapshot {
        cpu, mem, io, processes, connections, disks,
        process_count, thread_count, fd_count, tcp_count, listen_count,
    }
}

fn rate(now: u64, before: u64, elapsed: f64) -> f64 {
    if before == 0 { 0.0 } else { now.saturating_sub(before) as f64 / elapsed }
}

fn read_cpu(prev: &Prev) -> (HashMap<String, (u64, u64)>, CpuInfo) {
    let mut ticks = HashMap::new();
    let text = fs::read_to_string("/proc/stat").unwrap_or_default();
    for line in text.lines() {
        if !line.starts_with("cpu") { continue; }
        let mut it = line.split_whitespace();
        let label = it.next().unwrap_or("").to_string();
        let v: Vec<u64> = it.filter_map(|x| x.parse().ok()).collect();
        if v.len() < 4 { continue; }
        let total: u64 = v.iter().sum();
        let idle = v[3] + v.get(4).copied().unwrap_or(0); // idle + iowait
        ticks.insert(label, (total, idle));
    }
    let mut per_core = Vec::new();
    for i in 0..ticks.len().saturating_sub(1) {
        let key = format!("cpu{i}");
        if let Some(&(t, id)) = ticks.get(&key) {
            per_core.push(delta_pct(prev.cpu.get(&key), t, id));
            if per_core.len() >= 64 { break; }
        }
    }
    let total_pct = ticks.get("cpu").map(|&(t, id)| delta_pct(prev.cpu.get("cpu"), t, id)).unwrap_or(0.0);
    let loadavg = fs::read_to_string("/proc/loadavg").ok().and_then(|s| {
        let v: Vec<f32> = s.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
        if v.len() == 3 { Some([v[0], v[1], v[2]]) } else { None }
    }).unwrap_or([0.0; 3]);
    let uptime_secs = fs::read_to_string("/proc/uptime").ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0) as u64;
    let freq_mhz = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq").ok()
        .and_then(|s| s.trim().parse::<u32>().ok()).map(|khz| khz / 1000);
    let temp_c = fs::read_dir("/sys/class/thermal").ok().and_then(|rd| {
        rd.flatten().filter_map(|e| {
            let t = fs::read_to_string(e.path().join("temp")).ok()?;
            t.trim().parse::<f32>().ok().map(|m| m / 1000.0)
        }).max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    });
    let cores = per_core.len() as u32;
    (ticks, CpuInfo { total_pct, per_core_pct: per_core, freq_mhz, temp_c, cores, loadavg, uptime_secs })
}

fn delta_pct(before: Option<&(u64, u64)>, total: u64, idle: u64) -> f32 {
    match before {
        Some(&(pt, pi)) => {
            let dt = total.saturating_sub(pt);
            let di = idle.saturating_sub(pi);
            if dt == 0 { 0.0 } else { (100.0 * (1.0 - di as f64 / dt as f64)).clamp(0.0, 100.0) as f32 }
        }
        None => 0.0,
    }
}

fn read_mem() -> MemInfo {
    let mut m = MemInfo::default();
    if let Ok(s) = fs::read_to_string("/proc/meminfo") {
        for line in s.lines() {
            let mut it = line.split_whitespace();
            let key = it.next().unwrap_or("");
            let kb = it.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            match key {
                "MemTotal:" => m.total_kb = kb,
                "MemAvailable:" => m.available_kb = kb,
                "Cached:" => m.cached_kb = kb,
                "Buffers:" => m.buffers_kb = kb,
                "SwapTotal:" => m.swap_total_kb = kb,
                _ => {}
            }
        }
        let swap_free = s.lines().find_map(|l| {
            let mut it = l.split_whitespace();
            if it.next() == Some("SwapFree:") { it.next()?.parse::<u64>().ok() } else { None }
        }).unwrap_or(0);
        m.swap_used_kb = m.swap_total_kb.saturating_sub(swap_free);
    }
    m.used_kb = m.total_kb.saturating_sub(m.available_kb);
    m
}

fn read_net_dev() -> ((u64, u64), String) {
    let mut rx = 0u64;
    let mut tx = 0u64;
    let mut iface = String::new();
    if let Ok(s) = fs::read_to_string("/proc/net/dev") {
        for line in s.lines().skip(2) {
            let Some((name, rest)) = line.split_once(':') else { continue };
            let name = name.trim();
            if name == "lo" { continue; }
            let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() < 9 { continue; }
            rx += v[0];
            tx += v[8];
            if iface.is_empty() { iface = name.to_string(); }
        }
    }
    ((rx, tx), iface)
}

fn read_diskstats() -> (u64, u64) {
    let mut read_b = 0u64;
    let mut write_b = 0u64;
    if let Ok(s) = fs::read_to_string("/proc/diskstats") {
        for line in s.lines() {
            let v: Vec<&str> = line.split_whitespace().collect();
            if v.len() < 10 { continue; }
            let dev = v[2];
            if dev.starts_with("loop") || dev.starts_with("ram") { continue; }
            let rs = v[5].parse::<u64>().unwrap_or(0);
            let ws = v[9].parse::<u64>().unwrap_or(0);
            read_b += rs.saturating_mul(512);
            write_b += ws.saturating_mul(512);
        }
    }
    (read_b, write_b)
}

/// 解析 `/proc/<pid>/stat`（comm 可能含空格与右括号），返回 rparen 之后的字段数组。
fn stat_fields(s: &str) -> Vec<&str> {
    match s.rfind(')') {
        Some(i) => s[i + 1..].split_whitespace().collect(),
        None => vec![],
    }
}

fn comm_from_stat(s: &str) -> String {
    s.split_once('(').and_then(|(_, r)| r.rsplit_once(')')).map(|(c, _)| c.to_string()).unwrap_or_default()
}

fn state_label(c: char) -> &'static str {
    match c {
        'R' => "运行", 'S' => "睡眠", 'D' => "不可中断", 'Z' => "僵尸",
        'T' | 't' => "已暂停", 'I' => "空闲内核", 'X' | 'x' => "已退出", _ => "未知",
    }
}

fn uid_user(uid: u32) -> String {
    if uid == 0 { return "root".into(); }
    // 不调用 NSS，避免依赖系统用户库；仅用 /etc/passwd 做只读名字查询
    fs::read_to_string("/etc/passwd").ok().and_then(|s| {
        s.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() > 2 && f[2].parse::<u32>().ok() == Some(uid) { Some(f[0].to_string()) } else { None }
        })
    }).unwrap_or_else(|| uid.to_string())
}

fn read_processes(prev: &Prev, elapsed: f64) -> ProcessScan {
    let mut out = Vec::new();
    let mut sockets = HashMap::new();
    let mut ticks = HashMap::new();
    // /etc/passwd 每次采样只解析一次，避免逐进程重复读文件（400 次/秒的浪费）
    let mut users: HashMap<u32, String> = HashMap::new();
    let Ok(rd) = fs::read_dir("/proc") else { return (out, sockets, ticks) };
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let base = format!("/proc/{pid}");
        let Ok(stat) = fs::read_to_string(format!("{base}/stat")) else { continue };
        let f = stat_fields(&stat);
        if f.len() < 18 { continue; }
        let state = f[0].chars().next().unwrap_or('?');
        let ppid = f[1].parse::<u32>().unwrap_or(0);
        let utime = f[11].parse::<u64>().unwrap_or(0);
        let stime = f[12].parse::<u64>().unwrap_or(0);
        let nice = f[16].parse::<i32>().unwrap_or(0);
        let threads = f[17].parse::<u32>().unwrap_or(1);
        let total_ticks = utime + stime;
        ticks.insert(pid, total_ticks);
        let cpu_pct = match prev.proc_ticks.get(&pid) {
            Some(&p) => (total_ticks.saturating_sub(p) as f64 / USER_HZ / elapsed * 100.0).clamp(0.0, 1600.0) as f32,
            None => 0.0,
        };
        let status = fs::read_to_string(format!("{base}/status")).unwrap_or_default();
        let mem_kb = status.lines().find_map(|l| {
            let mut it = l.split_whitespace();
            if it.next() == Some("VmRSS:") { it.next()?.parse::<u64>().ok() } else { None }
        }).unwrap_or(0);
        let uid = status.lines().find_map(|l| {
            let mut it = l.split_whitespace();
            if it.next() == Some("Uid:") { it.next()?.parse::<u32>().ok() } else { None }
        }).unwrap_or(0);
        let cmdline = fs::read(format!("{base}/cmdline")).ok()
            .map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().to_string())
            .unwrap_or_default();
        let comm = comm_from_stat(&stat);
        // fd 目录既是 FD 计数，也是 socket inode → 进程的反查来源
        let mut fds = 0u32;
        if let Ok(fdr) = fs::read_dir(format!("{base}/fd")) {
            for fd in fdr.flatten() {
                fds += 1;
                if let Ok(link) = fs::read_link(fd.path()) {
                    let t = link.to_string_lossy();
                    if let Some(inner) = t.strip_prefix("socket:[").and_then(|x| x.strip_suffix(']')) {
                        if let Ok(inode) = inner.parse::<u64>() {
                            sockets.entry(inode).or_insert_with(|| (pid, comm.clone()));
                        }
                    }
                }
            }
        }
        out.push(ProcessEntry {
            pid, ppid, comm: comm.clone(), cmdline, state,
            state_label: state_label(state).to_string(), cpu_pct, mem_kb, threads, fds, nice,
            uid,
            user: users.entry(uid).or_insert_with(|| uid_user(uid)).clone(),
            protected: pid <= 1 || ppid == 2,
        });
        if out.len() >= PROCESS_LIMIT { break; }
    }
    out.sort_by(|a, b| b.cpu_pct.partial_cmp(&a.cpu_pct).unwrap_or(std::cmp::Ordering::Equal));
    (out, sockets, ticks)
}

/// `/proc/net/tcp` 的 IPv4 地址为小端 32 位十六进制。
fn parse_ipv4(hex: &str) -> String {
    let Ok(v) = u32::from_str_radix(hex, 16) else { return hex.to_string() };
    let b = v.to_le_bytes();
    format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
}

/// IPv6 为 4 组 32 位小端序十六进制，按 4 字节一组反转。
fn parse_ipv6(hex: &str) -> String {
    if hex.len() != 32 { return hex.to_string(); }
    let mut bytes = [0u8; 16];
    for i in 0..4 {
        let part = &hex[i * 8..(i + 1) * 8];
        let Ok(v) = u32::from_str_radix(part, 16) else { return hex.to_string() };
        bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let groups: Vec<String> = (0..8)
        .map(|i| format!("{:x}", u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]])))
        .collect();
    // RFC 5952 式最长连续零段压缩（仅显示用，不追求完整规范化）
    let mut best = (0usize, 0usize);
    let mut i = 0;
    while i < 8 {
        if groups[i] == "0" {
            let start = i;
            while i < 8 && groups[i] == "0" { i += 1; }
            if i - start > best.1 { best = (start, i - start); }
        } else { i += 1; }
    }
    if best.1 >= 2 {
        let left = groups[..best.0].join(":");
        let right = groups[best.0 + best.1..].join(":");
        match (left.is_empty(), right.is_empty()) {
            (true, true) => "::".into(),
            (true, false) => format!("::{right}"),
            (false, true) => format!("{left}::"),
            (false, false) => format!("{left}::{right}"),
        }
    } else {
        groups.join(":")
    }
}

fn tcp_state(hex: &str) -> &'static str {
    match hex {
        "01" => "已连接", "02" => "SYN 已发送", "03" => "SYN 已接收",
        "04" => "FIN 等待 1", "05" => "FIN 等待 2", "06" => "等待关闭",
        "07" => "已关闭", "08" => "关闭等待", "09" => "最后确认",
        "0A" => "监听", "0B" => "正在关闭", _ => "未知",
    }
}

fn read_net_table(path: &str, proto: &str, v6: bool, sockets: &SocketMap, out: &mut Vec<Connection>) {
    let Ok(s) = fs::read_to_string(path) else { return };
    for line in s.lines().skip(1) {
        if out.len() >= CONNECTION_LIMIT { break; }
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 { continue; }
        let (local_ip, local_port) = f[1].split_once(':').unwrap_or((f[1], "0"));
        let (remote_ip, remote_port) = f[2].split_once(':').unwrap_or((f[2], "0"));
        let ip = |x: &str| if v6 { parse_ipv6(x) } else { parse_ipv4(x) };
        let port = |x: &str| u16::from_str_radix(x, 16).unwrap_or(0);
        let inode = f[9].parse::<u64>().unwrap_or(0);
        let (pid, comm) = sockets.get(&inode).cloned().unwrap_or((0, "—".into()));
        out.push(Connection {
            proto: proto.into(),
            local: format!("{}:{}", ip(local_ip), port(local_port)),
            remote: format!("{}:{}", ip(remote_ip), port(remote_port)),
            state: if proto.starts_with("TCP") { tcp_state(f[3]).into() } else { "无连接".into() },
            inode,
            pid: if pid > 0 { Some(pid) } else { None },
            comm: if pid > 0 { comm } else { "—".into() },
        });
    }
}

fn read_connections(sockets: &SocketMap) -> Vec<Connection> {
    let mut out = Vec::new();
    for (p, proto, v6) in [
        ("/proc/net/tcp", "TCP", false),
        ("/proc/net/tcp6", "TCP6", true),
        ("/proc/net/udp", "UDP", false),
        ("/proc/net/udp6", "UDP6", true),
    ] {
        read_net_table(p, proto, v6, sockets, &mut out);
    }
    out
}

fn read_disks() -> Vec<DiskUsage> {
    let Ok(o) = Command::new("df").args(["-P", "-B1", "-x", "tmpfs", "-x", "devtmpfs"]).output() else { return vec![] };
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(&o.stdout).lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 { continue; }
        out.push(DiskUsage {
            fs: f[0].into(),
            total_bytes: f[1].parse().unwrap_or(0),
            used_bytes: f[2].parse().unwrap_or(0),
            avail_bytes: f[3].parse().unwrap_or(0),
            mount: f[5].into(),
        });
    }
    out
}

pub fn fmt_bytes(b: u64) -> String {
    let v = b as f64;
    if b < 1024 { format!("{b} B") }
    else if b < 1024 * 1024 { format!("{:.1} KB", v / 1024.0) }
    else if b < 1024 * 1024 * 1024 { format!("{:.1} MB", v / 1024.0 / 1024.0) }
    else { format!("{:.2} GB", v / 1024.0 / 1024.0 / 1024.0) }
}

pub fn fmt_rate(bps: f64) -> String {
    format!("{}/s", fmt_bytes(bps.max(0.0) as u64))
}

pub fn fmt_uptime(secs: u64) -> String {
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 { format!("{d} 天 {h} 小时 {m} 分") } else { format!("{h} 小时 {m} 分") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_解析含括号的comm() {
        let s = "1234 (my (weird) proc) S 2 0 0 0 0 0 0 0 0 0 100 50 0 0 0 3 8";
        let f = stat_fields(s);
        assert_eq!(f[0], "S");
        assert_eq!(f[1], "2");
        assert_eq!(f[11], "100");
        assert_eq!(f[12], "50");
        assert_eq!(f[16], "3");
        assert_eq!(f[17], "8");
        assert_eq!(comm_from_stat(s), "my (weird) proc");
    }

    #[test]
    fn ipv4_小端十六进制转换() {
        assert_eq!(parse_ipv4("0100007F"), "127.0.0.1");
        assert_eq!(parse_ipv4("00000000"), "0.0.0.0");
        assert_eq!(parse_ipv4("0101A8C0"), "192.168.1.1");
    }

    #[test]
    fn ipv6_全零与回环() {
        assert_eq!(parse_ipv6("00000000000000000000000000000000"), "::");
        assert_eq!(parse_ipv6("00000000000000000000000001000000"), "::1");
    }

    #[test]
    fn tcp状态映射与cpu差值() {
        assert_eq!(tcp_state("0A"), "监听");
        assert_eq!(tcp_state("01"), "已连接");
        assert_eq!(delta_pct(Some(&(100, 80)), 200, 120), 60.0);
        assert_eq!(delta_pct(None, 200, 120), 0.0);
    }

    #[test]
    fn 内存口径_已用等于总量减可用() {
        let m = read_mem();
        assert!(m.total_kb > 0, "本机 /proc/meminfo 应可读");
        assert_eq!(m.used_kb, m.total_kb - m.available_kb);
        assert!(m.available_kb <= m.total_kb);
    }

    #[test]
    fn 格式化单位() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.0 KB");
        assert_eq!(fmt_uptime(90061), "1 天 1 小时 1 分");
    }

    #[test]
    fn 首次采样返回可读快照() {
        let s = sample();
        assert!(s.cpu.cores > 0, "应识别到 CPU 核心");
        assert!(!s.processes.is_empty(), "应列出进程");
        assert_eq!(s.process_count, s.processes.len());
        assert!(s.processes.iter().all(|p| p.pid > 0));
    }
}
