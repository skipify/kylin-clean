//! 内置目录选择器 —— 不依赖 zenity / kdialog / xdg-desktop-portal（目标机型均未安装）。
//!
//! GUI 进程以当前用户权限只读遍历目录，Slint 侧渲染弹窗；只把选中的绝对路径回填到
//! 对应输入框，不做任何写入。所有状态保存在 UI 线程（thread_local），回调也都在 UI 线程触发。

use crate::{AppWindow, PickerRow};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::fs;
use std::path::Path;

/// 单次最多显示的条目数，避免 /usr 这类大目录让界面卡顿。
const MAX_ROWS: usize = 400;

#[derive(Default)]
struct State {
    /// 回填目标：migrate-source / migrate-target / diag-input
    target: String,
    /// 0 = 仅目录；1 = 目录 + 文件
    mode: i32,
    current: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&State) -> R) -> R {
    STATE.with(|s| f(&s.borrow()))
}

fn with_mut(f: impl FnOnce(&mut State)) {
    STATE.with(|s| f(&mut s.borrow_mut()));
}

fn s(x: impl Into<SharedString>) -> SharedString { x.into() }

fn fmt_size(n: u64) -> String {
    const KIB: f64 = 1024.0;
    let v = n as f64;
    if n < 1024 { format!("{} B", n) }
    else if n < 1024 * 1024 { format!("{:.1} KiB", v / KIB) }
    else if n < 1024 * 1024 * 1024 { format!("{:.1} MiB", v / KIB / KIB) }
    else { format!("{:.1} GiB", v / KIB / KIB / KIB) }
}

fn home_dir() -> String {
    std::env::var("HOME").ok()
        .filter(|h| Path::new(h).is_dir())
        .unwrap_or_else(|| "/".into())
}

/// 起始目录：优先沿用输入框里已有的路径（文件取其父目录），否则回落到主目录。
fn start_dir(existing: &str) -> String {
    if !existing.is_empty() {
        let p = Path::new(existing);
        let d = if p.is_dir() {
            Some(existing.to_string())
        } else {
            p.parent().map(|x| x.to_string_lossy().to_string())
        };
        if let Some(d) = d.filter(|d| Path::new(d).is_dir()) { return d; }
    }
    home_dir()
}

fn existing_value(ui: &AppWindow, target: &str) -> String {
    match target {
        "migrate-source" => ui.get_migrate_source().to_string(),
        "migrate-target" => ui.get_migrate_target().to_string(),
        "diag-input" => ui.get_diag_input().to_string(),
        _ => String::new(),
    }
}

/// 快捷入口：主目录、根、常见挂载根，以及体检扫到的挂载点（去重，最多 8 个）。
fn quick_paths(ui: &AppWindow) -> Vec<PickerRow> {
    let mut v: Vec<(String, String)> = Vec::new();
    let home = home_dir();
    v.push(("主目录".into(), home));
    v.push(("根目录".into(), "/".into()));
    for d in ["/media", "/mnt", "/data"] {
        if Path::new(d).is_dir() && !v.iter().any(|(_, p)| p == d) {
            v.push((d.into(), d.into()));
        }
    }
    let mounts = ui.get_mount_rows();
    for i in 0..mounts.row_count() {
        if v.len() >= 8 { break; }
        if let Some(m) = mounts.row_data(i) {
            let mp = m.mountpoint.to_string();
            if !mp.is_empty() && mp != "/" && Path::new(&mp).is_dir()
                && !v.iter().any(|(_, p)| *p == mp)
            {
                v.push((mp.clone(), mp));
            }
        }
    }
    v.into_iter().map(|(name, path)| PickerRow {
        name: s(name), path: s(path), is_dir: true, size: s(""),
    }).collect()
}

/// 只读列目录：目录在前、按名称排序，超上限截断；不读取文件内容。
fn list_rows(dir: &str, mode: i32) -> (Vec<PickerRow>, String) {
    let mut rows: Vec<PickerRow> = Vec::new();
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => return (rows, format!("无法读取该目录：{}", e)),
    };
    for e in rd.flatten() {
        let path = e.path();
        // is_dir() 跟随符号链接，便于进入 /bin → /usr/bin 这类常见链接
        let is_dir = path.is_dir();
        if !is_dir && mode == 0 { continue; }
        let size = if is_dir {
            "目录".to_string()
        } else {
            fmt_size(e.metadata().map(|m| m.len()).unwrap_or(0))
        };
        rows.push(PickerRow {
            name: s(e.file_name().to_string_lossy().to_string()),
            path: s(path.to_string_lossy().to_string()),
            is_dir,
            size: s(size),
        });
    }
    rows.sort_by(|a, b| b.is_dir.cmp(&a.is_dir)
        .then_with(|| a.name.to_string().to_lowercase().cmp(&b.name.to_string().to_lowercase())));
    let truncated = rows.len() > MAX_ROWS;
    rows.truncate(MAX_ROWS);
    let hint = format!("{} 项{}", rows.len(), if truncated { "（仅显示前 400 项）" } else { "" });
    (rows, hint)
}

