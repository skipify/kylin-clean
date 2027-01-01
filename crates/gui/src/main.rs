//! KylinCleaner GUI —— Slint 声明式界面 ↔ core 业务桥接
//!
//! 交互范式：所有功能按钮**点击即执行**，不再有「生成计划 → 到回滚中心单独执行」两阶段。
//! 受控操作经白名单 Helper（pkexec + polkit），用户级可逆操作直接在 GUI 进程完成，
//! 执行结果统一登记到回滚中心（最近 50 条）并给出 Loading / Toast / 状态条反馈。
mod executor;
mod gpu;
mod ipc;
mod oplog;
mod picker;
mod tray;

slint::include_modules!();

use executor::{BatchItem, ExecKind, ExecSpec, UserAction};
use kylin_cleaner_core::{
    autostart, deb_doctor, env, memory, mounts, packages, plan, policy, process, scanner, services,
    taskmgr, HealthReport, Risk,
};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::sync::atomic::{AtomicBool, Ordering};

fn s(x: impl Into<SharedString>) -> SharedString { x.into() }

/// winit 0.30 在 `WAYLAND_DISPLAY` 非空时选 Wayland 后端，其 `set_visible()` 为空实现；
/// Slint 的 Wayland 分支在 hide() 时会 suspend 销毁窗口，show() 只能等 winit 的
/// `resumed()` 事件重建，而托盘点击 / 二次启动唤起不会产生该事件。
static WAYLAND_BACKEND: AtomicBool = AtomicBool::new(false);
/// 标记窗口已被关闭或隐藏（Wayland 下即已销毁），唤醒时改走窗口重建。
static WINDOW_SUSPENDED: AtomicBool = AtomicBool::new(false);

/// 窗口隐藏（托盘常驻）时的静默处理：
///
/// - X11 后端：Slint 的 hide() 只 set_visible(false)，GL 上下文与 winit 窗口都保留，
///   若隐藏瞬间仍有活动动画（如 busy Spinner 未被掐断），事件循环会持续 request_redraw
///   空转烧 CPU。这里主动关 busy、并把窗口 minimize 标记给 winit（配合
///   `has_active_animations() && !is_minimized_on_screen()` 的重绘门条件）。
/// - Wayland 后端：hide() 内部已 suspend()——销毁 GL 上下文与 winit 窗口，天然静默，
///   本函数只负责关 busy 动画源。
///
/// 唤醒（Show/Toggle）时对 X11 调 request_redraw 恢复渲染（dispatch_command 已有）。
fn suspend_quietly(ui: &AppWindow) {
    // busy Loading 遮罩里的 Spinner 是 indeterminate 动画：隐藏瞬间若 busy 仍为 true，
    // X11 下会驱动 60fps 空转重绘。托盘常驻时不可能有正在进行的操作反馈可见，直接关掉。
    if ui.get_busy() {
        ui.set_busy(false);
    }
    // 关闭可能未消散的 Toast（无动画，但保持状态干净）
    ui.set_toast_open(false);
    // X11：把窗口标记为最小化语义（不可见于屏幕），winit 适配器的重绘门会跳过它
    if !WAYLAND_BACKEND.load(Ordering::Relaxed) {
        ui.window().set_minimized(true);
    }
}

/// Wayland 后端下窗口销毁后无法由 show() 重建，重新执行一次自身以创建窗口。
/// 先主动释放 flock 并清理 socket，保证新进程能成为主实例。
fn restart_gui() {
    ipc::mark_respawning();
    ipc::release_lock();
    ipc::cleanup();
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .env("KYLIN_CLEANER_RESPAWN", "1")
            .spawn();
    }
    let _ = slint::quit_event_loop();
}

/// 构造一条可执行操作的描述（用于 Loading、Toast 与回滚中心记录）。
fn spec(
    module: &str, title: &str, detail: &str, risk_level: i32,
    command: String, kind: ExecKind,
) -> ExecSpec {
    ExecSpec {
        module: module.into(), title: title.into(), detail: detail.into(),
        risk_level, command, kind,
    }
}

/// 文件/缓存路径处置：用户目录走 XDG 回收站（无需 root），其它路径走白名单 Helper。
fn trash_spec(module: &str, title: &str, path: &str, risk_level: i32) -> ExecSpec {
    let home = std::env::var("HOME").unwrap_or_default();
    let user_scope = !home.is_empty() && path.starts_with(&home);
    let command = if user_scope {
        format!("移入 XDG 回收站：{}（可从回收站还原）", path)
    } else {
        format!("pkexec /usr/libexec/kylin-cleaner-helper trash-path {} --execute", path)
    };
    let detail = "先备份/移入回收站观察，确认无误后再彻底删除；全程可逆，绝不直接删除保护路径";
    let kind = if user_scope {
        ExecKind::User(UserAction::TrashPath { path: path.into() })
    } else {
        ExecKind::Helper { action: "trash-path", args: vec![path.into()] }
    };
    spec(module, title, detail, risk_level, command, kind)
}

/// 从体检结果里读取结构化缓存候选（路径、风险级别），点击时无需再遍历磁盘。
fn cache_item_rows(ui: &AppWindow) -> Vec<(String, i32)> {
    let rows = ui.get_cache_rows();
    (0..rows.row_count())
        .filter_map(|i| rows.row_data(i))
        .map(|c| (c.path.to_string(), c.risk_level))
        .collect()
}

/// 过滤、去重（父目录优先）、分组：用户级走 XDG 回收站，系统级合并为一次批量 Helper 动作。
fn plan_cache_cleanup(raw: Vec<(String, i32)>) -> (Vec<BatchItem>, Vec<String>) {
    let home = std::env::var("HOME").unwrap_or_default();
    let home_prefix = format!("{}/", home);
    let mut paths: Vec<(String, i32)> = raw.into_iter()
        .filter(|(p, lvl)| *lvl < 2 && std::path::Path::new(p).exists())
        .filter(|(p, _)| home.is_empty() || !p.starts_with(&format!("{}/.local/share/Trash", home)))
        .collect();
    paths.sort_by_key(|(p, _)| p.len());
    let mut unique: Vec<(String, i32)> = Vec::new();
    for (p, lvl) in paths {
        if unique.iter().any(|(parent, _)| p.starts_with(&format!("{}/", parent))) { continue; }
        unique.push((p, lvl));
    }
    let mut items = Vec::new();
    let mut root_paths = Vec::new();
    for (p, _) in unique {
        if !home.is_empty() && (p == home || p.starts_with(&home_prefix)) {
            items.push(BatchItem::User(UserAction::TrashPath { path: p }));
        } else {
            root_paths.push(p);
        }
    }
    if !root_paths.is_empty() {
        items.push(BatchItem::Helper("trash-paths", root_paths.clone()));
    }
    (items, root_paths)
}

fn run_cache_cleanup(ui: &AppWindow, items: Vec<BatchItem>, root_paths: Vec<String>) {
    if items.is_empty() {
        oplog::record(ui, "大文件与垃圾", "执行缓存清理", "已完成", 0, 0, "",
            "扫描结果中没有可清理项（高风险、保护路径与嵌套子目录均已跳过），未做任何变更");
        show_toast(ui, "当前没有需要清理的缓存项", 0);
        return;
    }
    let user_count = items.len() - usize::from(!root_paths.is_empty());
    executor::run(ui, spec("大文件与垃圾", "执行缓存清理",
        "用户目录移入 XDG 回收站，系统路径经一次 pkexec 批量移入备份快照；高风险、保护路径与嵌套子目录自动跳过", 0,
        format!("{} 个用户级 XDG 回收站项 + 1 次 pkexec trash-paths（{} 个系统路径）", user_count, root_paths.len()),
        ExecKind::Batch(items)));
}

/// 第一步：把扫描到的僵尸进程填入可勾选列表（每次扫描都重置勾选）。
fn apply_zombies(ui: &AppWindow, list: &[process::ZombieProcess]) {
    let rows: Vec<ZombieRow> = list.iter().map(|z| {
        let protected = z.ppid <= 1 || policy::is_protected_parent(&z.parent_comm);
        ZombieRow {
            pid: z.pid as i32,
            ppid: z.ppid as i32,
            comm: s(z.comm.clone()),
            parent_comm: s(z.parent_comm.clone()),
            advice: s(process::advice(z)),
            selected: false,
            protected,
        }
    }).collect();
    ui.set_zombie_count(rows.len() as i32);
    ui.set_zombie_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_zombie_selected_count(0);
}

/// 第二步：批量设置选中状态（全选只选非保护项），并同步已选计数。
fn set_zombie_selection(ui: &AppWindow, pick: impl Fn(&ZombieRow) -> bool) {
    let rows = ui.get_zombie_rows();
    let mut count = 0;
    for i in 0..rows.row_count() {
        if let Some(mut r) = rows.row_data(i) {
            r.selected = pick(&r);
            if r.selected { count += 1; }
            rows.set_row_data(i, r);
        }
    }
    ui.set_zombie_selected_count(count);
}

