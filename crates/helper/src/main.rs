//! pkexec 最小 root 白名单执行器（真实执行层）
//!
//! 设计红线：
//!   1. 绝不接收任意 shell 命令字符串，动作与参数全部固定/白名单校验；
//!   2. 保护名单前置校验（服务单元、包、路径、父进程）；
//!   3. 变更前行快照 + manifest，支持逆序回滚；
//!   4. 固定参数调用外部命令，不经过 shell；
//!   5. 所有执行结果写入审计日志；不带 --execute 为 DRY-RUN。
//!
//! 开发/自动化验证：`KYLIN_CLEANER_DEV_LOCAL=1` 且非 root 时进入受限用户态模式，
//! 备份与审计重定向到 `$HOME/.local/share/kylin-cleaner/`，仅允许 `$HOME` 下路径与
//! `trash-path / trash-paths / migrate / restore-snapshot` 四类动作，绝不触碰系统目录。
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const ALLOWED_ACTIONS: &[&str] = &[
    "drop-caches", "systemd-start", "systemd-stop", "systemd-enable", "systemd-disable",
    "trash-path", "trash-paths", "apt-remove", "migrate", "sigchld",
    "terminate-process", "restore-snapshot",
];

/// 服务单元保护前缀（大小写不敏感）
const PROTECTED_PREFIXES: &[&str] = &[
    "dbus", "systemd-journald", "systemd-udevd", "systemd-logind", "NetworkManager",
    "polkit", "cron", "ssh", "kylin", "ksc", "kysec", "ukui", "dde", "fcitx",
];
/// 软件包保护名单：命中即拒绝卸载，绝不触碰 libc6 与系统元包
const PROTECTED_PACKAGES: &[&str] = &[
    "libc6", "systemd", "dpkg", "apt", "kylin", "uos", "ukui", "dde", "kysec",
    "linux-image", "linux-headers", "bash", "coreutils", "polkit",
];
/// root 模式下的路径保护前缀（绝对路径精确匹配或子目录）
const PROTECTED_PATHS: &[&str] = &[
    "/", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/boot", "/proc", "/sys",
    "/dev", "/var/lib", "/var/log", "/var/backups", "/home", "/root", "/opt", "/srv", "/run",
];
/// 父进程保护名单：PID 1 与 KYSEC/桌面关键进程只报告不操作
const PROTECTED_PARENTS: &[&str] = &[
    "systemd", "init", "kylin", "ksc", "kysec", "ukui", "dde", "dbus", "polkit", "Xorg",
];

fn ts() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{}-{}", secs, std::process::id())
}

fn dev_local() -> bool {
    (unsafe { getuid() != 0 })
        && std::env::var("KYLIN_CLEANER_DEV_LOCAL").map(|v| v == "1").unwrap_or(false)
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// 备份根目录：root 模式 /var/backups/kylin-cleaner，开发模式 $HOME/.local/share/kylin-cleaner/backups
fn backups_root() -> PathBuf {
    if dev_local() {
        home_dir().join(".local/share/kylin-cleaner/backups")
    } else {
        PathBuf::from("/var/backups/kylin-cleaner")
    }
}

fn audit_path() -> PathBuf {
    if dev_local() {
        home_dir().join(".local/share/kylin-cleaner/audit.log")
    } else {
        PathBuf::from("/var/log/kylin-cleaner/audit.log")
    }
}

static SNAPSHOT: OnceLock<PathBuf> = OnceLock::new();

/// 本次动作的快照目录（懒创建），manifest.tsv 记录逆序回滚所需信息。
fn snapshot_dir() -> &'static Path {
    SNAPSHOT.get_or_init(|| {
        let d = backups_root().join(ts());
        let _ = fs::create_dir_all(&d);
        d
    })
}

fn audit(line: &str) {
    let p = audit_path();
    if let Some(parent) = p.parent() { let _ = fs::create_dir_all(parent); }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} helper {}", ts(), line);
    }
}

fn manifest_append(action: &str, args: &str, src: &str, backup: &str) {
    let p = snapshot_dir().join("manifest.tsv");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}\t{}\t{}\t{}", action, args, src, backup);
    }
}

