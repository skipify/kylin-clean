//! KylinCleaner CLI —— 与 GUI 共用 core，默认只读
use kylin_cleaner_core::{
    autostart, deb_doctor, env, memory, mounts, packages, plan, process, scanner, services,
    HealthReport,
};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("report");
    let json = args.iter().any(|a| a == "--json" || a == "-j");

    match cmd {
        "report" | "health" => {
            let r = HealthReport::collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            } else {
                print_report(&r);
            }
        }
        "memory" => {
            let m = memory::read_meminfo();
            println!("总内存: {} | 应用占用: {} ({:.1}%) | 可回收缓存: {} ({:.1}%) | Swap: {}/{} | zram: {}",
                memory::format_kb(m.total_kb), memory::format_kb(m.used_app_kb()), m.used_pct(),
                memory::format_kb(m.reclaimable_kb()), m.cache_pct(),
                memory::format_kb(m.swap_total_kb - m.swap_free_kb), memory::format_kb(m.swap_total_kb),
                if m.zram_active { "启用" } else { "未启用" });
            println!("drop_caches 计划(需 root): {}", memory::drop_caches_plan(1));
        }
        "zombies" => {
            let z = process::scan_zombies();
            println!("僵尸进程数: {}", z.len());
            for p in &z {
                println!("  PID {} ({}) <- 父 PID {} ({}) | {}", p.pid, p.comm, p.ppid, p.parent_comm, process::advice(p));
            }
        }
        "files" => {
            let f = scanner::scan_home_largest(30);
            for e in &f {
                println!("  {} | {} 天前 | {} | {}", scanner::format_bytes(e.size_bytes),
                    e.modified_days_ago, e.risk.label(), e.path);
            }
        }
        "cache" => {
            let c = scanner::summarize_caches();
            println!("缓存合计: {}", scanner::format_bytes(c.total_bytes));
            for e in &c.entries {
                println!("  {} | {} | {} | {}", e.name, scanner::format_bytes(e.size_bytes), e.risk.label(), e.path);
            }
        }
        "autostart" => {
            let a = autostart::collect();
            println!("XDG 启动项: {} 项", a.len());
            for e in &a {
                println!("  [{}] [{}] {} | {} | Exec={}",
                    if e.enabled { "启用" } else { "禁用" }, e.source, e.name,
                    if e.protected { "保护" } else { "可管理" }, e.exec);
            }
        }
        "services" => {
            let s = services::collect();
            println!("系统服务: {} 项（运行态/自启态）", s.len());
            for e in s.iter().take(40) {
                println!("  {:<42} {:<10} {:<8} | {}",
                    e.unit, e.active_state, if e.enabled { "enabled" } else { "disabled" },
                    if e.protected { "保护" } else { "可管理" });
            }
            if s.len() > 40 { println!("  ... 其余 {} 项请用 --json 查看", s.len() - 40); }
        }
        "packages" => {
            let p = packages::collect();
            println!("已安装软件包: {} 个", p.len());
            for e in p.iter().take(25) {
                println!("  {:<35} {:<10} {:>9} KiB | {} | {}",
                    e.name, e.version, e.installed_size_kb, e.suggestion, if e.is_system { "系统包" } else { "常规" });
            }
        }
        "mounts" => {
            let m = mounts::collect();
            for e in &m { println!("  {}", mounts::format_mount(e)); }
        }
        "advice" => {
            let a = plan::build_advice(
                &memory::read_meminfo(), &process::scan_zombies(),
                &scanner::summarize_caches(), &autostart::collect(), &services::collect());
            if json {
                println!("{}", serde_json::to_string_pretty(&a).unwrap_or_default());
            } else {
                for (i, p) in a.iter().enumerate() {
                    println!("{}. [{}] {} - {}\n   预估: {} | 计划: {}",
                        i + 1, p.risk.label(), p.module, p.title, p.estimate, p.command);
                }
            }
        }
        "elf" => {
            let sys_glibc = env::detect().glibc;
            if let Some(p) = args.get(2) {
                match deb_doctor::diagnose_elf(Path::new(p), &sys_glibc) {
                    Ok(d) => println!("{}", serde_json::to_string_pretty(&d).unwrap_or_default()),
                    Err(e) => println!("诊断失败: {}", e),
                }
            } else { println!("用法: kylin-cleaner-cli elf <elf文件路径>"); }
        }
        "deb" => {
            if let Some(p) = args.get(2) {
                match deb_doctor::inspect_deb(Path::new(p)) {
                    Ok(d) => println!("{}", serde_json::to_string_pretty(&d).unwrap_or_default()),
                    Err(e) => println!("解析失败: {}", e),
                }
            } else { println!("用法: kylin-cleaner-cli deb <deb文件路径>"); }
        }
        "env" => {
            let e = env::detect();
            println!("{}", env::summary(&e));
            println!("KYSEC: {}", e.kysec_status);
            println!("pkexec 可用: {} | root: {}", e.pkexec_available, e.is_root);
        }
        _ => {
            println!("KylinCleaner CLI（只读诊断，任何变更需 GUI 计划确认）\n\
                用法: kylin-cleaner-cli <report|env|memory|zombies|files|cache|autostart|services|packages|mounts|advice|elf <路径>|deb <路径>> [--json]");
        }
    }
}

fn print_report(r: &HealthReport) {
    println!("================ KylinCleaner 一键体检 ================");
    println!("环境: {}", env::summary(&r.env));
    println!("KYSEC: {}", r.env.kysec_status);
    println!("------------------------------------------------------");
    println!("内存: 总 {} | 应用占用 {} ({:.1}%) | 可回收缓存 {} ({:.1}%)",
        memory::format_kb(r.memory.total_kb), memory::format_kb(r.memory.used_app_kb()), r.memory.used_pct(),
        memory::format_kb(r.memory.reclaimable_kb()), r.memory.cache_pct());
    println!("僵尸进程: {} 个 | 缓存目录: {} | XDG 启动项: {} 项 | 系统服务: {} 项 | 软件包: {} 个 | 挂载点: {} 个",
        r.zombies.len(), scanner::format_bytes(r.cache_hint.total_bytes),
        r.autostart.len(), r.services.len(), r.packages.len(), r.mounts.len());
    println!("------------------------------------------------------");
    println!("体检建议 ({} 项，按风险分级):", r.advice.len());
    for (i, p) in r.advice.iter().enumerate() {
        println!("  {}. [{}] {} — {} ({})", i + 1, p.risk.label(), p.module, p.title, p.estimate);
    }
    println!("======================================================");
}