/// 第三步：按选中僵尸的父进程去重，批量发送 SIGCHLD 促其回收。
fn kill_selected_zombies(ui: &AppWindow) {
    let rows = ui.get_zombie_rows();
    let mut ppids: Vec<String> = Vec::new();
    for i in 0..rows.row_count() {
        if let Some(r) = rows.row_data(i) {
            if r.selected && !r.protected && r.ppid > 1 {
                let p = r.ppid.to_string();
                if !ppids.contains(&p) { ppids.push(p); }
            }
        }
    }
    if ppids.is_empty() {
        show_toast(ui, "请先勾选要结束的僵尸进程", 1);
        return;
    }
    let items: Vec<BatchItem> = ppids.iter()
        .map(|p| BatchItem::Helper("sigchld", vec![p.clone()]))
        .collect();
    let selected = ui.get_zombie_selected_count();
    executor::run(ui, spec("僵尸进程",
        &format!("结束所选 {} 个僵尸（{} 个父进程）", selected, ppids.len()),
        "按选中僵尸的父进程去重，逐一发送 SIGCHLD 促其 waitpid() 回收；不终止任何进程，PID 1 与 KYSEC 保护进程自动跳过",
        1,
        format!("pkexec /usr/libexec/kylin-cleaner-helper sigchld <PPID> --execute（批量 {} 项）", ppids.len()),
        ExecKind::Batch(items)));
}

/// 第二步：逐个反选（保护项不响应），并同步已选计数。
fn toggle_zombie(ui: &AppWindow, idx: i32) {
    if idx < 0 { return; }
    let rows = ui.get_zombie_rows();
    let i = idx as usize;
    if let Some(mut r) = rows.row_data(i) {
        if r.protected { return; }
        r.selected = !r.selected;
        rows.set_row_data(i, r);
    }
    let count = (0..rows.row_count())
        .filter_map(|j| rows.row_data(j))
        .filter(|r| r.selected)
        .count();
    ui.set_zombie_selected_count(count as i32);
}

/// 醒目的操作结果通知条，3.2 秒后自动消失；toast-id 防止旧定时器误关新通知。
fn show_toast(ui: &AppWindow, text: impl Into<SharedString>, level: i32) {
    let id = ui.get_toast_id() + 1;
    ui.set_toast_id(id);
    ui.set_toast_text(text.into());
    ui.set_toast_level(level);
    ui.set_toast_open(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(3200));
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_toast_id() == id { ui.set_toast_open(false); }
            }
        });
    });
}

/// 风险等级 → (中文标签, 级别序号)。颜色完全由 Slint 的 AppTheme 按亮暗主题决定，Rust 侧不硬编码色值。
fn risk_label_level(r: Risk) -> (SharedString, i32) {
    match r {
        Risk::Low => (s("低风险"), 0),
        Risk::Medium => (s("需确认"), 1),
        Risk::High => (s("高风险"), 2),
    }
}

fn to_advice(items: &[plan::PlanItem]) -> Vec<AdviceItem> {
    items.iter().map(|p| {
        let (label, level) = risk_label_level(p.risk);
        AdviceItem {
            module: s(p.module.clone()),
            title: s(p.title.clone()),
            detail: s(p.detail.clone()),
            estimate: s(p.estimate.clone()),
            risk: label,
            risk_level: level,
            command: s(p.command.clone()),
            needs_root: p.needs_root,
        }
    }).collect()
}

fn to_files(files: &[scanner::FileEntry]) -> Vec<FileRow> {
    files.iter().map(|f| {
        let (label, level) = risk_label_level(f.risk);
        FileRow {
            path: s(f.path.clone()),
            size: s(scanner::format_bytes(f.size_bytes)),
            days: s(f.modified_days_ago.to_string()),
            risk: label,
            risk_level: level,
        }
    }).collect()
}

fn to_services(list: &[services::ServiceEntry]) -> Vec<ServiceRow> {
    list.iter().map(|sv| ServiceRow {
        unit: s(sv.unit.clone()),
        active: s(sv.active_state.clone()),
        enabled: s(if sv.enabled { "enabled" } else { "disabled" }),
        description: s(sv.description.clone()),
        protected: sv.protected,
    }).collect()
}

fn to_autostart(list: &[autostart::AutostartEntry]) -> Vec<AutostartRow> {
    list.iter().map(|a| AutostartRow {
        name: s(a.name.clone()),
        source: s(a.source.clone()),
        exec: s(a.exec.clone()),
        enabled: a.enabled,
        protected: a.protected,
    }).collect()
}

fn to_mounts(list: &[mounts::MountEntry]) -> Vec<MountRow> {
    list.iter().map(|m| MountRow {
        device: s(m.device.clone()),
        mountpoint: s(m.mountpoint.clone()),
        size: s(m.size.clone()),
        avail: s(m.avail.clone()),
        fstype: s(m.fstype.clone()),
        noauto: m.noauto,
    }).collect()
}

fn to_packages(list: &[packages::PackageEntry]) -> Vec<PackageRow> {
    list.iter().take(60).map(|p| PackageRow {
        name: s(p.name.clone()),
        version: s(p.version.clone()),
        size: s(format!("{} MiB", p.installed_size_kb / 1024)),
        suggestion: s(p.suggestion.clone()),
        protected: p.is_system,
    }).collect()
}

fn apply_report(ui: &AppWindow, r: &HealthReport) {
    let m = &r.memory;
    ui.set_env_summary(s(env::summary(&r.env)));
    ui.set_mem_total(s(memory::format_kb(m.total_kb)));
    ui.set_mem_used(s(memory::format_kb(m.used_app_kb())));
    ui.set_mem_reclaim(s(memory::format_kb(m.reclaimable_kb())));
    ui.set_mem_used_pct(m.used_pct());
    ui.set_mem_cache_pct(m.cache_pct());
    apply_zombies(ui, &r.zombies);
    ui.set_service_count(r.services.len() as i32);
    ui.set_autostart_count(r.autostart.len() as i32);
    ui.set_package_count(r.packages.len() as i32);
    ui.set_cache_total(s(scanner::format_bytes(r.cache_hint.total_bytes)));
    ui.set_boot_time(s(services::boot_time_summary()));
    ui.set_advice_items(ModelRc::new(VecModel::from(to_advice(&r.advice))));
    ui.set_file_rows(ModelRc::new(VecModel::from(to_files(&r.top_files))));
    ui.set_service_rows(ModelRc::new(VecModel::from(to_services(&r.services))));
    ui.set_autostart_rows(ModelRc::new(VecModel::from(to_autostart(&r.autostart))));
    ui.set_mount_rows(ModelRc::new(VecModel::from(to_mounts(&r.mounts))));
    ui.set_package_rows(ModelRc::new(VecModel::from(to_packages(&r.packages))));
    let cache_lines: Vec<SharedString> = r.cache_hint.entries.iter()
        .map(|c| s(format!("  · {}  {}  [{}]  {}", c.name, scanner::format_bytes(c.size_bytes), c.risk.label(), c.path)))
        .collect();
    ui.set_cache_lines(ModelRc::new(VecModel::from(cache_lines)));
    // 同一次扫描的结构化缓存候选，供「执行缓存清理」直接取用，点击时不再遍历磁盘
    let cache_rows: Vec<CacheRow> = r.cache_hint.entries.iter().map(|c| CacheRow {
        name: s(c.name.clone()),
        path: s(c.path.clone()),
        risk_level: match c.risk { Risk::Low => 0, Risk::Medium => 1, Risk::High => 2 },
    }).collect();
    ui.set_cache_rows(ModelRc::new(VecModel::from(cache_rows)));
}

fn spawn_refresh(weak: slint::Weak<AppWindow>) { refresh_impl(weak, false); }
/// 执行完成后的静默刷新：更新数据但不弹体检 Toast，避免覆盖执行结果通知。
fn spawn_refresh_silent(weak: slint::Weak<AppWindow>) { refresh_impl(weak, true); }

fn refresh_impl(weak: slint::Weak<AppWindow>, silent: bool) {
    if let Some(ui) = weak.upgrade() {
        if !silent {
            ui.set_busy_text(s("正在扫描本机系统状态…"));
            ui.set_busy(true);
            ui.set_status_message(s("正在扫描本机系统状态…"));
        }
    }
    std::thread::spawn(move || {
        let report = HealthReport::collect();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                apply_report(&ui, &report);
                ui.set_busy(false);
                oplog::record(&ui, "一键体检", "本机只读扫描", "已完成", 0, 0,
                    "HealthReport::collect()",
                    &format!("扫描完成：{} 条建议、{} 个僵尸进程，全部数据来自只读扫描", report.advice.len(), report.zombies.len()));
                if !silent {
                    ui.set_status_message(s("体检完成 · 所有数据来自本机只读扫描"));
                    show_toast(&ui, format!("体检完成 · {} 条建议 · 僵尸 {} 个", report.advice.len(), report.zombies.len()), 0);
                }
            }
        });
    });
}