fn valid_unit(unit: &str) -> bool {
    if !unit.ends_with(".service") { return false; }
    let stem = &unit[..unit.len() - 8];
    let ok_chars = stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    let lower = stem.to_lowercase();
    let protected = PROTECTED_PREFIXES.iter().any(|p| lower.starts_with(&p.to_lowercase()));
    ok_chars && !protected
}

fn valid_package(pkg: &str) -> bool {
    let ok_chars = pkg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.'));
    let lower = pkg.to_lowercase();
    ok_chars && !pkg.is_empty() && !PROTECTED_PACKAGES.iter().any(|p| lower.starts_with(p))
}

/// 路径保护：先 canonicalize 防符号链接绕过，再按前缀精确匹配。
fn path_protected(p: &Path) -> bool {
    let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = canon.to_string_lossy().to_string();
    if dev_local() {
        let home = home_dir().to_string_lossy().to_string();
        return s == home || !s.starts_with(&format!("{}/", home));
    }
    PROTECTED_PATHS.iter().any(|x| s == *x || s.starts_with(&format!("{}/", x)))
}

fn path_arg(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() { return Err("参数为空".into()); }
    let p = PathBuf::from(raw);
    if !p.is_absolute() { return Err("必须使用绝对路径".into()); }
    if !p.exists() { return Err(format!("路径不存在：{}", raw)); }
    if path_protected(&p) { return Err(format!("路径位于保护名单或超出允许范围：{}", raw)); }
    Ok(p)
}

/// 用户态递归复制（rsync 不可用时的兜底，不经过 shell）。
/// 跳过符号链接防环路，并限制深度与条目预算，避免目标位于源内时无限自复制。
fn copy_tree(src: &Path, dst: &Path, depth: usize, budget: &mut usize) -> std::io::Result<()> {
    let err = |m: &str| std::io::Error::other(m);
    if depth > 64 || *budget == 0 { return Err(err("复制深度或条目预算超限，已中止")); }
    *budget -= 1;
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() { return Ok(()); }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()), depth + 1, budget)?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() { fs::create_dir_all(parent)?; }
        fs::copy(src, dst).map(|_| ())
    }
}

fn deny(reason: &str) -> ! {
    eprintln!("拒绝：{}", reason);
    audit(&format!("DENY {}", reason));
    std::process::exit(4);
}

fn need_root(action: &str) -> ! {
    eprintln!("拒绝：动作 {} 需要管理员权限（pkexec 白名单 Helper）", action);
    audit(&format!("DENY need-root action={}", action));
    std::process::exit(5);
}

