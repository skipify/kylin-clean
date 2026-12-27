//! KylinCleaner 业务核心库（纯 Rust，无 GUI 依赖）
//! 所有扫描均为只读；任何变更都必须通过 executor 生成计划并经确认。

pub mod env;
pub mod memory;
pub mod process;
pub mod scanner;
pub mod packages;
pub mod autostart;
pub mod services;
pub mod mounts;
pub mod deb_doctor;
pub mod policy;
pub mod plan;
pub mod taskmgr;

use serde::{Deserialize, Serialize};

/// 风险等级：低风险青绿默认勾选 / 需确认琥珀默认不勾 / 高风险红锁定
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Medium,
    High,
}

impl Risk {
    pub fn label(self) -> &'static str {
        match self {
            Risk::Low => "低风险",
            Risk::Medium => "需确认",
            Risk::High => "高风险",
        }
    }
}

/// 一键体检汇总报告
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HealthReport {
    pub env: env::SystemEnv,
    pub memory: memory::MemoryInfo,
    pub zombies: Vec<process::ZombieProcess>,
    pub top_files: Vec<scanner::FileEntry>,
    pub cache_hint: scanner::CacheSummary,
    pub autostart: Vec<autostart::AutostartEntry>,
    pub services: Vec<services::ServiceEntry>,
    pub packages: Vec<packages::PackageEntry>,
    pub mounts: Vec<mounts::MountEntry>,
    pub advice: Vec<plan::PlanItem>,
}

impl HealthReport {
    /// 执行完整只读体检
    pub fn collect() -> Self {
        let env = env::detect();
        let memory = memory::read_meminfo();
        let zombies = process::scan_zombies();
        let cache_hint = scanner::summarize_caches();
        let top_files = scanner::scan_home_largest(20);
        let autostart = autostart::collect();
        let services = services::collect();
        let packages = packages::collect();
        let mounts = mounts::collect();
        let advice = plan::build_advice(&memory, &zombies, &cache_hint, &autostart, &services);
        Self {
            env,
            memory,
            zombies,
            top_files,
            cache_hint,
            autostart,
            services,
            packages,
            mounts,
            advice,
        }
    }
}
