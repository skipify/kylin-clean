//! 系统服务生命周期只读探测（运行态 / 自启态双维度）
use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceEntry {
    pub unit: String,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub description: String,
    pub enabled: bool,
    pub protected: bool,
}

fn run_systemctl(args: &[&str]) -> String {
    Command::new("systemctl")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

/// 按字符安全截断（直接按字节切片会在中文字符中间 panic）
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max).collect() }
}

pub fn collect() -> Vec<ServiceEntry> {
    let out = run_systemctl(&["list-units", "--type=service", "--all", "--no-pager", "--plain"]);
    let enabled_units = read_enabled_units();
    let mut list = Vec::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        // list-units --plain 行格式: UNIT LOAD ACTIVE SUB DESCRIPTION(可含空格)
        if parts.len() < 5 || !parts[0].ends_with(".service") { continue; }
        let unit = parts[0].to_string();
        let desc = parts[4..].join(" ");
        let en = enabled_units.iter().any(|u| u == &unit);
        list.push(ServiceEntry {
            unit: unit.clone(),
            load_state: parts[1].into(),
            active_state: parts[2].into(),
            sub_state: parts[3].into(),
            description: truncate_chars(&desc, 80),
            enabled: en,
            protected: crate::policy::is_protected_service(&unit),
        });
    }
    list
}

fn read_enabled_units() -> Vec<String> {
    run_systemctl(&["list-unit-files", "--type=service", "--state=enabled", "--no-pager", "--plain"])
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|s| s.ends_with(".service"))
        .map(|s| s.to_string())
        .collect()
}

/// 读取 systemd-analyze 开机耗时摘要
pub fn boot_time_summary() -> String {
    Command::new("systemd-analyze")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "-".into())
}

/// 生成 D-Bus 白名单操作描述（供 Helper 计划使用，不拼接 shell 字符串）
pub fn operation_desc(unit: &str, action: &str) -> Option<String> {
    if crate::policy::is_protected_service(unit) {
        return None;
    }
    let dbus_method = match action {
        "start" => "org.freedesktop.systemd1.Manager.StartUnit",
        "stop" => "org.freedesktop.systemd1.Manager.StopUnit",
        "restart" => "org.freedesktop.systemd1.Manager.RestartUnit",
        "enable" => "org.freedesktop.systemd1.Manager.EnableUnitFiles",
        "disable" => "org.freedesktop.systemd1.Manager.DisableUnitFiles",
        _ => return None,
    };
    Some(format!("{} -> {} (mode=replace)", dbus_method, unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_chars_中文不panic() {
        let s = "麒麟系统服务描述".repeat(20);
        assert_eq!(truncate_chars(&s, 80).chars().count(), 80);
        assert_eq!(truncate_chars("短描述", 80), "短描述");
    }

    #[test]
    fn operation_desc_白名单与保护名单() {
        assert!(operation_desc("bluetooth.service", "stop").unwrap().contains("StopUnit"));
        assert!(operation_desc("cups.service", "enable").unwrap().contains("EnableUnitFiles"));
        assert_eq!(operation_desc("dbus.service", "stop"), None);
        assert_eq!(operation_desc("kylin-process-manager.service", "stop"), None);
        assert_eq!(operation_desc("bluetooth.service", "mask"), None);
        assert_eq!(operation_desc("bluetooth.service", "rm"), None);
    }
}