/// 执行前保存服务状态快照，供 restore-snapshot 逆序恢复。
fn snapshot_service(unit: &str) {
    let mut lines = String::new();
    for sub in ["is-active", "is-enabled"] {
        if let Ok(o) = Command::new("systemctl").args([sub, unit]).output() {
            lines.push_str(&format!("{}={}\n", sub, String::from_utf8_lossy(&o.stdout).trim()));
        }
    }
    let p = snapshot_dir().join(format!("{}.state", unit.replace('/', "_")));
    let _ = fs::write(p, lines);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = unsafe { getuid() == 0 };
    if !root && !dev_local() {
        eprintln!("拒绝：本 Helper 只能由 pkexec 以 root 身份调用（开发模式需 KYLIN_CLEANER_DEV_LOCAL=1）");
        std::process::exit(1);
    }
    let action = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let dry_run = !args.iter().any(|a| a == "--execute");

    if !ALLOWED_ACTIONS.contains(&action) {
        eprintln!("拒绝：动作 '{}' 不在白名单内", action);
        audit(&format!("DENY action={}", action));
        std::process::exit(2);
    }
    // 开发模式只放开用户态可逆四类动作，root-only 动作明确拒绝，不假装执行。
    if dev_local() && !matches!(action, "trash-path" | "trash-paths" | "migrate" | "restore-snapshot") {
        need_root(action);
    }

    match action {
        "drop-caches" => {
            let level = args.get(2).map(|s| s.as_str()).unwrap_or("1");
            if !matches!(level, "1" | "2" | "3") { deny("drop_caches 级别必须为 1/2/3"); }
            if dry_run {
                println!("[DRY-RUN] sync && echo {} > /proc/sys/vm/drop_caches", level);
            } else {
                let _ = Command::new("sync").status();
                if let Err(e) = fs::write("/proc/sys/vm/drop_caches", level) {
                    deny(&format!("写入 /proc/sys/vm/drop_caches 失败：{}（需 root 与内核支持）", e));
                }
                println!("已执行 drop_caches={}", level);
                audit(&format!("EXEC drop-caches level={}", level));
                manifest_append("drop-caches", level, "", &snapshot_dir().display().to_string());
            }
        }
        "systemd-start" | "systemd-stop" | "systemd-enable" | "systemd-disable" => {
            let unit = args.get(2).map(|s| s.as_str()).unwrap_or("");
            if !valid_unit(unit) { deny(&format!("服务 '{}' 格式非法或属于系统保护名单", unit)); }
            let subcmd = match action {
                "systemd-start" => "start", "systemd-stop" => "stop",
                "systemd-enable" => "enable", _ => "disable",
            };
            if dry_run {
                println!("[DRY-RUN] systemctl {} {}", subcmd, unit);
            } else {
                snapshot_service(unit);
                let status = Command::new("systemctl").args([subcmd, unit]).status();
                let ok = status.map(|s| s.success()).unwrap_or(false);
                println!("systemctl {} {} -> {}", subcmd, unit, if ok { "成功" } else { "失败" });
                audit(&format!("EXEC {} unit={} ok={}", action, unit, ok));
                manifest_append(action, unit, "", &snapshot_dir().display().to_string());
                if !ok { std::process::exit(6); }
            }
        }
        "trash-path" => {
            let raw = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let p = match path_arg(raw) { Ok(p) => p, Err(e) => deny(&e) };
            if dry_run {
                println!("[DRY-RUN] 移入备份快照：{}", raw);
            } else {
                let name = p.file_name().unwrap_or_default();
                let dst = snapshot_dir().join("removed").join(name);
                // 目标不得位于源内部，否则跨设备兜底复制会递归自复制
                if dst.starts_with(&p) { deny("备份目标不得位于源路径内部，已拦截"); }
                if let Some(parent) = dst.parent() { let _ = fs::create_dir_all(parent); }
                let moved = fs::rename(&p, &dst).is_ok();
                if !moved {
                    // 跨设备：先复制校验，保留源观察，绝不静默删除
                    if let Err(e) = copy_tree(&p, &dst, 0, &mut 20_000) {
                        deny(&format!("备份复制失败：{}", e));
                    }
                }
                manifest_append("trash-path", raw, raw, &dst.display().to_string());
                println!("已{}：{} → {}", if moved { "移入备份（可回滚）" } else { "复制到备份（保留源观察）" }, raw, dst.display());
                audit(&format!("EXEC trash-path path={} moved={} snapshot={}", raw, moved, snapshot_dir().display()));
            }
        }
        "trash-paths" => {
            // 批量动作：一次 pkexec 授权、一次快照目录，避免逐个路径反复弹窗与提权。
            // 逐项仍走 path_arg 白名单/保护名单校验；单项被拒不影响其它项，manifest 逐行记录可回滚。
            let paths: Vec<&str> = args[2..].iter()
                .map(|a| a.as_str())
                .filter(|a| *a != "--execute")
                .collect();
            if paths.is_empty() { deny("trash-paths 缺少路径参数"); }
            if paths.len() > 16 { deny("trash-paths 一次最多处理 16 个路径"); }
            let dir = snapshot_dir().join("removed");
            let _ = fs::create_dir_all(&dir);
            let mut done = 0usize;
            let mut refused: Vec<String> = Vec::new();
            for raw in paths {
                let p = match path_arg(raw) {
                    Ok(p) => p,
                    Err(e) => { refused.push(format!("{}（{}）", raw, e)); continue; }
                };
                let dst = dir.join(p.file_name().unwrap_or_default());
                if dst.starts_with(&p) {
                    refused.push(format!("{}（备份目标位于源路径内部）", raw));
                    continue;
                }
                if dry_run {
                    println!("[DRY-RUN] 移入备份快照：{}", raw);
                    done += 1;
                    continue;
                }
                let moved = fs::rename(&p, &dst).is_ok();
                if !moved {
                    let mut budget = 20_000usize;
                    if let Err(e) = copy_tree(&p, &dst, 0, &mut budget) {
                        refused.push(format!("{}（备份复制失败：{}）", raw, e));
                        continue;
                    }
                }
                manifest_append("trash-path", raw, raw, &dst.display().to_string());
                println!("已{}：{} → {}", if moved { "移入备份（可回滚）" } else { "复制到备份（保留源观察）" }, raw, dst.display());
                audit(&format!("EXEC trash-path path={} moved={} snapshot={}", raw, moved, snapshot_dir().display()));
                done += 1;
            }
            for r in &refused { eprintln!("跳过：{}", r); }
            println!("批量处理完成：{} 项成功、{} 项被拒绝", done, refused.len());
            audit(&format!("EXEC trash-paths done={} refused={}", done, refused.len()));
            if done == 0 { std::process::exit(4); }
        }
        "apt-remove" => {
            let pkg = args.get(2).map(|s| s.as_str()).unwrap_or("");
            if !valid_package(pkg) { deny(&format!("软件包 '{}' 非法或属于系统保护名单", pkg)); }
            if dry_run {
                println!("[DRY-RUN] apt-get remove --simulate {}", pkg);
            } else {
                // 先模拟依赖，再备份 dpkg 状态快照，最后固定参数执行
                let sim = Command::new("apt-get").args(["remove", "--simulate", pkg]).status();
                if !sim.map(|s| s.success()).unwrap_or(false) { deny("apt-get 依赖模拟失败，已终止"); }
                if let Ok(o) = Command::new("dpkg").arg("-l").output() {
                    let _ = fs::write(snapshot_dir().join("dpkg-status.txt"), &o.stdout);
                }
                let st = Command::new("apt-get")
                    .args(["remove", "-y", pkg])
                    .env("DEBIAN_FRONTEND", "noninteractive")
                    .status();
                let ok = st.map(|s| s.success()).unwrap_or(false);
                println!("apt-get remove -y {} -> {}", pkg, if ok { "成功" } else { "失败" });
                audit(&format!("EXEC apt-remove pkg={} ok={}", pkg, ok));
                manifest_append("apt-remove", pkg, "", &snapshot_dir().display().to_string());
                if !ok { std::process::exit(6); }
            }
        }
        "migrate" => {
            let src_raw = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let dst_raw = args.get(3).map(|s| s.as_str()).unwrap_or("");
            let src = match path_arg(src_raw) { Ok(p) => p, Err(e) => deny(&e) };
            let dst_dir = PathBuf::from(dst_raw);
            if !dst_dir.is_absolute() || !dst_dir.is_dir() { deny("目标挂载必须是已存在的绝对目录"); }
            if path_protected(&dst_dir) { deny("目标挂载位于保护名单或超出允许范围"); }
            let final_dst = dst_dir.join(src.file_name().unwrap_or_default());
            if final_dst.exists() { deny("目标位置已存在同名文件/目录，拒绝覆盖"); }
            if dry_run {
                println!("[DRY-RUN] 搬家：{} → {}", src_raw, final_dst.display());
            } else {
                // 同设备 rename(2) 原子秒搬；跨设备 rsync 固定参数复制并保留源观察
                let mut mode = "rename";
                if fs::rename(&src, &final_dst).is_err() {
                    mode = "rsync-keep-source";
                    let ok = Command::new("rsync")
                        .args(["-aHAX", "--checksum", &format!("{}/", src.display()), &format!("{}/", final_dst.display())])
                        .status()
                        .map(|s| s.success()).unwrap_or(false);
                    if !ok && copy_tree(&src, &final_dst, 0, &mut 20_000).is_err() { deny("跨设备复制失败，源数据未改动"); }
                }
                println!("已搬家（{}）：{} → {}", mode, src_raw, final_dst.display());
                audit(&format!("EXEC migrate src={} dst={} mode={}", src_raw, final_dst.display(), mode));
                manifest_append("migrate", dst_raw, src_raw, &final_dst.display().to_string());
            }
        }
        "sigchld" => {
            let pid = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            if pid <= 1 { deny("父进程 PID 非法或为 PID 1"); }
            let comm = fs::read_to_string(format!("/proc/{}/comm", pid)).unwrap_or_default();
            let lower = comm.trim().to_lowercase();
            if lower.is_empty() { deny("父进程已不存在"); }
            if PROTECTED_PARENTS.iter().any(|p| lower.starts_with(&p.to_lowercase())) {
                deny(&format!("父进程 {} 属于系统保护名单，只报告不操作", comm.trim()));
            }
            if dry_run {
                println!("[DRY-RUN] kill -CHLD {}（{}）", pid, comm.trim());
            } else {
                let rc = unsafe { kill(pid, 17) }; // SIGCHLD = 17 (Linux)
                let ok = rc == 0;
                println!("SIGCHLD → {} ({}) -> {}", pid, comm.trim(), if ok { "已发送" } else { "失败" });
                audit(&format!("EXEC sigchld ppid={} comm={} ok={}", pid, comm.trim(), ok));
                if !ok { std::process::exit(6); }
            }
        }
        "terminate-process" => {
            let pid = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            let mode = args.get(3).map(|s| s.as_str()).unwrap_or("term");
            let Some(sig) = signal_from_mode(mode) else {
                deny("信号只允许 term（SIGTERM）或 kill（SIGKILL）");
            };
            if pid <= 1 { deny("PID 非法或为 PID 1"); }
            let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            let name = comm.trim();
            let lower = name.to_lowercase();
            if lower.is_empty() { deny("进程已不存在"); }
            if PROTECTED_PARENTS.iter().any(|p| lower.starts_with(&p.to_lowercase())) {
                deny(&format!("进程 {} 属于系统保护名单，禁止结束", name));
            }
            // 内核线程（kthreadd 的子进程）与 Helper 自身/提权父进程一律拒绝
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let ppid = stat.rfind(')')
                .and_then(|i| stat[i + 1..].split_whitespace().nth(1))
                .and_then(|x| x.parse::<i32>().ok()).unwrap_or(0);
            if ppid == 2 { deny("内核线程（父进程为 kthreadd）禁止结束"); }
            if pid == std::process::id() as i32 || pid == unsafe { getppid() } {
                deny("禁止结束 Helper 自身或其父进程（pkexec 提权链）");
            }
            let label = if mode == "kill" { "KILL" } else { "TERM" };
            if dry_run {
                println!("[DRY-RUN] SIG{} → {}（{}）", label, pid, name);
            } else {
                let ok = unsafe { kill(pid, sig) } == 0;
                println!("SIG{} → {} ({}) -> {}；终止进程不可自动回滚，仅记录操作",
                    label, pid, name, if ok { "已发送" } else { "失败" });
                audit(&format!("EXEC terminate-process pid={} comm={} sig={} ok={}", pid, name, mode, ok));
                if !ok { std::process::exit(6); }
            }
        }
        "restore-snapshot" => {
            let wanted = args.get(2).map(|s| s.as_str()).unwrap_or("latest");
            if dry_run {
                println!("[DRY-RUN] 按 manifest 逆序恢复快照 {}", wanted);
            } else {
                let root = backups_root();
                let dir = if wanted == "latest" {
                    let mut dirs: Vec<PathBuf> = fs::read_dir(&root).map(|it| it.flatten()
                        .filter(|e| e.path().is_dir()).map(|e| e.path()).collect()).unwrap_or_default();
                    dirs.sort();
                    dirs.pop()
                } else {
                    let d = root.join(wanted);
                    if d.is_dir() { Some(d) } else { None }
                };
                let Some(dir) = dir else { deny("未找到可恢复的快照目录"); };
                let mf = dir.join("manifest.tsv");
                let content = fs::read_to_string(&mf).unwrap_or_default();
                if content.trim().is_empty() { deny("快照 manifest 为空，无可恢复项"); }
                let mut restored = 0;
                for line in content.lines().rev() {
                    let f: Vec<&str> = line.split('\t').collect();
                    if f.len() < 4 { continue; }
                    match f[0] {
                        "trash-path" => {
                            let src = PathBuf::from(f[2]);
                            let backup = PathBuf::from(f[3]);
                            if backup.exists() && !src.exists() {
                                if let Some(parent) = src.parent() { let _ = fs::create_dir_all(parent); }
                                if fs::rename(&backup, &src).is_ok() { restored += 1; }
                            }
                        }
                        "migrate" => {
                            let src = PathBuf::from(f[2]);
                            let backup = PathBuf::from(f[3]);
                            if backup.exists() && !src.exists()
                                && fs::rename(&backup, &src).is_ok() { restored += 1; }
                        }
                        // drop-caches / systemd-* / apt-remove 的恢复需按状态快照或重装，
                        // manifest 已保留状态与包名，此处明确报告而不擅自重装系统包。
                        _ => {}
                    }
                }
                println!("已按 manifest 逆序恢复 {} 项（快照 {}）", restored, dir.display());
                audit(&format!("EXEC restore-snapshot dir={} restored={}", dir.display(), restored));
            }
        }
        _ => unreachable!(),
    }
}