/// 统一分发来自任务栏托盘 / 单实例 socket / 界面按钮的指令。
/// 所有分发都经 `invoke_from_event_loop` 回到 UI 线程，避免跨线程操作组件。
fn dispatch_command(ui: &AppWindow, cmd: ipc::Command) {
    use ipc::Command::*;
    // Wayland 下窗口已被销毁：托盘 / 二次启动的唤醒改为重建窗口，避免"关掉后唤不回"。
    if matches!(cmd, Show | Toggle | Scan)
        && WAYLAND_BACKEND.load(Ordering::Relaxed)
        && WINDOW_SUSPENDED.load(Ordering::Relaxed)
    {
        restart_gui();
        return;
    }
    WINDOW_SUSPENDED.store(false, Ordering::Relaxed);
    // X11 下 suspend_quietly 曾把窗口标记为最小化以停掉重绘门；唤醒时恢复。
    if !WAYLAND_BACKEND.load(Ordering::Relaxed) {
        ui.window().set_minimized(false);
    }
    match cmd {
        Show => {
            let _ = ui.show();
            ui.window().request_redraw();
            ui.set_status_message(s("已从任务栏托盘恢复主界面 · 关闭窗口会自动最小化到托盘常驻"));
        }
        Toggle => {
            if ui.window().is_visible() {
                WINDOW_SUSPENDED.store(true, Ordering::Relaxed);
                suspend_quietly(ui);
                let _ = ui.hide();
            } else {
                let _ = ui.show();
                ui.window().request_redraw();
                ui.set_status_message(s("已从任务栏托盘恢复主界面 · 关闭窗口会自动最小化到托盘常驻"));
            }
        }
        Hide => {
            WINDOW_SUSPENDED.store(true, Ordering::Relaxed);
            suspend_quietly(ui);
            let _ = ui.hide();
        }
        Scan => {
            let _ = ui.show();
            ui.window().request_redraw();
            spawn_refresh(ui.as_weak());
        }
        Quit => {
            ipc::cleanup();
            let _ = slint::quit_event_loop();
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // 在任何 Slint 窗口/事件循环创建之前判定后端（winit 0.30 按 WAYLAND_DISPLAY 选择）。
    #[cfg(target_os = "linux")]
    WAYLAND_BACKEND.store(
        std::env::var("WAYLAND_DISPLAY").map(|v| !v.is_empty()).unwrap_or(false),
        Ordering::Relaxed,
    );

    gpu::maybe_reexec_with_gpu();

    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<ipc::Command>();
    // 默认强制单实例 + 托盘常驻；KYLIN_CLEANER_ALLOW_MULTI=1 仅供自动化截图/调试绕开。
    let allow_multi = std::env::var("KYLIN_CLEANER_ALLOW_MULTI")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !allow_multi {
        match ipc::acquire(cmd_tx.clone()) {
            Ok(ipc::Acquire::Secondary) => {
                println!("KylinCleaner 已有一个实例在运行，已唤起其主界面（单实例限制）。");
                return Ok(());
            }
            Ok(ipc::Acquire::Primary) => {}
            Err(e) => eprintln!("单实例守卫初始化失败（降级为不限制实例）：{}", e),
        }
    }

    let ui = AppWindow::new()?;
    let weak = ui.as_weak();

    let env = env::detect();
    ui.set_env_summary(s(env::summary(&env)));
    ui.set_status_message(s("正在扫描本机系统状态…"));
    spawn_refresh(weak.clone());

    let w = weak.clone();
    ui.on_refresh(move || {
        if let Some(ui) = w.upgrade() { ui.set_status_message(s("正在刷新…")); }
        spawn_refresh(w.clone());
    });

    let w = weak.clone();
    ui.on_run_check(move || {
        if let Some(ui) = w.upgrade() {
            ui.set_active_page(s("overview"));
            ui.set_status_message(s("一键体检进行中…"));
        }
        spawn_refresh(w.clone());
    });

    // ===== 一键优化：把体检快照中所有低风险动作聚合为一次批量执行 =====
    // 范围（全部低风险、可逆或仅影响干净缓存）：
    //   ① 释放可回收缓存（级别 1：仅 PageCache，先 sync，不影响应用数据）
    //   ② 低风险垃圾目录移入回收站/备份快照（复用缓存清理的过滤与去重链路）
    //   ③ 可逆禁用启用的非保护自启项（用户级 Hidden=true 覆盖，删除即恢复）
    // 需确认/高风险项（僵尸处置、服务停止、软件卸载）一律不自动执行。
    // 无任何可执行项时给出明确提示而不是空跑一次授权。
    let w = weak.clone();
    ui.on_one_click_optimize(move || {
        let Some(ui) = w.upgrade() else { return; };
        // 上一次体检快照尚未回填时先引导体检，避免拿着空数据做优化
        if ui.get_advice_items().row_count() == 0 {
            show_toast(&ui, "请先点击「一键体检」扫描系统状态，再执行一键优化", 1);
            return;
        }
        let mut items: Vec<BatchItem> = Vec::new();
        let mut steps: Vec<String> = Vec::new();

        // ① 内存释放：可回收缓存 > 64MiB 才值得执行（与体检建议同阈值）
        if ui.get_mem_cache_pct() > 0.0 {
            items.push(BatchItem::Helper("drop-caches", vec!["1".into()]));
            steps.push("释放可回收缓存".into());
        }

        // ② 低风险垃圾清理：直接复用体检回填的缓存候选（已含风险过滤与父目录去重）
        let raw = cache_item_rows(&ui);
        if !raw.is_empty() {
            let (cache_items, root_paths) = plan_cache_cleanup(raw);
            let n_user = cache_items.len() - usize::from(!root_paths.is_empty());
            let n_total = cache_items.len();
            if !cache_items.is_empty() {
                items.extend(cache_items);
                steps.push(format!("清理 {} 项低风险垃圾（{} 用户级回收站 + {} 系统路径）",
                    n_total, n_user, root_paths.len()));
            }
        }

        // ③ 可逆禁用自启：仅启用的非保护项，用户级覆盖无需 root
        let rows = ui.get_autostart_rows();
        let autostart_targets: Vec<String> = (0..rows.row_count())
            .filter_map(|i| rows.row_data(i))
            .filter(|r| r.enabled && !r.protected)
            .map(|r| r.name.to_string())
            .collect();
        if !autostart_targets.is_empty() {
            steps.push(format!("可逆禁用 {} 个自启项", autostart_targets.len()));
        }

        let autostart_count = autostart_targets.len();
        // 组装批量项：缓存清理项 + 逐个自启禁用（User 动作，无需 root，失败不影响其它项）
        for name in &autostart_targets {
            items.push(BatchItem::User(UserAction::AutostartToggle {
                name: name.clone(), enable: false,
            }));
        }
        let spec = spec("一键优化", "自动执行全部低风险优化",
            "聚合三步：① sync 后释放干净的可回收缓存（级别 1）；② 低风险垃圾移入 XDG 回收站/系统备份快照（可还原）；③ 非保护自启项写用户级 Hidden=true 覆盖（删除覆盖即恢复）。需确认与高风险项一律不自动执行，全程登记回滚中心",
            0,
            format!("pkexec drop-caches 1 + 批量 trash-paths + {} 个 autostart Hidden=true 覆盖", autostart_count),
            ExecKind::Batch(items));
        if steps.is_empty() {
            show_toast(&ui, "当前系统状态良好，没有可自动执行的优化项", 0);
            oplog::record(&ui, "一键优化", "自动执行全部低风险优化", "已完成", 0, 0, "",
                "体检快照中没有可自动执行的低风险项，未做任何变更");
            return;
        }
        oplog::record(&ui, "一键优化", "开始聚合优化", "执行中", 1, 0,
            &format!("{} 项操作", steps.len()), &steps.join("；"));
        show_toast(&ui, format!("开始一键优化：{}", steps.join("、")), 0);
        executor::run(&ui, spec);
    });

    // 亮/暗切换统一走 Slint 的 set-theme 回调（自定义色板 + std-widgets Palette 同步）。
    // KYLIN_CLEANER_DARK=1 可强制以暗色启动，便于跟随 UKUI/DDE 暗色主题或自动化截图核验。
    if std::env::var("KYLIN_CLEANER_DARK").map(|v| v == "1").unwrap_or(false) {
        ui.invoke_set_theme(true);
    }
    // KYLIN_CLEANER_PAGE=<页面 id> 直达指定模块，便于自动化截图逐页核验操作入口。
    if let Ok(page) = std::env::var("KYLIN_CLEANER_PAGE") {
        if !page.is_empty() {
            TM_ACTIVE.store(page.starts_with("tm-"), Ordering::Relaxed);
            ui.set_active_page(s(page));
        }
    }
    // 调试：KYLIN_CLEANER_FILL_OPS=N 填充演示记录，用于核验 50 条上限与列表滚动。
    if let Ok(n) = std::env::var("KYLIN_CLEANER_FILL_OPS") {
        if let Ok(n) = n.parse::<usize>() {
            oplog::fill_demo(&ui, n);
        }
    }
    // 调试：KYLIN_CLEANER_EXEC=1 触发一次安全的只读执行，=memory 触发内存释放，
    // =zombie 触发「全选非保护项 → 结束所选进程」批量链，=cache 触发缓存清理批量链，
    // 用于核验点击即执行反馈链与性能基准（配合隔离 HOME 与 KYLIN_CLEANER_HELPER）。
    match std::env::var("KYLIN_CLEANER_EXEC").as_deref() {
        Ok("1") => executor::run(&ui, spec("deb / libc 修复", "执行修复方案评估",
            "只读模拟依赖与 ELF DT_VERNEED 诊断，绝不安装或替换系统 libc6", 1,
            "apt-get install -s libc6（只读模拟）".into(),
            ExecKind::User(UserAction::ReadonlyDiagnose { path: "/bin/ls".into() }))),
        Ok("memory") => executor::run(&ui, spec("内存释放", "释放缓存（级别 1）",
            "仅清干净缓存，先 sync，不影响应用数据；执行前由 Helper 记录快照", 0,
            "pkexec /usr/libexec/kylin-cleaner-helper drop-caches 1 --execute".into(),
            ExecKind::Helper { action: "drop-caches", args: vec!["1".into()] })),
        Ok("zombie") => {
            apply_zombies(&ui, &process::scan_zombies());
            set_zombie_selection(&ui, |r| !r.protected);
            kill_selected_zombies(&ui);
        }
        // =cache 依赖 on_clean_cache_plan 绑定，统一放到所有回调绑定完成后再触发
        _ => {}
    }
    // KYLIN_CLEANER_ROLLBACK=1 直接打开回滚中心，便于自动化截图核验操作记录面板。
    if std::env::var("KYLIN_CLEANER_ROLLBACK").map(|v| v == "1").unwrap_or(false) {
        oplog::sync(&ui);
        ui.set_rollback_center_open(true);
    }

    let w = weak.clone();
    ui.on_select_page(move |page| {
        if let Some(ui) = w.upgrade() {
            ui.set_active_page(page.clone());
            // 采样线程据此决定是否采集；切到任务管理器页面时立即用最近一次快照重绘
            let tm_page = page.to_string().starts_with("tm-");
            TM_ACTIVE.store(tm_page, Ordering::Relaxed);
            if tm_page { tm_reapply(&ui); }
            ui.set_status_message(s(format!("当前页面：{}", page)));
        }
    });

    // ===== 总览建议行的「执行」：直接执行对应受控动作，不再打开计划弹窗 =====
    let w = weak.clone();
    ui.on_execute_advice(move |idx| {
        if let Some(ui) = w.upgrade() {
            let items = ui.get_advice_items();
            let Some(item) = items.row_data(idx as usize) else { return; };
            let module = item.module.to_string();
            let title = item.title.to_string();
            let command = item.command.to_string();
            match module.as_str() {
                "内存释放" => executor::run(&ui, spec("内存释放", &title,
                    "sync 后仅释放干净的可回收缓存，不影响应用数据", 0,
                    "pkexec /usr/libexec/kylin-cleaner-helper drop-caches 1 --execute".into(),
                    ExecKind::Helper { action: "drop-caches", args: vec!["1".into()] })),
                "大文件与垃圾" => {
                    let path = command.strip_prefix("trash-put ").unwrap_or("").trim();
                    if path.is_empty() {
                        show_toast(&ui, "该建议无可执行的路径", 2);
                        return;
                    }
                    executor::run(&ui, trash_spec("大文件与垃圾", &title, path, item.risk_level));
                }
                "僵尸进程" => {
                    ui.set_active_page(s("process"));
                    show_toast(&ui, "请在僵尸进程页勾选后点击「结束所选进程」", 1);
                }
                "启动项管理" => {
                    let rows = ui.get_autostart_rows();
                    let target = (0..rows.row_count())
                        .filter_map(|i| rows.row_data(i))
                        .find(|r| r.enabled && !r.protected);
                    match target {
                        Some(r) => executor::run(&ui, spec("启动项管理", &format!("可逆禁用：{}", r.name),
                            "用户级同名 .desktop + Hidden=true 覆盖，删除覆盖即恢复，无需 root", 0,
                            format!("写入 ~/.config/autostart/{}.desktop（Hidden=true）", r.name),
                            ExecKind::User(UserAction::AutostartToggle { name: r.name.to_string(), enable: false }))),
                        None => { ui.set_active_page(s("autostart")); show_toast(&ui, "暂无可执行的可评估启动项", 1); }
                    }
                }
                "系统服务管理" => {
                    let rows = ui.get_service_rows();
                    let target = (0..rows.row_count())
                        .filter_map(|i| rows.row_data(i))
                        .find(|r| r.active == "active" && r.enabled == "disabled" && !r.protected);
                    match target {
                        Some(r) => executor::run(&ui, spec("系统服务", &format!("停止服务：{}", r.unit),
                            "运行态 stop 与自启态 enable/disable 正交；变更前保存状态快照，默认不 mask", 1,
                            format!("pkexec /usr/libexec/kylin-cleaner-helper systemd-stop {} --execute", r.unit),
                            ExecKind::Helper { action: "systemd-stop", args: vec![r.unit.to_string()] })),
                        None => { ui.set_active_page(s("services")); show_toast(&ui, "暂无可评估的一次性运行服务", 1); }
                    }
                }
                _ => show_toast(&ui, "该建议暂无对应执行动作", 1),
            }
        }
    });

    let w = weak.clone();
    ui.on_drop_caches(move |level| {
        if let Some(ui) = w.upgrade() {
            let lv = level.to_string();
            executor::run(&ui, spec("内存释放", &format!("释放缓存（级别 {}）", level),
                "仅清干净缓存，先 sync，不影响应用数据；执行前由 Helper 记录快照", 0,
                format!("pkexec /usr/libexec/kylin-cleaner-helper drop-caches {} --execute", lv),
                ExecKind::Helper { action: "drop-caches", args: vec![lv] }));
        }
    });

    let w = weak.clone();
    ui.on_service_action(move |unit, dimension| {
        if let Some(ui) = w.upgrade() {
            let rows = ui.get_service_rows();
            let row = (0..rows.row_count()).filter_map(|i| rows.row_data(i))
                .find(|r| r.unit == unit);
            let Some(row) = row else {
                show_toast(&ui, "服务状态已变化，请先刷新后再执行", 2);
                return;
            };
            let (action, verb) = if dimension == "active" {
                if row.active == "active" { ("systemd-stop", "停止") } else { ("systemd-start", "启动") }
            } else if row.enabled == "enabled" {
                ("systemd-disable", "禁用自启")
            } else {
                ("systemd-enable", "启用自启")
            };
            executor::run(&ui, spec("系统服务", &format!("{} · {}", unit, verb),
                "运行态 / 自启态分离；变更前保存状态快照，默认不 mask，可回滚", 1,
                format!("pkexec /usr/libexec/kylin-cleaner-helper {} {} --execute", action, unit),
                ExecKind::Helper { action, args: vec![unit.to_string()] }));
        }
    });

    let w = weak.clone();
    ui.on_autostart_toggle(move |name, enabled| {
        if let Some(ui) = w.upgrade() {
            let verb = if enabled { "恢复启用" } else { "可逆禁用" };
            let cmd = if enabled {
                format!("删除 ~/.config/autostart/{}.desktop 覆盖文件", name)
            } else {
                format!("写入 ~/.config/autostart/{}.desktop（Hidden=true）", name)
            };
            executor::run(&ui, spec("启动项管理", &format!("启动项「{}」{}", name, verb),
                "用户级 XDG 同名覆盖，无需 root；系统更新不覆盖用户目录，删除覆盖即恢复", 0,
                cmd, ExecKind::User(UserAction::AutostartToggle {
                    name: name.to_string(), enable: enabled })));
        }
    });

    let w = weak.clone();
    ui.on_diagnose_file(move |path| {
        if let Some(ui) = w.upgrade() {
            let p = std::path::Path::new(&path);
            let sys_glibc = env::detect().glibc;
            let text = if p.is_file() && deb_doctor::is_elf(p) {
                match deb_doctor::diagnose_elf(p, &sys_glibc) {
                    Ok(d) => format!(
                        "架构: {} | 系统 glibc: {}\n最高需求: {}\n所需版本: {}\n结论: {}",
                        d.arch, d.system_glibc, d.max_required,
                        d.required_glibc.join(", "), d.note
                    ),
                    Err(e) => format!("诊断失败: {}", e),
                }
            } else if p.is_file() && path.ends_with(".deb") {
                match deb_doctor::inspect_deb(p) {
                    Ok(d) => format!("deb 归档成员: {}\n（安装前建议用 apt-get install -s 模拟依赖）", d.members.join(", ")),
                    Err(e) => format!("解析失败: {}", e),
                }
            } else {
                format!("文件不存在或格式不支持：{}\n可输入 /bin/ls 或任意 ELF / .deb 绝对路径进行诊断。", path)
            };
            ui.set_diagnosis_text(s(text));
            oplog::record(&ui, "deb / libc 修复", "ELF / deb GLIBC 诊断", "已完成", 0, 0,
                ui.get_diag_input().as_ref(), "解析 DT_VERNEED 并与本机 glibc 基线比对（只读）");
            show_toast(&ui, "GLIBC / ELF 诊断完成，结果已显示", 0);
        }
    });

    let w = weak.clone();
    ui.on_migrate_preview(move || {
        if let Some(ui) = w.upgrade() {
            let src = ui.get_migrate_source().to_string();
            let dst = ui.get_migrate_target().to_string();
            if src.is_empty() || dst.is_empty() {
                ui.set_status_message(s("请先填写源路径与目标挂载（或在下方拓扑点「设为目标」）"));
                oplog::record(&ui, "文件搬家", "执行搬家", "已拦截", 2, 1, "", "源路径或目标挂载为空");
                show_toast(&ui, "请先填写源路径与目标挂载", 2);
                return;
            }
            if policy::is_protected_path(std::path::Path::new(&src)) {
                ui.set_status_message(s("源路径位于系统保护名单，禁止搬家"));
                oplog::record(&ui, "文件搬家", "执行搬家", "已拦截", 2, 2, "", "源路径位于系统保护名单");
                show_toast(&ui, "源路径位于系统保护名单，禁止搬家", 2);
                return;
            }
            executor::run(&ui, spec("文件搬家", &format!("搬家：{} → {}", src, dst),
                "同设备 rename(2) 原子秒搬；跨设备先复制校验并保留源观察，manifest 支持一键回滚", 1,
                format!("pkexec /usr/libexec/kylin-cleaner-helper migrate {} {} --execute", src, dst),
                ExecKind::Helper { action: "migrate", args: vec![src, dst] }));
        }
    });

    // ===== 各功能模块操作入口：点击即执行 =====
    // 僵尸进程三步交互：① 扫描 ② 勾选（全选/全不选/逐个）③ 结束所选
    let w = weak.clone();
    ui.on_zombie_scan(move || {
        if let Some(ui) = w.upgrade() {
            let zs = process::scan_zombies();
            let n = zs.len();
            apply_zombies(&ui, &zs);
            oplog::record(&ui, "僵尸进程", "扫描僵尸进程", "已完成", 0, 0,
                "process::scan_zombies()",
                &format!("只读扫描 /proc，发现 {} 个僵尸进程，已刷新可勾选列表", n));
            ui.set_status_message(s(format!("扫描完成 · 发现 {} 个僵尸进程，请勾选后结束", n)));
            show_toast(&ui, format!("扫描完成 · 发现 {} 个僵尸进程", n), 0);
        }
    });

    let w = weak.clone();
    ui.on_zombie_select_all(move || {
        if let Some(ui) = w.upgrade() { set_zombie_selection(&ui, |r| !r.protected); }
    });

    let w = weak.clone();
    ui.on_zombie_select_none(move || {
        if let Some(ui) = w.upgrade() { set_zombie_selection(&ui, |_| false); }
    });

    let w = weak.clone();
    ui.on_zombie_toggle(move |idx| {
        if let Some(ui) = w.upgrade() { toggle_zombie(&ui, idx); }
    });

    let w = weak.clone();
    ui.on_zombie_kill_selected(move || {
        if let Some(ui) = w.upgrade() { kill_selected_zombies(&ui); }
    });

    let w = weak.clone();
    ui.on_clean_cache_plan(move || {
        let Some(ui) = w.upgrade() else { return; };
        let raw = cache_item_rows(&ui);
        if raw.is_empty() {
            // 启动后体检线程尚未回填候选：在后台线程扫描一次再回 UI 线程执行，
            // 既不让 UI 线程同步跑 dir_size，也不会误报「没有需要清理的缓存项」。
            let w2 = w.clone();
            std::thread::spawn(move || {
                let raw: Vec<(String, i32)> = scanner::summarize_caches().entries.iter()
                    .map(|c| (c.path.clone(), match c.risk {
                        Risk::Low => 0, Risk::Medium => 1, Risk::High => 2,
                    }))
                    .collect();
                let (items, root_paths) = plan_cache_cleanup(raw);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w2.upgrade() { run_cache_cleanup(&ui, items, root_paths); }
                });
            });
            return;
        }
        let (items, root_paths) = plan_cache_cleanup(raw);
        run_cache_cleanup(&ui, items, root_paths);
    });

    let w = weak.clone();
    ui.on_file_plan(move |idx| {
        if let Some(ui) = w.upgrade() {
            let rows = ui.get_file_rows();
            if let Some(f) = rows.row_data(idx as usize) {
                executor::run(&ui, trash_spec("大文件与垃圾",
                    &format!("移入回收站：{}", f.path), f.path.as_ref(), f.risk_level));
            }
        }
    });

    let w = weak.clone();
    ui.on_package_plan(move |idx| {
        if let Some(ui) = w.upgrade() {
            let rows = ui.get_package_rows();
            if let Some(p) = rows.row_data(idx as usize) {
                if p.protected {
                    oplog::record(&ui, "不常用软件", &format!("执行卸载：{}", p.name), "已拦截", 2, 2, "", "系统保护包禁止卸载");
                    show_toast(&ui, format!("{} 属于系统保护包，已拦截", p.name), 2);
                    return;
                }
                executor::run(&ui, spec("不常用软件", &format!("卸载：{}", p.name),
                    "先 apt-get remove --simulate 模拟依赖、备份 dpkg 状态快照，再固定参数卸载；系统元包已保护锁定", 1,
                    format!("pkexec /usr/libexec/kylin-cleaner-helper apt-remove {} --execute", p.name),
                    ExecKind::Helper { action: "apt-remove", args: vec![p.name.to_string()] }));
            }
        }
    });

    let w = weak.clone();
    ui.on_deb_fix_plan(move || {
        if let Some(ui) = w.upgrade() {
            let path = ui.get_diag_input().to_string();
            executor::run(&ui, spec("deb / libc 修复", "执行修复方案评估",
                "只读模拟依赖与 ELF DT_VERNEED 诊断，按 A→D 顺序选择最小侵入方案；严禁升级或替换系统 libc6", 2,
                "apt-get install -s libc6（只读模拟）+ ELF DT_VERNEED 诊断".into(),
                ExecKind::User(UserAction::ReadonlyDiagnose { path })));
        }
    });

    let w = weak.clone();
    ui.on_migrate_select_target(move |idx| {
        if let Some(ui) = w.upgrade() {
            let rows = ui.get_mount_rows();
            if let Some(m) = rows.row_data(idx as usize) {
                let mp = if m.mountpoint.is_empty() {
                    format!("{}（noauto 未挂载，需先 udisksctl mount）", m.device)
                } else { m.mountpoint.to_string() };
                ui.set_migrate_target(s(mp.clone()));
                ui.set_status_message(s(format!("已选目标挂载：{}；可用 {}", mp, m.avail)));
                oplog::record(&ui, "文件搬家", &format!("选择目标：{}", mp), "已完成", 0, 0, "", &format!("可用空间 {}", m.avail));
                show_toast(&ui, format!("已选目标：{}", mp), 0);
            }
        }
    });

    let w = weak.clone();
    ui.on_refresh_logs(move || {
        if let Some(ui) = w.upgrade() {
            const LOG: &str = "/var/log/kylin-cleaner/audit.log";
            let user_log = std::env::var("HOME").unwrap_or_default()
                + "/.local/share/kylin-cleaner/audit.log";
            let mut parts = Vec::new();
            for p in [LOG.to_string(), user_log] {
                match std::fs::read_to_string(&p) {
                    Ok(t) => {
                        let lines: Vec<&str> = t.lines().rev().take(30).collect();
                        parts.push(format!("{}（最近 {} 行）\n{}", p, lines.len(), lines.into_iter().rev().collect::<Vec<_>>().join("\n")));
                    }
                    Err(_) => parts.push(format!("{} 尚不存在或不可读。", p)),
                }
            }
            ui.set_log_text(s(parts.join("\n\n")));
            oplog::record(&ui, "审计日志", "刷新审计日志", "已完成", 0, 0,
                "/var/log/kylin-cleaner/audit.log", "只读显示最近 30 行（含用户级审计）");
            ui.set_status_message(s("审计日志已刷新（只读）"));
            show_toast(&ui, "审计日志已刷新（只读）", 0);
        }
    });

    let w = weak.clone();
    ui.on_close_toast(move || {
        if let Some(ui) = w.upgrade() {
            ui.set_toast_open(false);
            ui.set_toast_id(ui.get_toast_id() + 1);
        }
    });

    // ===== 回滚中心：打开/关闭、选中记录、按记录立即回滚 =====
    let w = weak.clone();
    ui.on_open_rollback_center(move || {
        if let Some(ui) = w.upgrade() {
            oplog::sync(&ui);
            let sel = ui.get_operation_selected();
            if sel < 0 || oplog::find(sel).is_none() {
                ui.set_operation_selected(-1);
                ui.set_operation_detail(s("从左侧选择一条操作，查看命令、执行结果与回滚方式。"));
            }
            ui.set_rollback_center_open(true);
            ui.set_status_message(s("回滚中心已打开 · 最多保留最近 50 个操作"));
        }
    });

    let w = weak.clone();
    ui.on_close_rollback_center(move || {
        if let Some(ui) = w.upgrade() {
            ui.set_rollback_center_open(false);
        }
    });

    let w = weak.clone();
    ui.on_select_operation(move |id| {
        if let Some(ui) = w.upgrade() {
            oplog::select(&ui, id);
        }
    });

    let w = weak.clone();
    ui.on_rollback_operation(move |id| {
        if let Some(ui) = w.upgrade() {
            let op = match oplog::find(id) {
                None => {
                    show_toast(&ui, "该操作记录已超出最近 50 条范围", 2);
                    return;
                }
                Some(o) => o,
            };
            ui.set_rollback_center_open(false);
            executor::run(&ui, spec("回滚中心", &format!("回滚：{}", op.title),
                "按 manifest 逆序恢复：先还原移入备份的文件/目录，再按状态快照恢复服务；用户目录文件可从回收站还原", 1,
                "pkexec /usr/libexec/kylin-cleaner-helper restore-snapshot latest --execute".into(),
                ExecKind::Helper { action: "restore-snapshot", args: vec!["latest".into()] }));
        }
    });

    // ===== 内置目录选择器：三个「浏览…」入口共用的只读浏览弹窗 =====
    let w = weak.clone();
    ui.on_open_picker(move |target| {
        if let Some(ui) = w.upgrade() { picker::open(&ui, target.as_ref()); }
    });

    let w = weak.clone();
    ui.on_close_picker(move || {
        if let Some(ui) = w.upgrade() { picker::close(&ui); }
    });

    let w = weak.clone();
    ui.on_picker_go(move |path| {
        if let Some(ui) = w.upgrade() { picker::go(&ui, path.as_ref()); }
    });

    let w = weak.clone();
    ui.on_picker_up(move || {
        if let Some(ui) = w.upgrade() { picker::up(&ui); }
    });

    let w = weak.clone();
    ui.on_picker_enter(move |idx| {
        if let Some(ui) = w.upgrade() { picker::enter(&ui, idx); }
    });

    let w = weak.clone();
    ui.on_picker_choose_current(move || {
        if let Some(ui) = w.upgrade() { picker::choose_current(&ui); }
    });

    // 调试：KYLIN_CLEANER_PICKER=<目标> 直接打开选择器，便于自动化截图核验。
    if let Ok(target) = std::env::var("KYLIN_CLEANER_PICKER") {
        if !target.is_empty() { picker::open(&ui, &target); }
    }
    // 调试：KYLIN_CLEANER_PICKER_TEST=<目录> 走「打开 → 跳转 → 选择当前目录」链路。
    // Wayland 会话下 xdotool 无法操作原生窗口，用此开关核验回填与 Toast。
    if let Ok(dir) = std::env::var("KYLIN_CLEANER_PICKER_TEST") {
        if !dir.is_empty() {
            picker::open(&ui, "migrate-target");
            picker::go(&ui, &dir);
            picker::choose_current(&ui);
        }
    }

    // ===== 任务管理器：4 个页面共用采样线程与执行链 =====
    let w = weak.clone();
    ui.on_tm_refresh(move || { tm_refresh_now(w.clone()); });

    let w = weak.clone();
    ui.on_tm_set_sort(move |n| {
        if let Some(ui) = w.upgrade() {
            ui.set_tm_sort(n);
            tm_reapply(&ui);
            ui.set_status_message(s(match n { 1 => "进程已按内存排序", 2 => "进程已按 PID 排序", _ => "进程已按 CPU 排序" }));
        }
    });

    let w = weak.clone();
    ui.on_tm_select_process(move |pid| {
        if let Some(ui) = w.upgrade() { tm_select_process(&ui, pid); }
    });

    let w = weak.clone();
    ui.on_tm_terminate(move |pid, mode| {
        if let Some(ui) = w.upgrade() { tm_terminate(&ui, pid, mode.as_ref()); }
    });

    let w = weak.clone();
    ui.on_tm_apply_filter(move || {
        if let Some(ui) = w.upgrade() {
            let p = ui.get_tm_port().to_string();
            tm_reapply(&ui);
            show_toast(&ui, if p.trim().is_empty() { "已显示全部连接".into() }
                else { format!("已按端口 {} 筛选连接", p.trim()) }, 0);
        }
    });

    // 调试：KYLIN_CLEANER_TM_TERMINATE=<pid> 触发一次结束进程链，
    // 配合本地 fake helper 核验「旧版 Helper 自动降级」与执行反馈。
    if let Ok(pid) = std::env::var("KYLIN_CLEANER_TM_TERMINATE") {
        if let Ok(pid) = pid.parse::<i32>() { tm_terminate(&ui, pid, "term"); }
    }

    spawn_taskmgr(weak.clone());

    // 调试：单实例轮播任务管理器 4 页，便于自动化截图逐页核验（不影响正式交互）。
    if let Ok(sec) = std::env::var("KYLIN_CLEANER_TM_SEQ") {
        let secs = sec.parse::<u64>().unwrap_or(3).max(2);
        let w = weak.clone();
        std::thread::spawn(move || {
            for page in ["tm-process", "tm-performance", "tm-resource", "tm-connection"] {
                let w = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        TM_ACTIVE.store(true, Ordering::Relaxed);
                        ui.set_active_page(s(page));
                        tm_reapply(&ui);
                    }
                });
                std::thread::sleep(std::time::Duration::from_secs(secs));
            }
        });
    }

    // 指令分发线程：托盘菜单、第二个进程的 show 汇入 Slint 事件循环。
    // 界面不再提供单独的「托盘」按钮，隐藏主界面统一由关闭窗口触发。
    let w = weak.clone();
    std::thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            let w = w.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    dispatch_command(&ui, cmd);
                }
            })
            .is_err()
            {
                break;
            }
        }
    });

    // 任务栏托盘：注册成功后关闭窗口=隐藏到托盘（进程常驻），可由托盘菜单恢复或退出。
    let tray_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _tray_handle = if allow_multi {
        None
    } else {
        // UKUI 面板默认把新 SNI 应用隐藏，先自愈配置再注册，保证托盘入口可见。
        tray::ensure_tray_visible();
        match tray::spawn(cmd_tx.clone()) {
            Ok(h) => {
                tray_ready.store(true, std::sync::atomic::Ordering::Relaxed);
                Some(h)
            }
            Err(e) => {
                eprintln!("托盘注册失败：{}；关闭窗口将直接退出程序。", e);
                None
            }
        }
    };

    let w = weak.clone();
    let ready = tray_ready.clone();
    ui.window().on_close_requested(move || {
        if ready.load(std::sync::atomic::Ordering::Relaxed) {
            WINDOW_SUSPENDED.store(true, Ordering::Relaxed);
            if let Some(ui) = w.upgrade() {
                suspend_quietly(&ui);
            }
            // 关闭窗口 = 自动最小化到任务栏托盘：再自愈一次 UKUI 面板显示列表，
            // 避免启动后面板把本应用重新写回 hideApp 导致托盘图标不可见。
            tray::ensure_tray_visible();
            if let Some(ui) = w.upgrade() {
                ui.set_status_message(s(
                    "已自动最小化到任务栏托盘，程序保持后台常驻；点击托盘图标可恢复主界面",
                ));
            }
        } else {
            // 没有托盘时不能常驻，否则用户关掉窗口后无法再唤回。
            let _ = slint::quit_event_loop();
        }
        slint::CloseRequestResponse::HideWindow
    });

    // 无边框 Header 的 ✕ 按钮：与系统关闭完全同路（托盘就绪→常驻隐藏，未就绪→退出）。
    // Wayland 下 hide() 会销毁窗口，标记 WINDOW_SUSPENDED 让采样停摆、唤醒走重建。
    let w = weak.clone();
    let ready = tray_ready.clone();
    ui.on_close_requested(move || {
        let hide = ready.load(std::sync::atomic::Ordering::Relaxed);
        if hide {
            WINDOW_SUSPENDED.store(true, Ordering::Relaxed);
            if let Some(ui) = w.upgrade() {
                suspend_quietly(&ui);
            }
            tray::ensure_tray_visible();
            if let Some(ui) = w.upgrade() {
                ui.set_status_message(s(
                    "已自动最小化到任务栏托盘，程序保持后台常驻；点击托盘图标可恢复主界面",
                ));
            }
        } else {
            let _ = slint::quit_event_loop();
        }
        if let Some(ui) = w.upgrade() {
            let _ = ui.window().hide();
        }
    });

    // 调试：缓存清理批量链需在 on_clean_cache_plan 绑定之后触发，用于性能基准与回归核验。
    if std::env::var("KYLIN_CLEANER_EXEC").ok().as_deref() == Some("cache") {
        ui.invoke_clean_cache_plan();
    }

    // Wayland 下 winit 的 set_window_icon 是空实现（winit-0.30.13 wayland/window/mod.rs:433），
    // 任务栏/合成器无法用窗口像素图标，只能靠 app_id 匹配 desktop 文件取 hicolor 图标。
    // 必须在 ui.show() 之前设置（Slint 文档要求），与 desktop 文件名 kylin-cleaner 一致。
    let _ = slint::set_xdg_app_id("kylin-cleaner");

    // 常驻关键：默认 run() 会在最后一个窗口关闭后结束事件循环；
    // run_event_loop_until_quit() 关闭 quit-on-last-window-closed，窗口隐藏后仍可被托盘唤回。
    ui.show()?;
    slint::run_event_loop_until_quit()?;
    ipc::cleanup();
    Ok(())
}

