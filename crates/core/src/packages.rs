//! dpkg 软件清单分析（只读 /var/lib/dpkg/status）
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageEntry {
    pub name: String,
    pub version: String,
    pub installed_size_kb: u64,
    pub section: String,
    pub is_auto: bool,
    pub is_system: bool,
    pub suggestion: String,
}

fn read_auto_marks() -> Vec<String> {
    fs::read_to_string("/var/lib/apt/extended_states")
        .unwrap_or_default()
        .split("\n\n")
        .filter(|b| b.contains("Auto-Installed: 1"))
        .filter_map(|b| b.lines().find(|l| l.starts_with("Package: ")).map(|l| l[9..].trim().to_string()))
        .collect()
}

pub fn collect() -> Vec<PackageEntry> {
    let auto = read_auto_marks();
    let status = fs::read_to_string("/var/lib/dpkg/status").unwrap_or_default();
    let mut out = Vec::new();
    for block in status.split("\n\n") {
        if !block.contains("Status: install ok installed") { continue; }
        let mut name = String::new();
        let mut version = String::new();
        let mut size = 0u64;
        let mut section = String::new();
        for line in block.lines() {
            if let Some(v) = line.strip_prefix("Package: ") { name = v.trim().into(); }
            else if let Some(v) = line.strip_prefix("Version: ") { version = v.trim().into(); }
            else if let Some(v) = line.strip_prefix("Installed-Size: ") { size = v.trim().parse().unwrap_or(0); }
            else if let Some(v) = line.strip_prefix("Section: ") { section = v.trim().into(); }
        }
        if name.is_empty() { continue; }
        let is_auto = auto.iter().any(|a| a == &name);
        let is_system = is_system_package(&name, &section);
        let suggestion = if is_system {
            "系统关键包，禁止卸载".into()
        } else if is_auto {
            "自动安装的依赖，可随主包清理".into()
        } else {
            "手动安装，按使用频率评估".into()
        };
        out.push(PackageEntry { name, version, installed_size_kb: size, section, is_auto, is_system, suggestion });
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.installed_size_kb));
    out
}

fn is_system_package(name: &str, section: &str) -> bool {
    if name.starts_with("kylin-") || name.starts_with("ukui-") || name.starts_with("dde-")
        || name.starts_with("ksc-") || name.starts_with("kysec-")
        || name == "libc6" || name == "libgcc-s1" || name == "bash" || name == "coreutils"
        || name.starts_with("linux-image-") {
        return true;
    }
    matches!(section, "libs" | "kernel" | "admin" | "system" | "protected")
}