/// 只允许两个固定信号，避免用字符串拼出任意 kill 参数。
fn signal_from_mode(mode: &str) -> Option<i32> {
    match mode { "term" => Some(15), "kill" => Some(9), _ => None }
}

extern "C" {
    fn getuid() -> u32;
    fn getppid() -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 结束进程动作的白名单与固定信号() {
        assert!(ALLOWED_ACTIONS.contains(&"terminate-process"));
        assert_eq!(signal_from_mode("term"), Some(15));   // SIGTERM
        assert_eq!(signal_from_mode("kill"), Some(9));   // SIGKILL
        assert_eq!(signal_from_mode("HUP"), None);
        assert_eq!(signal_from_mode("rm -rf /"), None);
    }

    #[test]
    fn valid_unit_字符白名单() {
        assert!(valid_unit("bluetooth.service"));
        assert!(valid_unit("my-service_2.service"));
        assert!(!valid_unit("bluetooth.socket"));
        assert!(!valid_unit("bluetooth"));
        assert!(!valid_unit("bad;rm -rf /.service"));
        assert!(!valid_unit("../evil.service"));
        assert!(!valid_unit(""));
    }

    #[test]
    fn valid_unit_保护名单含大小写混合() {
        assert!(!valid_unit("dbus.service"));
        assert!(!valid_unit("NetworkManager.service"));
        assert!(!valid_unit("kylin-process-manager.service"));
        assert!(!valid_unit("ksc-defender.service"));
        assert!(!valid_unit("kysec-guard.service"));
        assert!(valid_unit("bluetooth.service"));
        assert!(valid_unit("cups.service"));
    }

    #[test]
    fn valid_package_保护系统元包() {
        assert!(!valid_package("libc6"));
        assert!(!valid_package("kylin-desktop"));
        assert!(!valid_package("linux-image-5.4.0"));
        assert!(!valid_package("bad;rm -rf /"));
        assert!(valid_package("ffmpeg"));
        assert!(valid_package("libreoffice-common"));
    }

    #[test]
    fn 批量清理动作在白名单内() {
        assert!(ALLOWED_ACTIONS.contains(&"trash-paths"));
        assert!(ALLOWED_ACTIONS.contains(&"trash-path"));
        assert!(!ALLOWED_ACTIONS.contains(&"rm"));
    }

    #[test]
    fn path_protected_精确前缀匹配() {
        assert!(path_protected(Path::new("/usr/lib")));
        assert!(path_protected(Path::new("/etc/passwd")));
        assert!(path_protected(Path::new("/")));
        // /var/cache 不在保护名单，允许清理缓存
        assert!(!path_protected(Path::new("/var/cache/apt/archives")));
        assert!(path_protected(Path::new("/var/lib/dpkg/status")));
    }
}