// ===== 任务管理器：/proc 与 /sys 只读采样 → Slint 属性（参考 Argus 信息架构）=====

/// 概况带迷你曲线的容量（最近 60 次采样，每 2 秒一次，约 2 分钟）。
const TM_HISTORY: usize = 60;

#[derive(Clone, Default)]
struct TmHist {
    cpu: Vec<f32>, mem: Vec<f32>, disk: Vec<f32>, net: Vec<f32>,
}

/// 最近一次完整快照：排序、筛选、选中详情等 UI 操作直接复用，不必重新遍历 /proc。
static TM_LAST: std::sync::Mutex<Option<std::sync::Arc<taskmgr::Snapshot>>> = std::sync::Mutex::new(None);
static TM_SAMPLES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 任务管理器分类当前是否可见：不可见时采样线程休眠，避免常驻遍历 /proc 浪费 CPU。
static TM_ACTIVE: AtomicBool = AtomicBool::new(false);

fn hist_push(v: &mut Vec<f32>, x: f32) {
    v.push(x);
    if v.len() > TM_HISTORY { v.remove(0); }
}

/// 把速率类指标折算成 0–100 的相对高度（10 MB/s 为满格），供迷你曲线显示。
fn tm_hist_values(snap: &taskmgr::Snapshot) -> (f32, f32, f32, f32) {
    let mem_pct = if snap.mem.total_kb > 0 {
        100.0 * snap.mem.used_kb as f32 / snap.mem.total_kb as f32
    } else { 0.0 };
    let rate_pct = |v: f64| (v / (10.0 * 1024.0 * 1024.0) * 100.0).min(100.0) as f32;
    (
        snap.cpu.total_pct.clamp(0.0, 100.0),
        mem_pct.clamp(0.0, 100.0),
        rate_pct(snap.io.disk_read_bps + snap.io.disk_write_bps),
        rate_pct(snap.io.net_rx_bps + snap.io.net_tx_bps),
    )
}

