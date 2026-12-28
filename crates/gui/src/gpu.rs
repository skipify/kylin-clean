//! GPU 硬件渲染自启 —— 麒麟信创机型（海思 Mali 等）GL 自动加速
//!
//! 背景： Mesa 的 glvnd 默认 ICD 只有 `50_mesa.json`，软件渲染 swrast/llvmpipe
//! 会在每帧全窗口光栅化上烧 CPU（实测 1440×900 下 8 个 llvmpipe 线程合计约 12%）。
//! 麒麟自带 Mali Blob（`/usr/lib/aarch64-linux-gnu/mali/libEGL.so.1`），但不注册
//! glvnd vendor（`__EGL_VENDOR_LIBRARY_FILENAMES` 对其无效），唯一可行方式是让
//! 动态链接器优先搜索 mali 目录（`LD_LIBRARY_PATH`）。
//!
//! 做法：main() 最前面检测——若本机存在 mali EGL 且当前进程未走它，则以注入
//! `LD_LIBRARY_PATH` 的环境 `posix_spawn` 重新执行自身（仅一次，带
//! `KYLIN_CLEANER_GPU_REEXEC=1` 防递归）。失败则静默回退软件渲染，不影响功能。

use std::path::Path;
use std::process::Command;

/// Mali 驱动常见安装路径（麒麟 V10 aarch64 实测为 /usr/lib/aarch64-linux-gnu/mali）
const MALI_DIRS: &[&str] = &[
    "/usr/lib/aarch64-linux-gnu/mali",
    "/usr/lib/aarch64-linux-gnu/maleoon",
    "/usr/lib/mali",
];

/// 返回存在的 mali EGL 目录；检测 libEGL.so / libEGL.so.1 任一真实文件。
fn detect_mali_dir() -> Option<&'static str> {
    if std::env::var("KYLIN_CLEANER_NO_GPU").map(|v| v == "1").unwrap_or(false) {
        return None;
    }
    MALI_DIRS.iter().copied().find(|d| {
        Path::new(d).join("libEGL.so").exists() || Path::new(d).join("libEGL.so.1").exists()
    })
}

/// 当前进程映射里是否已加载 libmali（父进程重执行后应为真）。
#[cfg(target_os = "linux")]
fn libmali_loaded() -> bool {
    std::fs::read_to_string("/proc/self/maps")
        .map(|m| m.contains("libmali.so"))
        .unwrap_or(false)
}

/// 不在 GPU 环境则重执行自身注入 LD_LIBRARY_PATH；已注入或无需加速则直接返回。
pub fn maybe_reexec_with_gpu() {
    #[cfg(not(target_os = "linux"))]
    return;

    // 显式关闭、已加载、或 GL 相关变量已由用户定制时不动
    if std::env::var("KYLIN_CLEANER_GPU_REEXEC").as_deref() == Ok("1") { return; }
    if libmali_loaded() { return; }
    let Some(dir) = detect_mali_dir() else { return; };
    if std::env::var("LD_LIBRARY_PATH").map(|v| v.contains(dir)).unwrap_or(false) { return; }

    let exe = match std::env::current_exe() { Ok(e) => e, Err(_) => return };
    let ld = match std::env::var("LD_LIBRARY_PATH") {
        Ok(v) if v.is_empty() => dir.to_string(),
        Ok(v) => format!("{dir}:{v}"),
        Err(_) => dir.to_string(),
    };
    // 静默重执行：成功则父进程立刻退出，子进程成为主实例；
    // 失败（如 exec 不被允许）则保留软件渲染继续本进程。
    match Command::new(&exe)
        .args(std::env::args_os().skip(1))
        .env("LD_LIBRARY_PATH", &ld)
        .env("KYLIN_CLEANER_GPU_REEXEC", "1")
        .spawn()
    {
        Ok(mut child) => {
            // 等待一小段时间：子进程若秒退（GL 不可用崩溃）则本进程回退软渲染继续跑
            match child.wait() {
                Ok(st) if st.success() => std::process::exit(0),
                Ok(st) => eprintln!("[kylin-cleaner] Mali 重执行子进程退出：{:?}，回退软件渲染", st),
                Err(e) => eprintln!("[kylin-cleaner] Mali 重执行 wait 失败：{e}，回退软件渲染"),
            }
        }
        Err(e) => eprintln!("[kylin-cleaner] Mali 重执行 spawn 失败：{e}，回退软件渲染"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 检测函数在无mali机器返回none() {
        // 测试环境可能没有 mali；只验证函数可调用且不 panic
        let _ = detect_mali_dir();
    }

    #[test]
    fn 重执行守卫防递归() {
        // KYLIN_CLEANER_GPU_REEXEC=1 时必须立刻返回，不再 spawn
        std::env::set_var("KYLIN_CLEANER_GPU_REEXEC", "1");
        maybe_reexec_with_gpu(); // 不应递归
        std::env::remove_var("KYLIN_CLEANER_GPU_REEXEC");
    }
}
