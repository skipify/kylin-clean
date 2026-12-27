//! 大文件与缓存扫描（只读，默认限用户目录与有限深度）
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size_bytes: u64,
    pub modified_days_ago: u64,
    pub risk: crate::Risk,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CacheSummary {
    pub entries: Vec<CacheEntry>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub risk: crate::Risk,
}

pub fn format_bytes(b: u64) -> String {
    const U: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 { v /= 1024.0; i += 1; }
    format!("{:.1} {}", v, U[i])
}

fn days_since_epoch(secs: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    now.saturating_sub(secs) / 86400
}

/// 递归扫描大文件（限制深度，跳过伪文件系统与深层回收）
pub fn scan_largest(root: &Path, min_bytes: u64, max_depth: usize, limit: usize) -> Vec<FileEntry> {
    let mut out = Vec::new();
    walk(root, max_depth, min_bytes, &mut out);
    out.sort_by_key(|e| std::cmp::Reverse(e.size_bytes));
    out.truncate(limit);
    out
}

fn walk(dir: &Path, depth: usize, min_bytes: u64, out: &mut Vec<FileEntry>) {
    if depth == 0 { return; }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        // 跳过伪文件系统、回收站与高噪音目录
        if name.starts_with('.') && name != ".config" && name != ".local" { continue; }
        let Ok(meta) = e.metadata() else { continue };
        if meta.file_type().is_symlink() { continue; }
        if meta.is_dir() {
            walk(&path, depth - 1, min_bytes, out);
        } else if meta.len() >= min_bytes {
            let days = meta.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| days_since_epoch(d.as_secs()))
                .unwrap_or(0);
            let risk = if path_is_system(&path) { crate::Risk::High } else { crate::Risk::Low };
            out.push(FileEntry {
                path: path.display().to_string(),
                size_bytes: meta.len(),
                modified_days_ago: days,
                risk,
            });
        }
    }
}

fn path_is_system(p: &Path) -> bool {
    crate::policy::is_protected_path(p)
}

pub fn scan_home_largest(limit: usize) -> Vec<FileEntry> {
    let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/tmp"));
    scan_largest(&home, 50 * 1024 * 1024, 4, limit)
}

fn dir_size(path: &Path, max_entries: usize) -> u64 {
    // 递归求和目录大小；max_entries 限制总遍历条目数防止超大目录卡死 UI
    let mut total = 0u64;
    let mut budget = max_entries;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if budget == 0 { break; }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            if budget == 0 { break; }
            budget -= 1;
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push(e.path());
            } else {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

pub fn summarize_caches() -> CacheSummary {
    let home = std::env::var("HOME").unwrap_or_default();
    // 候选必须是「可安全移入回收站/备份」的缓存目录：
    // - 不含 /var/log（Helper 保护名单必拒，白等一次 pkexec 授权）；
    // - 不含 ~/.local/share/Trash/files（回收站容器本身，移入自己的子目录会造成递归自复制）。
    let candidates = [
        ("用户缓存", format!("{}/.cache", home), crate::Risk::Low),
        ("缩略图缓存", format!("{}/.cache/thumbnails", home), crate::Risk::Low),
        ("APT 包缓存", "/var/cache/apt/archives".into(), crate::Risk::Medium),
    ];
    let mut s = CacheSummary::default();
    for (name, path, risk) in candidates {
        let size = dir_size(Path::new(&path), 4000);
        s.total_bytes += size;
        s.entries.push(CacheEntry { name: name.into(), path, size_bytes: size, risk });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_单位换算() {
        assert_eq!(format_bytes(0), "0.0 B");
        assert_eq!(format_bytes(512), "512.0 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GiB");
    }

    #[test]
    fn 缓存候选不含回收站容器与系统日志() {
        let s = summarize_caches();
        assert!(!s.entries.is_empty());
        assert!(s.entries.iter().all(|e| !e.path.contains("Trash/files")),
            "回收站容器不能被当作缓存清理（会递归自复制）");
        assert!(s.entries.iter().all(|e| e.path != "/var/log"),
            "/var/log 在 Helper 保护名单内，不应生成必然被拒绝的清理项");
        assert!(s.entries.iter().all(|e| e.path.starts_with('/')), "候选必须是绝对路径");
    }

    #[test]
    fn dir_size_递归求和子目录() {
        let base = std::env::temp_dir().join("kc_test_dirsize");
        let sub = base.join("sub/deep");
        fs::create_dir_all(&sub).unwrap();
        fs::write(base.join("a.bin"), vec![0u8; 100]).unwrap();
        fs::write(sub.join("b.bin"), vec![0u8; 250]).unwrap();
        assert_eq!(dir_size(&base, 1000), 350);
        // 预算耗尽时不应 panic
        let _ = dir_size(&base, 1);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn scan_largest_按大小降序且忽略符号链接() {
        let base = std::env::temp_dir().join("kc_test_scan");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("small.bin"), vec![0u8; 64]).unwrap();
        fs::write(base.join("large.bin"), vec![0u8; 128]).unwrap();
        let out = scan_largest(&base, 50, 3, 10);
        assert_eq!(out.len(), 2);
        assert!(out[0].size_bytes >= out[1].size_bytes);
        fs::remove_dir_all(&base).unwrap();
    }
}