fn tm_model(v: Vec<f32>) -> ModelRc<f32> { ModelRc::new(VecModel::from(v)) }

/// 把一次采样结果应用到界面：概况带、4 个页面模型与文本。
fn apply_tm_snapshot(ui: &AppWindow, snap: std::sync::Arc<taskmgr::Snapshot>, hist: Option<&TmHist>) {
    *TM_LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap.clone());
    let snap = snap.as_ref();
    let page = ui.get_active_page().to_string();
    // 只有真正采样才递增计数；排序、筛选、切页等重绘不得虚增「第 N 次采样」
    let n = TM_SAMPLES.load(Ordering::Relaxed);

    ui.set_tm_cpu_value(s(format!("{:.0}%", snap.cpu.total_pct)));
    ui.set_tm_cpu_sub(s(format!("{} 核 · 负载 {:.2} / {:.2} / {:.2}",
        snap.cpu.cores, snap.cpu.loadavg[0], snap.cpu.loadavg[1], snap.cpu.loadavg[2])));
    ui.set_tm_mem_value(s(taskmgr::fmt_bytes(snap.mem.used_kb.saturating_mul(1024))));
    ui.set_tm_mem_sub(s(format!("可用 {} / 共 {}",
        taskmgr::fmt_bytes(snap.mem.available_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.total_kb.saturating_mul(1024)))));
    let disk_sum = snap.io.disk_read_bps + snap.io.disk_write_bps;
    let net_sum = snap.io.net_rx_bps + snap.io.net_tx_bps;
    ui.set_tm_disk_value(s(taskmgr::fmt_rate(disk_sum)));
    ui.set_tm_disk_sub(s(format!("读 {} · 写 {}",
        taskmgr::fmt_rate(snap.io.disk_read_bps), taskmgr::fmt_rate(snap.io.disk_write_bps))));
    ui.set_tm_net_value(s(taskmgr::fmt_rate(net_sum)));
    ui.set_tm_net_sub(s(format!("收 {} · 发 {} · {}",
        taskmgr::fmt_rate(snap.io.net_rx_bps), taskmgr::fmt_rate(snap.io.net_tx_bps),
        if snap.io.net_iface.is_empty() { "无活动网卡" } else { &snap.io.net_iface })));

    if let Some(h) = hist {
        ui.set_hist_cpu(tm_model(h.cpu.clone()));
        ui.set_hist_mem(tm_model(h.mem.clone()));
        ui.set_hist_disk(tm_model(h.disk.clone()));
        ui.set_hist_net(tm_model(h.net.clone()));
    }

    // 按当前页面重建对应模型：概况带与历史总是更新，表格只更新可见页
    match page.as_str() {
        "tm-performance" => {
    let freq = snap.cpu.freq_mhz.map(|v| format!("{v} MHz")).unwrap_or_else(|| "不可用".into());
    let temp = snap.cpu.temp_c.map(|v| format!("{v:.0} °C")).unwrap_or_else(|| "不可用".into());
    ui.set_tm_perf_text(s(format!(
        "CPU：{:.1}% · {} 核 · 频率 {} · 温度 {}（/proc/stat、/sys）\n\
         内存：已用 {} / 共 {}（可用 {} · 缓存 {} · 缓冲 {}）\n\
         交换分区：已用 {} / 共 {}\n\
         磁盘：读 {} · 写 {}（/proc/diskstats，扇区 × 512）\n\
         网络：收 {} · 发 {}（网卡 {}，排除 lo）\n\
         负载：{:.2} / {:.2} / {:.2} · 已运行 {}",
        snap.cpu.total_pct, snap.cpu.cores, freq, temp,
        taskmgr::fmt_bytes(snap.mem.used_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.total_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.available_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.cached_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.buffers_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.swap_used_kb.saturating_mul(1024)),
        taskmgr::fmt_bytes(snap.mem.swap_total_kb.saturating_mul(1024)),
        taskmgr::fmt_rate(snap.io.disk_read_bps), taskmgr::fmt_rate(snap.io.disk_write_bps),
        taskmgr::fmt_rate(snap.io.net_rx_bps), taskmgr::fmt_rate(snap.io.net_tx_bps),
        if snap.io.net_iface.is_empty() { "—" } else { &snap.io.net_iface },
        snap.cpu.loadavg[0], snap.cpu.loadavg[1], snap.cpu.loadavg[2],
        taskmgr::fmt_uptime(snap.cpu.uptime_secs),
    )));
    ui.set_tm_core_pcts(tm_model(snap.cpu.per_core_pct.clone()));
    ui.set_tm_core_labels(ModelRc::new(VecModel::from(
        snap.cpu.per_core_pct.iter().map(|c| s(format!("{:.0}%", c))).collect::<Vec<_>>(),
    )));

        }
        "tm-resource" => {
    ui.set_tm_resource_text(s(format!(
        "进程 {} · 线程 {} · 文件描述符 {} · TCP 连接 {} · 监听端口 {} · 分区 {}",
        snap.process_count, snap.thread_count, snap.fd_count,
        snap.tcp_count, snap.listen_count, snap.disks.len(),
    )));
    let mut fd_top: Vec<&taskmgr::ProcessEntry> = snap.processes.iter().collect();
    fd_top.sort_by_key(|a| std::cmp::Reverse(a.fds));
    let fd_rows: Vec<FdRow> = fd_top.iter().take(8).map(|p| FdRow {
        pid: p.pid as i32,
        name: s(p.comm.clone()),
        fds: s(p.fds.to_string()),
        threads: s(p.threads.to_string()),
    }).collect();
    ui.set_tm_fd_rows(ModelRc::new(VecModel::from(fd_rows)));
    let disk_rows: Vec<DiskRow> = snap.disks.iter().map(|d| DiskRow {
        mount: s(d.mount.clone()), fs: s(d.fs.clone()),
        total: s(taskmgr::fmt_bytes(d.total_bytes)),
        used: s(taskmgr::fmt_bytes(d.used_bytes)),
        pct: if d.total_bytes > 0 { 100.0 * d.used_bytes as f32 / d.total_bytes as f32 } else { 0.0 },
    }).collect();
    ui.set_tm_disk_rows(ModelRc::new(VecModel::from(disk_rows)));

        }
        "tm-process" => {
    // 进程表：搜索过滤 → 排序 → 限量，避免大表每次采样重建造成卡顿
    let search = ui.get_tm_search().to_string().to_lowercase();
    let mut ps = snap.processes.clone();
    if !search.is_empty() {
        ps.retain(|p| p.comm.to_lowercase().contains(&search)
            || p.cmdline.to_lowercase().contains(&search)
            || p.pid.to_string().contains(&search));
    }
    match ui.get_tm_sort() {
        1 => ps.sort_by_key(|a| std::cmp::Reverse(a.mem_kb)),
        2 => ps.sort_by_key(|p| p.pid),
        _ => ps.sort_by(|a, b| b.cpu_pct.partial_cmp(&a.cpu_pct).unwrap_or(std::cmp::Ordering::Equal)),
    }
    ps.truncate(120);
    let rows: Vec<ProcessRow> = ps.iter().map(|p| ProcessRow {
        pid: p.pid as i32, ppid: p.ppid as i32, name: s(p.comm.clone()),
        cpu: s(format!("{:.1}%", p.cpu_pct)),
        mem: s(taskmgr::fmt_bytes(p.mem_kb.saturating_mul(1024))),
        threads: s(p.threads.to_string()), fds: s(p.fds.to_string()),
        state: s(p.state_label.clone()), user: s(p.user.clone()),
        cmdline: s(p.cmdline.clone()), protected: p.protected,
    }).collect();
    ui.set_tm_process_rows(ModelRc::new(VecModel::from(rows)));

        }
        "tm-connection" => {
    let port = ui.get_tm_port().to_string();
    let port = port.trim();
    let mut conns: Vec<&taskmgr::Connection> = snap.connections.iter()
        .filter(|c| port.is_empty()
            || c.local.ends_with(&format!(":{port}"))
            || c.remote.ends_with(&format!(":{port}")))
        .collect();
    conns.truncate(120);
    let conn_rows: Vec<ConnRow> = conns.iter().map(|c| ConnRow {
        proto: s(c.proto.clone()), local: s(c.local.clone()), remote: s(c.remote.clone()),
        state: s(c.state.clone()), pid: c.pid.unwrap_or(0) as i32,
        proc_name: s(c.comm.clone()),
    }).collect();
    ui.set_tm_conn_rows(ModelRc::new(VecModel::from(conn_rows)));
        }
        _ => {}
    }
    ui.set_tm_status(s(format!("每 2 秒自动刷新 · 第 {} 次采样 · {} 进程 / {} 连接", n, snap.process_count, snap.connections.len())));
}

