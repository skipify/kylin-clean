//! 回滚中心：最近操作记录（上限 50 条，最新在前）与真实执行结果说明。
//!
//! 记录只保存在 UI 线程内（thread_local），不落盘、不含任何敏感数据；
//! 真正的持久化由 root Helper 的审计日志 `/var/log/kylin-cleaner/audit.log` 负责。

use slint::{ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use crate::{AppWindow, OperationRow};

pub const MAX_OPERATIONS: usize = 50;

/// 白名单 Helper 的安装路径与调用范式（与 packaging/ 与 crates/helper 一致）。
pub const HELPER_PATH: &str = "/usr/libexec/kylin-cleaner-helper";
pub const EXEC_HINT: &str = "pkexec /usr/libexec/kylin-cleaner-helper <白名单动作> [参数] --execute";

fn ss(x: impl Into<SharedString>) -> SharedString {
    x.into()
}

#[derive(Clone)]
pub struct Op {
    pub id: i32,
    pub time: String,
    pub module: String,
    pub title: String,
    pub status: String,
    pub status_level: i32, // 0 绿（完成/已取消） / 1 黄（待确认/已登记） / 2 红（拦截/警告）
    pub risk_level: i32,
    pub command: String,
    pub detail: String,
}

thread_local! {
    static LOG: RefCell<VecDeque<Op>> = RefCell::new(VecDeque::with_capacity(MAX_OPERATIONS));
    static NEXT_ID: Cell<i32> = const { Cell::new(1) };
}

/// 本地时间 HH:MM:SS（用 libc 的 localtime_r，不额外启动子进程）。
fn now_hms() -> String {
    unsafe {
        let mut t: libc::time_t = 0;
        libc::time(&mut t);
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

/// 入队并强制上限：最新在前，超过 50 条自动丢弃最旧的一条。
fn push_limited(log: &mut VecDeque<Op>, op: Op) {
    log.push_front(op);
    while log.len() > MAX_OPERATIONS {
        log.pop_back();
    }
}

/// 记录一次操作并同步到界面；参数与列表/详情展示字段一一对应，故统一收口而非拆包。
#[allow(clippy::too_many_arguments)]
pub fn record(
    ui: &AppWindow,
    module: &str,
    title: &str,
    status: &str,
    status_level: i32,
    risk_level: i32,
    command: &str,
    detail: &str,
) -> i32 {
    let id = NEXT_ID.with(|c| {
        let v = c.get();
        c.set(v + 1);
        v
    });
    LOG.with(|log| {
        let mut log = log.borrow_mut();
        push_limited(
            &mut log,
            Op {
                id,
                time: now_hms(),
                module: module.to_string(),
                title: title.to_string(),
                status: status.to_string(),
                status_level,
                risk_level,
                command: command.to_string(),
                detail: detail.to_string(),
            },
        );
    });
    sync(ui);
    id
}

/// 把线程内日志推送为 Slint 模型，并刷新计数与选中项详情。
pub fn sync(ui: &AppWindow) {
    let rows: Vec<OperationRow> = LOG.with(|log| {
        log.borrow()
            .iter()
            .map(|o| OperationRow {
                id: o.id,
                time: ss(o.time.clone()),
                module: ss(o.module.clone()),
                title: ss(o.title.clone()),
                status: ss(o.status.clone()),
                status_level: o.status_level,
                risk_level: o.risk_level,
                command: ss(o.command.clone()),
                detail: ss(o.detail.clone()),
            })
            .collect()
    });
    let n = rows.len();
    ui.set_operation_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_operation_count_text(ss(format!("{} / {} · 最新在前", n, MAX_OPERATIONS)));
    let selected = ui.get_operation_selected();
    if selected >= 0 {
        if let Some(o) = find(selected) {
            ui.set_operation_detail(ss(detail_text(&o)));
        }
    }
}

pub fn find(id: i32) -> Option<Op> {
    LOG.with(|log| log.borrow().iter().find(|o| o.id == id).cloned())
}

/// 执行结束后落定状态并把执行输出/审计信息追加到详情，供回滚中心追溯。
pub fn finish(ui: &AppWindow, id: i32, status: &str, level: i32, note: &str) {
    LOG.with(|log| {
        if let Some(o) = log.borrow_mut().iter_mut().find(|o| o.id == id) {
            o.status = status.to_string();
            o.status_level = level;
            if !note.is_empty() {
                o.detail = format!("{}\n\n── 执行结果 ──\n{}", o.detail, note);
            }
        }
    });
    sync(ui);
    select(ui, id);
}

pub fn select(ui: &AppWindow, id: i32) {
    ui.set_operation_selected(id);
    if let Some(o) = find(id) {
        ui.set_operation_detail(ss(detail_text(&o)));
    }
}

/// 选中项的详情文本：包含命令、真实执行路径与回滚方式。
pub fn detail_text(o: &Op) -> String {
    let risk = match o.risk_level {
        0 => "低风险",
        1 => "需确认",
        _ => "高风险",
    };
    format!(
        "#{}  {}  [{}]\n{}\n状态：{}    风险：{}\n\n命令：\n{}\n\n说明：{}\n\n执行路径：\n  {}\n  Helper：{}\n  polkit：org.kylin.cleaner.policy；不带 --execute 为 DRY-RUN。\n  审计：/var/log/kylin-cleaner/audit.log\n  用户级：$HOME/.local/share/kylin-cleaner/audit.log\n\n回滚方式：\n  选中记录点「立即回滚」，或按 /var/backups/kylin-cleaner/<ts>/\n  的 manifest.tsv 与状态快照逆序恢复；用户目录文件可从 XDG 回收站还原。",
        o.id, o.time, o.module, o.title, o.status, risk, o.command, o.detail, EXEC_HINT, HELPER_PATH
    )
}

/// 调试用：批量填充演示记录，验证列表滚动与 50 条上限（仅由 KYLIN_CLEANER_FILL_OPS 触发）。
pub fn fill_demo(ui: &AppWindow, n: usize) {
    for i in 1..=n.min(80) {
        record(
            ui,
            "调试演示",
            &format!("演示操作 #{}（验证 50 条上限）", i),
            "执行成功",
            0,
            i as i32 % 3,
            "pkexec /usr/libexec/kylin-cleaner-helper drop-caches 1 --execute",
            "用于核验回滚中心列表渲染、滚动与最近 50 条裁剪；仅填充界面记录，未执行真实操作。",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(id: i32) -> Op {
        Op {
            id,
            time: "12:00:00".into(),
            module: "测试".into(),
            title: format!("操作 {}", id),
            status: "计划已生成".into(),
            status_level: 1,
            risk_level: 0,
            command: "".into(),
            detail: "".into(),
        }
    }

    #[test]
    fn 最多保留50个操作且最新在前() {
        let mut log = VecDeque::new();
        for i in 1..=60 {
            push_limited(&mut log, op(i));
        }
        assert_eq!(log.len(), MAX_OPERATIONS);
        assert_eq!(log.front().unwrap().id, 60);
        assert_eq!(log.back().unwrap().id, 11);
    }
}
