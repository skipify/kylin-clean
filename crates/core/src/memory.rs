//! 内存信息解析与 drop_caches 计划
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryInfo {
    pub total_kb: u64,
    pub free_kb: u64,
    pub available_kb: u64,
    pub buffers_kb: u64,
    pub cached_kb: u64,
    pub sreclaimable_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    pub zram_active: bool,
}

impl MemoryInfo {
    /// 可回收缓存（PageCache + slab 可回收），单位 KB
    pub fn reclaimable_kb(&self) -> u64 {
        self.buffers_kb + self.cached_kb + self.sreclaimable_kb
    }
    /// 应用实际占用（总 - 可用），单位 KB
    pub fn used_app_kb(&self) -> u64 {
        self.total_kb.saturating_sub(self.available_kb)
    }
    pub fn used_pct(&self) -> f32 {
        if self.total_kb == 0 { 0.0 } else { self.used_app_kb() as f32 / self.total_kb as f32 * 100.0 }
    }
    pub fn cache_pct(&self) -> f32 {
        if self.total_kb == 0 { 0.0 } else { self.reclaimable_kb() as f32 / self.total_kb as f32 * 100.0 }
    }
}

pub fn read_meminfo() -> MemoryInfo {
    let mut m = MemoryInfo::default();
    let mut kv: HashMap<String, u64> = HashMap::new();
    if let Ok(content) = fs::read_to_string("/proc/meminfo") {
        for line in content.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next()) {
                if let Ok(num) = v.parse::<u64>() {
                    kv.insert(k.trim_end_matches(':').to_string(), num);
                }
            }
        }
    }
    m.total_kb = *kv.get("MemTotal").unwrap_or(&0);
    m.free_kb = *kv.get("MemFree").unwrap_or(&0);
    m.available_kb = *kv.get("MemAvailable").unwrap_or(&m.free_kb);
    m.buffers_kb = *kv.get("Buffers").unwrap_or(&0);
    m.cached_kb = *kv.get("Cached").unwrap_or(&0);
    m.sreclaimable_kb = kv.get("SReclaimable").copied().unwrap_or(0);
    m.swap_total_kb = *kv.get("SwapTotal").unwrap_or(&0);
    m.swap_free_kb = *kv.get("SwapFree").unwrap_or(&0);
    m.zram_active = fs::read_dir("/sys/block")
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("zram")))
        .unwrap_or(false);
    m
}

/// 生成 drop_caches 计划（1=页缓存，2=dentry/inode，3=全部），仅计划不执行
pub fn drop_caches_plan(level: u8) -> String {
    match level {
        1 => "sync; echo 1 > /proc/sys/vm/drop_caches  # 仅释放 PageCache".into(),
        2 => "sync; echo 2 > /proc/sys/vm/drop_caches  # 仅释放 dentry/inode".into(),
        3 => "sync; echo 3 > /proc/sys/vm/drop_caches  # 释放 PageCache + dentry/inode".into(),
        _ => "无效级别".into(),
    }
}

pub fn format_kb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.2} GiB", kb as f64 / (1024.0 * 1024.0))
    } else if kb >= 1024 {
        format!("{:.1} MiB", kb as f64 / 1024.0)
    } else {
        format!("{} KiB", kb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_kb_单位换算() {
        assert_eq!(format_kb(512), "512 KiB");
        assert_eq!(format_kb(2048), "2.0 MiB");
        assert_eq!(format_kb(1024 * 1024), "1.00 GiB");
    }

    #[test]
    fn 内存占比_除零保护与计算() {
        let empty = MemoryInfo::default();
        assert_eq!(empty.used_pct(), 0.0);
        assert_eq!(empty.cache_pct(), 0.0);

        let m = MemoryInfo { total_kb: 1000, available_kb: 400, buffers_kb: 100, cached_kb: 200, sreclaimable_kb: 50, ..Default::default() };
        assert_eq!(m.used_app_kb(), 600);
        assert_eq!(m.reclaimable_kb(), 350);
        assert!((m.used_pct() - 60.0).abs() < 0.01);
        assert!((m.cache_pct() - 35.0).abs() < 0.01);
    }

    #[test]
    fn drop_caches_计划仅含合法级别() {
        assert!(drop_caches_plan(1).contains("echo 1"));
        assert!(drop_caches_plan(2).contains("echo 2"));
        assert!(drop_caches_plan(3).contains("echo 3"));
        assert_eq!(drop_caches_plan(9), "无效级别");
    }
}