/// 复用最近一次快照重绘（排序、端口筛选等不需要重新遍历 /proc）。
fn tm_reapply(ui: &AppWindow) {
    let snap = TM_LAST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(snap) = snap { apply_tm_snapshot(ui, snap, None); }
}

fn tm_select_process(ui: &AppWindow, pid: i32) {
    ui.set_tm_selected_pid(pid);
    let snap = TM_LAST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let text = snap.as_ref().and_then(|sn| sn.processes.iter().find(|p| p.pid as i32 == pid))
        .map(|p| format!(
            "PID {} · {} · 状态 {} · 父进程 {} · nice {} · CPU {:.1}% · 内存 {} · 线程 {} · FD {} · 用户 {}\n命令行：{}",
            p.pid, p.comm, p.state_label, p.ppid, p.nice, p.cpu_pct,
            taskmgr::fmt_bytes(p.mem_kb.saturating_mul(1024)), p.threads, p.fds, p.user,
            if p.cmdline.is_empty() { "（内核线程或不可读）" } else { &p.cmdline },
        ))
        .unwrap_or_else(|| format!("PID {} 已不在最新采样结果中", pid));
    ui.set_tm_selected_detail(s(text));
}

fn tm_terminate(ui: &AppWindow, pid: i32, mode: &str) {
    if pid <= 0 {
        show_toast(ui, "请先在进程表或连接表选中一个进程", 1);
        return;
    }
    if pid == std::process::id() as i32 {
        show_toast(ui, "不能结束本程序自身", 2);
        return;
    }
    let mode = if mode == "kill" { "kill" } else { "term" };
    let snap = TM_LAST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let found = snap.as_ref().and_then(|sn| sn.processes.iter().find(|p| p.pid as i32 == pid));
    if found.is_some_and(|p| p.protected) {
        show_toast(ui, "PID 1 或内核线程属于系统保护项，禁止结束", 2);
        return;
    }
    let comm = found.map(|p| p.comm.clone()).unwrap_or_else(|| "未知进程".into());
    let label = if mode == "kill" { "强制结束" } else { "结束" };
    executor::run(ui, spec("任务管理器", &format!("{}进程 {}（{}）", label, pid, comm),
        "向目标进程发送 SIGTERM（强制结束为 SIGKILL）；Helper 二次校验 PID 1、内核线程、系统保护名单与提权父进程。终止进程不可自动回滚，仅登记审计与回滚中心",
        1,
        format!("pkexec /usr/libexec/kylin-cleaner-helper terminate-process {} {} --execute", pid, mode),
        ExecKind::Helper { action: "terminate-process", args: vec![pid.to_string(), mode.into()] }));
}

