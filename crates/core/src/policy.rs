//! 系统保护名单与风险分级策略
use std::path::Path;

/// 禁止整搬/删除的系统根路径与关键目录
const PROTECTED_PREFIXES: &[&str] = &[
    "/usr", "/etc", "/boot", "/bin", "/sbin", "/lib", "/lib64",
    "/var/lib/dpkg", "/var/lib/apt", "/proc", "/sys", "/dev", "/run",
];

/// 僵尸进程处置中的父进程保护名单（与 helper 的 PROTECTED_PARENTS 保持一致）
/// 这些父进程只报告、不发送 SIGCHLD，避免影响 init / KYSEC / 桌面会话。
const PROTECTED_PARENTS: &[&str] = &[
    "systemd", "init", "kylin", "ksc", "kysec", "ukui", "dde", "dbus", "polkit", "Xorg",
];

/// 禁止停用的系统关键服务与 KYSEC/安全服务
const PROTECTED_SERVICES: &[&str] = &[
    "dbus", "systemd-journald", "systemd-udevd", "systemd-logind",
    "NetworkManager", "network-manager", "polkit", "cron", "crond",
    "ssh", "sshd", "kylin", "ksc", "kysec", "ukui", "dde",
    "fcitx", "gnome-keyring", "udisks2", "accountsservice",
];

pub fn is_protected_path(p: &Path) -> bool {
    let s = p.to_string_lossy();
    if PROTECTED_PREFIXES.iter().any(|prefix| s == *prefix || s.starts_with(&format!("{}/", prefix))) {
        return true;
    }
    // 禁止 / 根分区直接操作
    s == "/" || s == "/home" || s == "/root"
}

pub fn is_protected_service(unit: &str) -> bool {
    let u = unit.to_lowercase();
    // 名单中的 NetworkManager 等含大写，必须两边都归一化，否则大小写敏感导致保护失效
    PROTECTED_SERVICES.iter().any(|k| u.starts_with(&k.to_lowercase()))
}

/// 父进程命令名是否属于保护名单（大小写不敏感前缀匹配）。
/// 用于界面把不可处置的僵尸置灰，避免用户选了才被 Helper 拦截。
pub fn is_protected_parent(comm: &str) -> bool {
    let c = comm.trim().to_lowercase();
    !c.is_empty() && PROTECTED_PARENTS.iter().any(|p| c.starts_with(&p.to_lowercase()))
}

/// 判断文件扩展名是否属于高风险（可执行/库/配置）
pub fn extension_risk(path: &Path) -> crate::Risk {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
        "so" | "a" | "ko" | "deb" | "rpm" | "sh" | "py" | "bin" => crate::Risk::High,
        "conf" | "service" | "desktop" | "json" | "toml" | "xml" => crate::Risk::Medium,
        _ => crate::Risk::Low,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Risk;

    #[test]
    fn 保护路径_精确匹配与前缀边界() {
        assert!(is_protected_path(Path::new("/usr")));
        assert!(is_protected_path(Path::new("/usr/bin/ls")));
        assert!(is_protected_path(Path::new("/etc/fstab")));
        assert!(is_protected_path(Path::new("/var/lib/dpkg/status")));
        assert!(is_protected_path(Path::new("/")));
        assert!(is_protected_path(Path::new("/home")));
        assert!(is_protected_path(Path::new("/root")));
        // 前缀边界：/username 不应被 /usr 误伤
        assert!(!is_protected_path(Path::new("/usrdata/foo")));
        assert!(!is_protected_path(Path::new("/home/user/大文件.iso")));
        assert!(!is_protected_path(Path::new("/data/movies")));
    }

    #[test]
    fn 保护服务_大小写不敏感前缀() {
        assert!(is_protected_service("dbus.service"));
        assert!(is_protected_service("NetworkManager.service"));
        assert!(is_protected_service("kylin-process-manager.service"));
        assert!(is_protected_service("ksc-defender.service"));
        assert!(is_protected_service("kysec-guard.service"));
        assert!(!is_protected_service("bluetooth.service"));
        assert!(!is_protected_service("cups.service"));
    }

    #[test]
    fn 保护父进程_大小写不敏感且不误伤普通进程() {
        assert!(is_protected_parent("systemd"));
        assert!(is_protected_parent("Xorg"));
        assert!(is_protected_parent("kysec-guard"));
        assert!(is_protected_parent("ukui-panel"));
        assert!(!is_protected_parent("bash"));
        assert!(!is_protected_parent("python3"));
        assert!(!is_protected_parent(""));
    }

    #[test]
    fn 扩展名风险分级() {
        assert_eq!(extension_risk(Path::new("/tmp/a.so")), Risk::High);
        assert_eq!(extension_risk(Path::new("/tmp/a.deb")), Risk::High);
        assert_eq!(extension_risk(Path::new("/tmp/a.conf")), Risk::Medium);
        assert_eq!(extension_risk(Path::new("/tmp/a.mp4")), Risk::Low);
    }
}
