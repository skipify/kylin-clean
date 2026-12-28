//! 任务栏托盘入口（freedesktop / KDE StatusNotifierItem 规范）。
//!
//! UKUI 与 DDE 均提供 `org.kde.StatusNotifierWatcher`，因此走纯 Rust 的 `ksni` + D-Bus，
//! 不依赖 GTK / libappindicator 的 `-dev` 包，符合麒麟 V10 无 root 开发与 glibc 2.31 基线。
//! 图标用内置 ARGB32 像素数据，避免依赖桌面主题里可能缺失的图标名。

use ksni::{blocking::TrayMethods, menu::StandardItem, Icon, MenuItem, ToolTip, Tray};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

use crate::ipc::Command;

/// 本应用 SNI 的 Id，也是 UKUI 面板 hideApp/showApp 里使用的键。
pub const TRAY_ID: &str = "kylincleaner";

/// UKUI 面板会把首次出现的新 SNI 应用自动写进 `[statusnotifier] hideApp`（默认隐藏），
/// 导致托盘入口不可见。这里把本应用 Id 从 hideApp 移到 showApp；面板监听配置文件
/// 变化会立即重载托盘，图标随即出现。仅改这两行，且改前备份一次，不动其它桌面配置。
/// DDE / 其它桌面没有该文件时直接跳过。
pub fn ensure_tray_visible() {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".config"))
                .unwrap_or_default()
        });
    let path = base.join("ukui/panel.conf");
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    if !text.contains("[statusnotifier]") {
        return;
    }
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let (mut hide_idx, mut show_idx) = (None, None);
    for (i, l) in lines.iter().enumerate() {
        if l.starts_with("hideApp=") {
            hide_idx = Some(i);
        } else if l.starts_with("showApp=") {
            show_idx = Some(i);
        }
    }
    let (Some(hi), Some(si)) = (hide_idx, show_idx) else { return };
    let split = |l: &str| -> Vec<String> {
        l.split_once('=')
            .map(|(_, v)| v)
            .unwrap_or("")
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let mut hide = split(&lines[hi]);
    let mut show = split(&lines[si]);
    if show.iter().any(|x| x == TRAY_ID) || !hide.iter().any(|x| x == TRAY_ID) {
        return;
    }
    hide.retain(|x| x != TRAY_ID);
    show.push(TRAY_ID.to_string());
    lines[hi] = format!("hideApp={}", hide.join(", "));
    lines[si] = format!("showApp={}", show.join(", "));
    let backup = base.join("ukui/panel.conf.kylin-cleaner-bak");
    if !backup.exists() {
        let _ = std::fs::copy(&path, &backup);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    match std::fs::write(&path, out) {
        Ok(()) => println!("UKUI 托盘可见性已自愈：{} 已加入 showApp", TRAY_ID),
        Err(e) => eprintln!("UKUI 托盘配置写入失败（不影响主界面）：{}", e),
    }
}

pub struct CleanerTray {
    tx: Sender<Command>,
}

pub type TrayHandle = ksni::blocking::Handle<CleanerTray>;

/// 注册托盘服务（后台线程常驻）。返回值需由调用方持有到程序结束。
pub fn spawn(tx: Sender<Command>) -> Result<TrayHandle, String> {
    CleanerTray { tx }
        .spawn()
        .map_err(|e| format!("StatusNotifierWatcher 不可用：{:?}", e))
}

impl Tray for CleanerTray {
    fn id(&self) -> String {
        TRAY_ID.into()
    }

    fn title(&self) -> String {
        "KylinCleaner · 麒麟 / UOS 系统清理".into()
    }

    fn icon_name(&self) -> String {
        // 留空让桌面优先使用 IconPixmap；非空但主题中不存在的名字会被部分面板忽略。
        String::new()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![tray_icon(32), tray_icon(48)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: "kylin-cleaner".into(),
            icon_pixmap: vec![],
            title: "KylinCleaner".into(),
            description: "麒麟 / UOS 系统清理与优化 · 左键显示 / 隐藏主界面".into(),
        }
    }

    /// 左键点击托盘图标：切换主界面显示状态。
    fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        let _ = self.tx.send(Command::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "显示主界面".into(),
                icon_name: "window".into(),
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send(Command::Show);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "一键体检".into(),
                icon_name: "system-search".into(),
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send(Command::Scan);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "隐藏到托盘".into(),
                icon_name: "view-hidden".into(),
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send(Command::Hide);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "退出".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self, _| {
                    let _ = t.tx.send(Command::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// 绘制圆角蓝底 + 白色扫帚的 ARGB32 图标（网络字节序 A,R,G,B），
/// 与 deb 安装的 hicolor 扫帚图标同源（45° 斜置扫帚简化为逐像素几何判定）。
fn tray_icon(size: i32) -> Icon {
    let s = size as f32;
    let radius = s * 0.22;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    // 扫帚主轴方向：45°，沿 (-1, +1)（右上柄 → 左下刷毛）。
    // 把像素坐标旋转到扫帚局部坐标系：u = (x+y)/√2 沿主轴，v = (y-x)/√2 垂直主轴。
    let k = std::f32::consts::FRAC_1_SQRT_2;
    // 主轴区间（相对 s）：柄 0.22..0.52（宽 0.09），束口 0.52..0.60（宽 0.16），
    // 刷毛 0.60..0.88（扇形展开到 0.34 宽）
    for py in 0..size {
        for px in 0..size {
            let x = px as f32 + 0.5;
            let y = py as f32 + 0.5;
            let cx = x.clamp(radius, s - radius);
            let cy = y.clamp(radius, s - radius);
            let inside = (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius;
            if !inside {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let t = y / s;
            let u = (x + y) * k / s; // 沿主轴：0 右上角 → √2 左下角
            let v = (y - x) * k / s; // 垂直主轴偏移（带符号）
            let av = v.abs();
            // 刷毛分缕线（两条 45° 细缝，让小尺寸下也有扫帚感）
            let groove = (v - v.clamp(-0.05, 0.05)).abs() < 0.012 && u > 0.62 && u < 0.86;
            let broom = if (0.22..0.52).contains(&u) {
                av < 0.045 // 柄
            } else if (0.52..0.60).contains(&u) {
                av < 0.080 // 束口箍
            } else if (0.60..0.88).contains(&u) {
                let half = 0.080 + (u - 0.60) / 0.28 * 0.090; // 线性展开
                av < half && !groove
            } else {
                false
            };
            let (r, g, b, a) = if broom {
                // 柄暖木色 #E8A85C，刷毛浅色 #FFE9B8 → 底部 #F5B94E
                if u < 0.52 {
                    (232, 168, 92, 255)
                } else {
                    let t2 = ((u - 0.60) / 0.28).clamp(0.0, 1.0);
                    let rr = (255.0 + (245.0 - 255.0) * t2) as u8;
                    let gg = (233.0 + (185.0 - 233.0) * t2) as u8;
                    let bb = (184.0 + (78.0 - 184.0) * t2) as u8;
                    (rr, gg, bb, 255)
                }
            } else {
                // 底：#2563eb → #4f9cf9 纵向渐变
                let rr = (37.0 + (79.0 - 37.0) * t) as u8;
                let gg = (99.0 + (156.0 - 99.0) * t) as u8;
                let bb = (235.0 + (249.0 - 235.0) * t) as u8;
                (rr, gg, bb, 255)
            };
            data.extend_from_slice(&[a, r, g, b]);
        }
    }
    Icon { width: size, height: size, data }
}
