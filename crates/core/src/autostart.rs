//! XDG autostart 统一纳管（用户级可逆向 Hidden 覆盖，无需 root）
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutostartEntry {
    pub name: String,
    pub file: String,
    pub source: String,      // 用户级 / 系统级
    pub exec: String,
    pub enabled: bool,
    pub hidden_override: bool,
    pub protected: bool,
}

fn parse_desktop(path: &Path) -> (String, String, bool, bool) {
    let content = fs::read_to_string(path).unwrap_or_default();
    let mut name = String::new();
    let mut exec = String::new();
    let mut no_display = false;
    let mut enabled = true;
    for line in content.lines() {
        let line = line.trim_start();
        if let Some(v) = line.strip_prefix("Name=") { if name.is_empty() { name = v.trim().into(); } }
        else if let Some(v) = line.strip_prefix("Name[zh_CN]=") { name = v.trim().into(); }
        else if let Some(v) = line.strip_prefix("Exec=") { exec = v.trim().into(); }
        else if line.starts_with("NoDisplay=true") { no_display = true; }
        else if line.starts_with("Hidden=true") || line.starts_with("X-GNOME-Autostart-enabled=false") { enabled = false; }
    }
    if name.is_empty() {
        name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    }
    (name, exec, enabled, no_display)
}

fn collect_dir(dir: &Path, source: &str, out: &mut Vec<AutostartEntry>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("desktop") { continue; }
        let (name, exec, enabled, _no_display) = parse_desktop(&p);
        let fname = e.file_name().to_string_lossy().to_string();
        out.push(AutostartEntry {
            name,
            file: fname.clone(),
            source: source.into(),
            exec,
            enabled,
            hidden_override: false,
            // 保护名单按文件名（含 .desktop 后缀）判断，与 services 的 unit 命名习惯一致
            protected: crate::policy::is_protected_service(&fname),
        });
    }
}

pub fn collect() -> Vec<AutostartEntry> {
    let mut out = Vec::new();
    collect_dir(Path::new("/etc/xdg/autostart"), "系统级", &mut out);
    let user_dir: PathBuf = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join(".config/autostart"))
        .unwrap_or_else(|_| PathBuf::from("/tmp/.config/autostart"));
    collect_dir(&user_dir, "用户级", &mut out);

    // 用户级 Hidden=true 覆盖标记
    for entry in &mut out {
        if entry.source == "系统级" && user_dir.join(&entry.file).exists() {
            let (_, _, enabled, _) = parse_desktop(&user_dir.join(&entry.file));
            entry.hidden_override = true;
            if !enabled { entry.enabled = false; }
        }
    }
    out.sort_by(|a, b| a.source.cmp(&b.source).then(a.name.cmp(&b.name)));
    out
}

/// 生成用户级 Hidden=true 覆盖文件内容（可逆禁用，无需 root）
pub fn hidden_override_content(exec: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Disabled by KylinCleaner\nExec={}\nHidden=true\nX-GNOME-Autostart-enabled=false\n",
        exec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_desktop_中文名与禁用标记() {
        let dir = std::env::temp_dir().join("kc_test_desktop");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("kylin-demo.desktop");
        fs::write(&p, "[Desktop Entry]\n  Name=系统示例\n  Name[zh_CN]=麒麟示例\n  Exec=/usr/bin/demo\n  X-GNOME-Autostart-enabled=false\n").unwrap();
        let (name, exec, enabled, no_display) = parse_desktop(&p);
        assert_eq!(name, "麒麟示例");
        assert_eq!(exec, "/usr/bin/demo");
        assert!(!enabled);
        assert!(!no_display);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_desktop_hidden覆盖() {
        let dir = std::env::temp_dir().join("kc_test_hidden");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.desktop");
        fs::write(&p, "[Desktop Entry]\nName=A\nHidden=true\n").unwrap();
        let (_, _, enabled, _) = parse_desktop(&p);
        assert!(!enabled);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hidden_override_内容合法可逆() {
        let c = hidden_override_content("/usr/bin/demo --arg");
        assert!(c.contains("Hidden=true"));
        assert!(c.contains("Exec=/usr/bin/demo --arg"));
        assert!(c.starts_with("[Desktop Entry]"));
    }
}