fn refresh(ui: &AppWindow) {
    let (current, mode) = with(|st| (st.current.clone(), st.mode));
    let (rows, hint) = list_rows(&current, mode);
    ui.set_picker_current(s(current));
    ui.set_picker_hint(s(hint));
    ui.set_picker_rows(ModelRc::new(VecModel::from(rows)));
}

pub fn open(ui: &AppWindow, target: &str) {
    let existing = existing_value(ui, target);
    let (mode, title) = match target {
        "migrate-target" => (0, "选择目标盘或挂载目录"),
        "diag-input" => (1, "选择 ELF 或 .deb 文件"),
        _ => (1, "选择要搬家的文件或目录"),
    };
    with_mut(|st| {
        st.target = target.to_string();
        st.mode = mode;
        st.current = start_dir(&existing);
    });
    ui.set_picker_title(s(title));
    ui.set_picker_allow_file(mode == 1);
    ui.set_picker_quick(ModelRc::new(VecModel::from(quick_paths(ui))));
    refresh(ui);
    ui.set_picker_open(true);
}

pub fn close(ui: &AppWindow) {
    ui.set_picker_open(false);
}

/// 跳转到指定路径；文件则跳到其父目录；不存在时仅给出提示，不改变当前目录。
pub fn go(ui: &AppWindow, raw: &str) {
    let p = raw.trim();
    if p.is_empty() { return; }
    let path = Path::new(p);
    let dir = if path.is_dir() {
        Some(p.to_string())
    } else if path.is_file() {
        path.parent().map(|x| x.to_string_lossy().to_string())
    } else {
        None
    };
    match dir {
        Some(d) => {
            with_mut(|st| st.current = d);
            refresh(ui);
        }
        None => ui.set_picker_hint(s(format!("路径不存在：{}", p))),
    }
}

pub fn up(ui: &AppWindow) {
    let parent = with(|st| Path::new(&st.current).parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "/".into()));
    with_mut(|st| st.current = parent);
    refresh(ui);
}

/// 点击一行：目录则进入，文件则直接选中回填。
pub fn enter(ui: &AppWindow, idx: i32) {
    if idx < 0 { return; }
    let rows = ui.get_picker_rows();
    let Some(r) = rows.row_data(idx as usize) else { return; };
    if r.is_dir { go(ui, r.path.as_ref()); } else { commit(ui, r.path.as_ref()); }
}

pub fn choose_current(ui: &AppWindow) {
    let current = with(|st| st.current.clone());
    commit(ui, &current);
}

fn commit(ui: &AppWindow, path: &str) {
    let target = with(|st| st.target.clone());
    match target.as_str() {
        "migrate-source" => ui.set_migrate_source(s(path)),
        "migrate-target" => ui.set_migrate_target(s(path)),
        "diag-input" => ui.set_diag_input(s(path)),
        _ => return,
    }
    close(ui);
    ui.set_status_message(s(format!("已选择路径：{}", path)));
    crate::show_toast(ui, format!("已选择：{}", path), 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_name(r: &PickerRow) -> String { r.name.to_string() }

    #[test]
    fn 列目录_目录在前且按名称排序() {
        let d = std::env::temp_dir().join("kc_picker_list");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("z_dir")).unwrap();
        fs::create_dir_all(d.join("a_dir")).unwrap();
        fs::write(d.join("b.txt"), b"hello").unwrap();
        let path = d.to_string_lossy().to_string();
        let (rows, hint) = list_rows(&path, 1);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].is_dir && rows[1].is_dir, "目录应排在前面");
        assert_eq!(row_name(&rows[0]), "a_dir");
        assert_eq!(row_name(&rows[1]), "z_dir");
        assert_eq!(row_name(&rows[2]), "b.txt");
        assert_eq!(rows[2].size.to_string(), "5 B");
        assert!(hint.contains("3 项"));
        let (dirs, _) = list_rows(&path, 0);
        assert_eq!(dirs.len(), 2, "仅目录模式应过滤文件");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn 起始目录_已存在目录直接用_文件取父目录() {
        let d = std::env::temp_dir().join("kc_picker_start");
        fs::create_dir_all(&d).unwrap();
        let f = d.join("a.txt");
        fs::write(&f, b"x").unwrap();
        assert_eq!(start_dir(d.to_str().unwrap()), d.to_string_lossy());
        assert_eq!(start_dir(f.to_str().unwrap()), d.to_string_lossy());
        assert_eq!(start_dir("/不存在的目录/xyz"), home_dir());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn 无法读取的目录给出中文提示而非崩溃() {
        let (rows, hint) = list_rows("/proc/肯定不存在的目录", 0);
        assert!(rows.is_empty());
        assert!(hint.starts_with("无法读取该目录"));
    }
}
