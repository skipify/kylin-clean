//! 磁盘与挂载拓扑发现（lsblk -J / df / fstab 只读解析）
use serde_json::Value;
use serde::{Deserialize, Serialize};
use std::fs;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountEntry {
    pub device: String,
    pub mountpoint: String,
    pub fstype: String,
    pub size: String,
    pub avail: String,
    pub uuid: String,
    pub noauto: bool,
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn walk_devices(node: &Value, out: &mut Vec<MountEntry>) {
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for child in children { walk_devices(child, out); }
    }
    let name = str_field(node, "name");
    let fstype = str_field(node, "fstype");
    if fstype.is_empty() || name.is_empty() { return; }
    let is_disk = name.starts_with("sd") || name.starts_with("nvme") || name.starts_with("vd")
        || name.starts_with("mmcblk") || name.starts_with("loop");
    if !is_disk { return; }
    let mountpoint = str_field(node, "mountpoint");
    let uuid = str_field(node, "uuid");
    let size = str_field(node, "size");
    let avail = df_avail(&mountpoint);
    // noauto 分区在 lsblk 中 mountpoint 为空，必须按 UUID/设备名查 fstab 才能识别
    let noauto = fstab_noauto(&mountpoint, &uuid, &name);
    out.push(MountEntry {
        device: format!("/dev/{}", name), mountpoint, fstype, size, avail, uuid, noauto,
    });
}

pub fn collect() -> Vec<MountEntry> {
    let mut out = Vec::new();
    let raw = Command::new("lsblk")
        .args(["-J", "-o", "NAME,SIZE,FSTYPE,MOUNTPOINT,UUID"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    if let Ok(json) = serde_json::from_str::<Value>(&raw) {
        if let Some(list) = json.get("blockdevices").and_then(|b| b.as_array()) {
            for node in list { walk_devices(node, &mut out); }
        }
    }
    out
}

fn df_avail(mountpoint: &str) -> String {
    if mountpoint.is_empty() || mountpoint.starts_with('[') { return "-".into(); }
    let raw = Command::new("df").args(["-h", mountpoint]).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    raw.lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .unwrap_or("-")
        .to_string()
}

fn fstab_noauto(mountpoint: &str, uuid: &str, dev_name: &str) -> bool {
    let fstab = fs::read_to_string("/etc/fstab").unwrap_or_default();
    fstab.lines()
        .filter(|l| !l.trim().starts_with('#') && !l.trim().is_empty())
        .any(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 4 { return false; }
            // 匹配任一：挂载点、UUID、裸设备名或 /dev/<name>
            let matched = (!mountpoint.is_empty() && f[1] == mountpoint)
                || (!uuid.is_empty() && (f[0] == format!("UUID={}", uuid) || f[0].contains(uuid)))
                || (f[0] == dev_name || f[0] == format!("/dev/{}", dev_name));
            matched && f[3..].contains(&"noauto")
        })
}

pub fn format_mount(m: &MountEntry) -> String {
    let mp = if m.mountpoint.is_empty() { "未挂载" } else { &m.mountpoint };
    format!("{} → {} | {} | {} | 可用 {} {}", m.device, mp, m.fstype, m.size, m.avail,
        if m.noauto { "(noauto)" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fstab_noauto_不误报已挂载根分区() {
        // 根分区在 fstab 中无 noauto，不应被误标记
        assert!(!fstab_noauto("/", "", "sdd3"));
        // 空挂载点 + 不存在设备，不应命中
        assert!(!fstab_noauto("", "", "nonexistent_dev_xyz"));
    }

    #[test]
    fn fstab_noauto_识别真实noauto分区() {
        // 从本机 fstab 中取出第一条 noauto 记录，验证按挂载点能识别
        let fstab = fs::read_to_string("/etc/fstab").unwrap_or_default();
        if let Some(line) = fstab.lines().find(|l| !l.trim().starts_with('#') && l.split_whitespace().any(|f| f == "noauto")) {
            let f: Vec<&str> = line.split_whitespace().collect();
            assert!(f.len() >= 4);
            assert!(fstab_noauto(f[1], "", "nonexistent"), "按挂载点 {} 应识别 noauto", f[1]);
        }
    }

    #[test]
    fn format_mount_处理未挂载() {
        let m = MountEntry { device: "/dev/sdd4".into(), mountpoint: "".into(), fstype: "ext4".into(),
            size: "52.8G".into(), avail: "-".into(), uuid: "".into(), noauto: true };
        assert!(format_mount(&m).contains("未挂载"));
        assert!(format_mount(&m).contains("(noauto)"));
    }
}