/// 立即采样一次（后台线程，避免阻塞 UI）。
fn tm_refresh_now(weak: slint::Weak<AppWindow>) {
    std::thread::spawn(move || {
        let snap = std::sync::Arc::new(taskmgr::sample());
        TM_SAMPLES.fetch_add(1, Ordering::Relaxed);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                apply_tm_snapshot(&ui, snap, None);
                show_toast(&ui, "已完成一次即时采样", 0);
            }
        });
    });
}

/// 每 2 秒采样线程：始终维护 60 点历史，仅在任务管理器页面可见且开启自动刷新时更新属性。
fn spawn_taskmgr(weak: slint::Weak<AppWindow>) {
    std::thread::spawn(move || {
        let mut hist = TmHist::default();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            // 分类不可见或窗口已隐藏（托盘常驻）时不遍历 /proc：
            // 清理、总览等页面与最小化状态都不承担任务管理器采样开销
            if !TM_ACTIVE.load(Ordering::Relaxed) || WINDOW_SUSPENDED.load(Ordering::Relaxed) {
                continue;
            }
            let snap = std::sync::Arc::new(taskmgr::sample());
            TM_SAMPLES.fetch_add(1, Ordering::Relaxed);
            let v = tm_hist_values(&snap);
            hist_push(&mut hist.cpu, v.0);
            hist_push(&mut hist.mem, v.1);
            hist_push(&mut hist.disk, v.2);
            hist_push(&mut hist.net, v.3);
            let h = hist.clone();
            let w = weak.clone();
            if slint::invoke_from_event_loop(move || {
                let Some(ui) = w.upgrade() else { return; };
                if !ui.get_active_page().to_string().starts_with("tm-") { return; }
                if !ui.get_tm_auto() { return; }
                apply_tm_snapshot(&ui, snap, Some(&h));
            }).is_err() { break; }
        }
    });
}
