//! 真实执行器：点击功能按钮即执行，不再有「生成计划 → 单独执行」两阶段。
//!
//! 安全模型：
//!   - 受控操作固定经 `pkexec /usr/libexec/kylin-cleaner-helper <白名单动作> [参数] --execute`，
//!     由 polkit `org.kylin.cleaner.policy` 授权，Helper 内做保护名单校验、快照与审计；
//!   - 用户级可逆操作（XDG 启动项覆盖、用户目录文件移入回收站、只读诊断）无需 root，
//!     直接在 GUI 进程用 Rust 标准库完成，绝不经过 shell；
//!   - 所有执行在后台线程进行，UI 线程只负责 Loading 遮罩、Toast、状态条与回滚中心登记。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use slint::ComponentHandle;

use crate::{oplog, show_toast, spawn_refresh_silent, s, AppWindow};
use kylin_cleaner_core::{deb_doctor, env, policy};

/// 一条可执行操作的描述（同时用于回滚中心记录与界面反馈）。
pub struct ExecSpec {
    pub module: String,
    pub title: String,
    pub detail: String,
    pub risk_level: i32,
    /// 展示给用户看的命令文本（不是 shell 命令，不用于执行）
    pub command: String,
    pub kind: ExecKind,
}

pub enum ExecKind {
    /// 白名单 root Helper 动作，固定参数
    Helper { action: &'static str, args: Vec<String> },
    /// 用户级（普通用户）安全动作
    User(UserAction),
    /// 多个动作顺序执行（如批量清理缓存），结果汇总为一条操作记录
    Batch(Vec<BatchItem>),
}

pub enum BatchItem {
    Helper(&'static str, Vec<String>),
    User(UserAction),
}

pub enum UserAction {
    /// XDG 同名 .desktop + Hidden=true 可逆覆盖（禁用）/ 删除覆盖（启用）
    AutostartToggle { name: String, enable: bool },
    /// 用户目录文件/目录移入 freedesktop 回收站，可从回收站还原
    TrashPath { path: String },
    /// 只读评估：ELF DT_VERNEED 诊断 + apt-cache policy，绝不安装或替换 libc6
    ReadonlyDiagnose { path: String },
}

struct ExecOutcome {
    status: &'static str,
    level: i32, // 0 成功 / 2 失败或拦截
    message: String,
    note: String,
    diagnosis: Option<String>,
    refresh: bool,
}

fn ok(message: String, note: String) -> ExecOutcome {
    ExecOutcome { status: "执行成功", level: 0, message, note, diagnosis: None, refresh: true }
}

fn fail(message: String, note: String) -> ExecOutcome {
    ExecOutcome { status: "执行失败", level: 2, message, note, diagnosis: None, refresh: false }
}

fn stamp() -> String {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).to_string()
}

fn user_log(line: &str) {
    let p = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
        .join(".local/share/kylin-cleaner/audit.log");
    if let Some(parent) = p.parent() { let _ = fs::create_dir_all(parent); }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} gui {}", stamp(), line);
    }
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// 用户级可逆备份目录（XDG 数据目录），写覆盖文件前先留档。
fn user_backup_dir() -> PathBuf {
    let d = home().join(".local/share/kylin-cleaner/backups").join(stamp());
    let _ = fs::create_dir_all(&d);
    d
}

/// Helper 来源，决定调用方式、界面提示与回滚中心说明。
#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperSource {
    /// `KYLIN_CLEANER_HELPER` 指定的本地 Helper（受限开发验证模式，直接执行）
    DevLocal,
    /// 已安装到系统路径，经 pkexec 提权
    Installed,
    /// 与 GUI 同目录的构建产物（源码直接运行场景），经 pkexec 提权
    LocalBuilt,
}

/// 与 GUI 可执行文件同目录的构建产物 Helper。
fn local_built_helper() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join("kylin-cleaner-helper")))
        .filter(|p| p.is_file())
}

/// 解析可用的白名单 Helper，返回 (路径, 来源)：
/// 1) `KYLIN_CLEANER_HELPER` 指定的本地 Helper（直接执行，受限开发验证模式）；
/// 2) 已安装的 `/usr/libexec/kylin-cleaner-helper`；
/// 3) 与 GUI 同目录的构建产物。
///
/// 2/3 均经 `pkexec` 提权：未安装专属 polkit 策略时由 polkit 默认 exec 规则弹出
/// 管理员授权窗口，用户输入密码即可真实执行，不再要求先手工安装 Helper。
fn resolve_helper() -> Option<(PathBuf, HelperSource)> {
    if let Ok(p) = std::env::var("KYLIN_CLEANER_HELPER") {
        if !p.trim().is_empty() {
            return Some((PathBuf::from(p), HelperSource::DevLocal));
        }
    }
    let installed = PathBuf::from(oplog::HELPER_PATH);
    if installed.is_file() {
        return Some((installed, HelperSource::Installed));
    }
    local_built_helper().map(|p| (p, HelperSource::LocalBuilt))
}

struct HelperCall {
    cmd: Command,
    shown: String,
    source: HelperSource,
}

/// 构造受控动作调用：`pkexec <helper> <action> [args] --execute`。
/// Helper 完全缺失时直接给出可操作的中文指引，不再让 pkexec 抛英文 rc=127。
fn helper_call(action: &str, args: &[String]) -> Result<HelperCall, ExecOutcome> {
    let Some((path, source)) = resolve_helper() else {
        return Err(fail(
            "系统 Helper 未安装，受控操作无法执行".into(),
            format!(
                "未检测到 {}、同目录构建产物，也未设置 KYLIN_CLEANER_HELPER。\n\
                 处理：sudo dpkg -i dist/kylin-cleaner_0.1.0_arm64.deb\n\
                 或源码运行前以管理员执行：sudo bash scripts/install_helper.sh\n\
                 安装后 pkexec 会弹出 polkit 授权框，授权成功即真实执行。",
                oplog::HELPER_PATH
            ),
        ));
    };
    let via_pkexec = source != HelperSource::DevLocal;
    let mut cmd = if via_pkexec {
        let mut c = Command::new("pkexec");
        c.arg(&path);
        c
    } else {
        Command::new(&path)
    };
    cmd.arg(action);
    for a in args { cmd.arg(a); }
    cmd.arg("--execute");
    let shown = format!(
        "{}{} {} {} --execute",
        if via_pkexec { "pkexec " } else { "" },
        path.display(), action, args.join(" ")
    );
    Ok(HelperCall { cmd, shown, source })
}

/// 该操作是否会经 pkexec 弹出管理员授权窗口（用于 Loading 副文案）。
fn needs_pkexec(spec: &ExecSpec) -> bool {
    if resolve_helper().map(|(_, s)| s == HelperSource::DevLocal).unwrap_or(true) {
        return false;
    }
    match &spec.kind {
        ExecKind::Helper { .. } => true,
        ExecKind::Batch(items) => items.iter().any(|i| matches!(i, BatchItem::Helper(..))),
        ExecKind::User(_) => false,
    }
}

/// 授权窗口可能等待用户输密码，给受控执行加超时兜底，避免 Loading 无限挂起。
/// 返回 (输出, 是否超时)。
fn wait_output(mut cmd: Command) -> std::io::Result<(std::process::Output, bool)> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    const TIMEOUT: Duration = Duration::from_secs(180);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() { break; }
        if start.elapsed() >= TIMEOUT {
            let _ = child.kill();
            return Ok((child.wait_with_output()?, true));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok((child.wait_with_output()?, false))
}

/// 把 Helper 的非零退出翻译成具体原因，避免一律猜「polkit 取消 / 保护名单拦截」。
fn classify_helper_failure(
    action: &str, code: i32, stdout: &str, stderr: &str, note: String,
) -> ExecOutcome {
    let reason = if stderr.is_empty() { stdout } else { stderr };
    let short: String = reason.chars().take(60).collect();
    let (message, extra) = if reason.contains("Error accessing")
        || reason.contains("No such file")
        || code == 127
    {
        (
            "系统 Helper 未安装或不可执行".to_string(),
            "处理：sudo dpkg -i dist/kylin-cleaner_0.1.0_arm64.deb 或 sudo bash scripts/install_helper.sh".to_string(),
        )
    } else if reason.contains("Not authorized")
        || reason.contains("Authentication")
        || reason.contains("polkit")
        || reason.contains("认证")
    {
        (
            "polkit 授权被取消或失败，已取消执行".to_string(),
            "处理：在授权弹窗中输入管理员密码；或确认 org.kylin.cleaner.policy 已安装".to_string(),
        )
    } else if reason.contains("拒绝：") || reason.contains("DENY") || code == 4 || code == 5 {
        (
            format!("{} 被 Helper 拦截：{}", action, short),
            "处理：查看回滚中心详情中的拒绝原因（保护名单 / 需要管理员权限 / 参数校验）".to_string(),
        )
    } else {
        (
            format!("{} 未成功：{}", action, short),
            "处理：查看回滚中心详情中的退出码、输出与错误信息".to_string(),
        )
    };
    fail(message, format!("{}\n{}", note, extra))
}

/// 旧版系统 Helper（未含 trash-paths 批量动作）时自动降级为逐项 trash-path，
/// 结果仍汇总为一条操作记录；避免「动作不在白名单内」直接失败或白等授权超时。
fn legacy_batch_trash(paths: &[String], hint: &str) -> ExecOutcome {
    let mut successes = 0usize;
    let mut notes = vec![
        format!("系统 Helper 为旧版（无 trash-paths 批量动作），已自动降级为逐项执行（{} 项）", paths.len()),
        hint.to_string(),
    ];
    let mut first_failure: Option<String> = None;
    for (i, p) in paths.iter().enumerate() {
        let out = run_helper("trash-path", vec![p.clone()]);
        notes.push(format!("[{}/{}] {}：{}", i + 1, paths.len(), out.status, out.message));
        if out.level == 0 {
            successes += 1;
        } else if first_failure.is_none() {
            first_failure = Some(out.message.clone());
        }
        if !out.note.is_empty() { notes.push(out.note); }
    }
    let all_ok = successes == paths.len();
    ExecOutcome {
        status: if all_ok { "执行成功" } else { "部分失败" },
        level: if all_ok { 0 } else { 2 },
        message: if all_ok {
            format!("批量执行完成（降级逐项）：{} / {} 项成功", successes, paths.len())
        } else {
            format!("批量执行完成（降级逐项）：{} / {} 项成功 · {}", successes, paths.len(),
                first_failure.unwrap_or_else(|| "部分项目失败".into()))
        },
        note: notes.join("\n"),
        diagnosis: None,
        refresh: true,
    }
}

/// 系统 Helper 为旧版（无 terminate-process）时降级：以当前用户权限发送固定信号。
/// 仍做 PID 1 / 内核保护名单 / 自身校验；他人或 root 进程会失败并给出更新 Helper 的中文指引。
fn legacy_terminate(args: &[String], hint: &str) -> ExecOutcome {
    let pid = args.first().and_then(|x| x.parse::<i32>().ok()).unwrap_or(0);
    let mode = args.get(1).map(|x| x.as_str()).unwrap_or("term");
    let label = if mode == "kill" { "KILL" } else { "TERM" };
    let sig = if mode == "kill" { 9 } else { 15 };
    if pid <= 1 { return fail("PID 非法或为 PID 1，已拦截".into(), hint.into()); }
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    let name = comm.trim();
    if name.is_empty() { return fail("进程已不存在，无需结束".into(), hint.into()); }
    if policy::is_protected_parent(name) {
        return fail(format!("进程 {} 属于系统保护名单，禁止结束", name), hint.into());
    }
    if pid == std::process::id() as i32 { return fail("不能结束本程序自身".into(), hint.into()); }
    let note = format!(
        "系统 Helper 为旧版（无 terminate-process），已自动降级为当前用户权限发送信号\n{}\n信号：SIG{} · PID {} · {}",
        hint, label, pid, name);
    let ok = unsafe { libc::kill(pid, sig) } == 0;
    // 降级路径不经 root Helper，也须写用户级审计，保证终止操作可追溯
    user_log(&format!("EXEC terminate-process-legacy pid={} comm={} sig={} ok={}", pid, name, mode, ok));
    if ok {
        ExecOutcome {
            status: "执行成功", level: 0,
            message: format!("SIG{} → {} ({}) 已发送（用户级降级）", label, pid, name),
            note, diagnosis: None, refresh: true,
        }
    } else {
        fail(format!("无法结束 {} ({})：权限不足或进程已退出", name, pid),
            format!("{}\n处理：pkexec bash /绝对路径/scripts/install_helper.sh 更新白名单 Helper，或安装本工具 deb 包", note))
    }
}

fn run_helper(action: &'static str, args: Vec<String>) -> ExecOutcome {
    let call = match helper_call(action, &args) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let HelperCall { cmd, shown, source } = call;
    let source_note = match source {
        HelperSource::Installed => "Helper：系统已安装版本（/usr/libexec/kylin-cleaner-helper）",
        HelperSource::LocalBuilt => "Helper：同目录构建产物（未安装到系统路径），本次经 pkexec 授权执行；\n  如需固定安装：sudo bash scripts/install_helper.sh",
        HelperSource::DevLocal => "Helper：自定义本地 Helper（开发验证模式）",
    };
    match wait_output(cmd) {
        Err(e) => fail(
            format!("无法启动执行器：{}", e),
            format!("调用失败：{}\n命令：{}\n{}\n{}\n处理：确认 pkexec 可用，或执行 sudo bash scripts/install_helper.sh 安装白名单 Helper",
                e, shown, oplog::EXEC_HINT, source_note),
        ),
        Ok((o, timed_out)) => {
            let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            let note = format!("命令：{}\n{}\n退出码：{}\n输出：{}\n错误：{}\n审计：/var/log/kylin-cleaner/audit.log",
                shown, source_note, o.status.code().unwrap_or(-1),
                if stdout.is_empty() { "（无）" } else { &stdout },
                if stderr.is_empty() { "（无）" } else { &stderr });
            if timed_out {
                return fail(
                    "授权或执行超时，已自动取消".into(),
                    format!("{}\n处理：若弹出管理员授权窗口请输入密码；也可取消授权后重试。\n  如需固定安装 Helper：sudo bash scripts/install_helper.sh", note),
                );
            }
            // 旧版 Helper 不认识批量动作：rc=2 + 「不在白名单内」→ 自动降级，不让功能失效
            if action == "trash-paths" && !o.status.success() && stderr.contains("不在白名单内") {
                return legacy_batch_trash(&args, source_note);
            }
            // 旧版 Helper 不认识任务管理器的结束进程动作：降级为当前用户权限发信号
            if action == "terminate-process" && !o.status.success() && stderr.contains("不在白名单内") {
                return legacy_terminate(&args, source_note);
            }
            if o.status.success() {
                let msg = stdout.lines().last().unwrap_or("操作已执行").to_string();
                ok(format!("{} · {}", action, msg), note)
            } else {
                classify_helper_failure(action, o.status.code().unwrap_or(-1), &stdout, &stderr, note)
            }
        }
    }
}

fn autostart_toggle(name: &str, enable: bool) -> ExecOutcome {
    if !safe_name(name) {
        return fail("启动项名称非法，已拦截".into(), "名称必须仅含字母、数字、- _ . 且不含路径分隔符".into());
    }
    let file = home().join(".config/autostart").join(format!("{}.desktop", name));
    if enable {
        match fs::remove_file(&file) {
            Ok(()) => {
                user_log(&format!("EXEC autostart-enable name={}", name));
                ok(format!("启动项「{}」已恢复启用", name),
                    format!("已删除用户级覆盖文件：{}\n原系统 .desktop 未被修改，删除覆盖即恢复", file.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ok(format!("启动项「{}」本就处于启用状态", name),
                    "未发现用户级 Hidden=true 覆盖文件，无需变更".into())
            }
            Err(e) => fail(format!("恢复启用失败：{}", e), format!("删除覆盖文件失败：{}", e)),
        }
    } else {
        let _ = fs::create_dir_all(file.parent().unwrap_or_else(|| Path::new(".")));
        if file.exists() {
            let bak = user_backup_dir().join(format!("{}.desktop", name));
            let _ = fs::copy(&file, &bak);
        }
        let body = format!("[Desktop Entry]\nType=Application\nName={}\nHidden=true\n", name);
        match fs::write(&file, body) {
            Ok(()) => {
                user_log(&format!("EXEC autostart-disable name={}", name));
                ok(format!("启动项「{}」已可逆禁用", name),
                    format!("已写入用户级覆盖：{}\n系统更新不覆盖用户目录；删除该文件即恢复启用（也可在回滚中心按记录恢复）", file.display()))
            }
            Err(e) => fail(format!("禁用启动项失败：{}", e), format!("写入覆盖文件失败：{}", e)),
        }
    }
}

/// 用户目录文件/目录移入 freedesktop 回收站（可从回收站还原，不经过 shell）。
fn trash_path(raw: &str) -> ExecOutcome {
    let p = PathBuf::from(raw);
    if !p.is_absolute() || !p.exists() {
        return fail("路径不存在或不是绝对路径，已拦截".into(), raw.into());
    }
    if policy::is_protected_path(&p) {
        return fail("路径位于系统保护名单，已拦截".into(), format!("保护名单拒绝：{}", raw));
    }
    let h = home();
    let h_str = h.to_string_lossy();
    if !raw.starts_with(h_str.as_ref()) {
        return fail("仅用户目录内文件可移入回收站；系统路径需管理员 Helper".into(), raw.into());
    }
    let files = h.join(".local/share/Trash/files");
    let info = h.join(".local/share/Trash/info");
    // 关键防线：回收站容器（或其父目录）不能移入自身子目录，
    // 否则 fs::rename 失败后的跨设备兜底 copy_tree 会在源内创建目标并无限递归自复制。
    if p == files || files.starts_with(&p) || p.starts_with(&files) {
        return fail("回收站容器路径不可作为清理目标，已拦截".into(),
            format!("拒绝自复制风险：{}\n回收站容器：{}", raw, files.display()));
    }
    if fs::create_dir_all(&files).is_err() || fs::create_dir_all(&info).is_err() {
        return fail("无法创建回收站目录".into(), "XDG 回收站目录创建失败".into());
    }
    let base = p.file_name().unwrap_or_default().to_string_lossy().to_string();
    let (dest, info_file) = loop {
        let suffix = if fs::metadata(files.join(&base)).is_ok() { format!("-{}", stamp()) } else { String::new() };
        let n = format!("{}{}", base, suffix);
        let d = files.join(&n);
        if d.exists() { continue; }
        break (d.clone(), info.join(format!("{}.trashinfo", n)));
    };
    let moved = fs::rename(&p, &dest).is_ok();
    let mut keep_source = false;
    if !moved {
        // 跨设备：先复制、保留源观察，绝不静默删除；带深度/预算上限且跳过符号链接
        if let Err(e) = copy_tree(&p, &dest, 0, &mut 20_000) {
            return fail("复制到回收站失败，源数据未改动".into(), format!("{}：{}", raw, e));
        }
        keep_source = true;
    }
    let _ = fs::write(&info_file, format!("[Trash Info]\nPath={}\nDeletionDate={}\n",
        raw, stamp()));
    user_log(&format!("EXEC trash-path path={} moved={}", raw, moved));
    let msg = if keep_source {
        format!("已复制到回收站（跨设备保留源观察）：{}", base)
    } else {
        format!("已移入回收站（可还原）：{}", base)
    };
    ok(msg, format!("回收站位置：{}\n信息文件：{}\n{}", dest.display(), info_file.display(),
        if keep_source { "跨设备复制，源路径保留以便人工确认" } else { "原路径已移走，可从回收站还原" }))
}

/// 递归复制兜底：跳过符号链接（防环路）、限制深度与条目预算，避免源内目标造成指数级自复制。
fn copy_tree(src: &Path, dst: &Path, depth: usize, budget: &mut usize) -> std::io::Result<()> {
    let err = |m: &str| std::io::Error::other(m);
    if depth > 64 || *budget == 0 { return Err(err("复制深度或条目预算超限，已中止")); }
    *budget -= 1;
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() { return Ok(()); }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()), depth + 1, budget)?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() { fs::create_dir_all(parent)?; }
        fs::copy(src, dst).map(|_| ())
    }
}

/// 只读评估：ELF 的 DT_VERNEED 诊断 + apt-cache policy，绝不安装或替换系统 libc6。
fn readonly_diagnose(path: &str) -> ExecOutcome {
    let p = Path::new(path);
    let mut text = String::new();
    if p.is_file() && deb_doctor::is_elf(p) {
        let sys = env::detect().glibc;
        match deb_doctor::diagnose_elf(p, &sys) {
            Ok(d) => text.push_str(&format!("架构: {} | 系统 glibc: {}\n最高需求: {}\n所需版本: {}\n结论: {}\n",
                d.arch, d.system_glibc, d.max_required, d.required_glibc.join(", "), d.note)),
            Err(e) => text.push_str(&format!("ELF 诊断失败：{}\n", e)),
        }
    } else if p.is_file() && path.ends_with(".deb") {
        match deb_doctor::inspect_deb(p) {
            Ok(d) => text.push_str(&format!("deb 归档成员：{}\n", d.members.join(", "))),
            Err(e) => text.push_str(&format!("deb 解析失败：{}\n", e)),
        }
    } else {
        text.push_str(&format!("输入 {} 不是可诊断的 ELF / .deb 文件；可执行模拟依赖查询。\n", path));
    }
    let sim = Command::new("apt-get").args(["install", "-s", "libc6"]).output();
    match sim {
        Ok(o) => text.push_str(&format!("\napt-get install -s libc6（只读模拟，未安装）：\n{}",
            String::from_utf8_lossy(&o.stdout).chars().take(600).collect::<String>())),
        Err(e) => text.push_str(&format!("\n模拟依赖不可用：{}\n", e)),
    }
    text.push_str("\n修复路线：A 匹配源版本/降级 → B 私有 libc 隔离 → C 容器/AppImage → D 实验兜底。\n硬性红线：严禁升级或替换系统 libc6。");
    user_log("EXEC readonly-diagnose");
    ExecOutcome {
        status: "执行成功", level: 0,
        message: "修复方案评估已完成（只读，未改动系统）".into(),
        note: "执行 apt-get install -s 只读模拟与 ELF DT_VERNEED 诊断，结果已显示在诊断区".into(),
        diagnosis: Some(text), refresh: false,
    }
}

fn perform_item(kind: &BatchItem) -> ExecOutcome {
    match kind {
        BatchItem::Helper(action, args) => run_helper(action, args.clone()),
        BatchItem::User(u) => match u {
            UserAction::AutostartToggle { name, enable } => autostart_toggle(name, *enable),
            UserAction::TrashPath { path } => trash_path(path),
            UserAction::ReadonlyDiagnose { path } => readonly_diagnose(path),
        },
    }
}

/// 批量项的短标签，用于 Loading 进度文案。
fn item_label(item: &BatchItem) -> String {
    match item {
        BatchItem::Helper(action, args) => format!("{}（{} 项）", action, args.len()),
        BatchItem::User(UserAction::TrashPath { path }) => format!("移入回收站：{}", path),
        BatchItem::User(UserAction::AutostartToggle { name, .. }) => format!("启动项：{}", name),
        BatchItem::User(UserAction::ReadonlyDiagnose { .. }) => "只读诊断".into(),
    }
}

fn perform_batch(items: &[BatchItem], weak: &slint::Weak<AppWindow>) -> ExecOutcome {
    let mut successes = 0;
    let mut notes = Vec::new();
    let mut diagnosis = None;
    let mut first_failure: Option<String> = None;
    for (i, item) in items.iter().enumerate() {
        // 每项执行前刷新 Loading 文案：长批量操作不再像"卡住不动"
        let w = weak.clone();
        let progress = s(format!("[{}/{}] 正在执行：{}…", i + 1, items.len(), item_label(item)));
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = w.upgrade() { ui.set_busy_text(progress); }
        });
        let out = perform_item(item);
        notes.push(format!("[{}/{}] {}：{}", i + 1, items.len(), out.status, out.message));
        if out.level == 0 {
            successes += 1;
        } else if first_failure.is_none() {
            first_failure = Some(out.message.clone());
        }
        if !out.note.is_empty() { notes.push(out.note); }
        if out.diagnosis.is_some() { diagnosis = out.diagnosis; }
    }
    let all_ok = successes == items.len();
    // 失败时把首个失败项的中文原因带进 Toast，避免只显示「0 / 1 项成功」这种泛化结果。
    let message = if all_ok {
        format!("批量执行完成：{} / {} 项成功", successes, items.len())
    } else {
        format!("批量执行完成：{} / {} 项成功 · {}", successes, items.len(),
            first_failure.unwrap_or_else(|| "部分项目失败".into()))
    };
    ExecOutcome {
        status: if all_ok { "执行成功" } else { "部分失败" },
        level: if all_ok { 0 } else { 2 },
        message,
        note: notes.join("\n"),
        diagnosis,
        refresh: true,
    }
}

fn perform(spec: &ExecSpec, weak: &slint::Weak<AppWindow>) -> ExecOutcome {
    match &spec.kind {
        ExecKind::Helper { action, args } => run_helper(action, args.clone()),
        ExecKind::User(u) => match u {
            UserAction::AutostartToggle { name, enable } => autostart_toggle(name, *enable),
            UserAction::TrashPath { path } => trash_path(path),
            UserAction::ReadonlyDiagnose { path } => readonly_diagnose(path),
        },
        ExecKind::Batch(items) => {
            if items.is_empty() {
                return ok("当前没有需要执行的项目".into(), "扫描结果为空，未做任何变更".into());
            }
            perform_batch(items, weak)
        }
    }
}

/// 统一入口：登记「执行中」→ 醒目 Loading → 后台真实执行 → 回 UI 线程登记结果并反馈。
pub fn run(ui: &AppWindow, spec: ExecSpec) {
    let id = oplog::record(
        ui, &spec.module, &spec.title, "执行中", 1, spec.risk_level, &spec.command, &spec.detail,
    );
    let auth = needs_pkexec(&spec);
    ui.set_busy_text(s(format!("正在执行：{}…", spec.title)));
    ui.set_busy_hint(s(if auth {
        "若弹出管理员授权窗口，请输入密码后继续"
    } else {
        "正在处理，请勿重复点击"
    }));
    ui.set_busy(true);
    ui.set_status_message(s(if auth {
        format!("正在执行：{}（将弹出管理员授权窗口，请输入密码）", spec.title)
    } else {
        format!("正在执行：{}（受控操作经白名单 Helper）", spec.title)
    }));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let out = perform(&spec, &weak);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return; };
            ui.set_busy(false);
            oplog::finish(&ui, id, out.status, out.level, &out.note);
            if let Some(text) = out.diagnosis { ui.set_diagnosis_text(s(text)); }
            ui.set_status_message(s(&out.message));
            show_toast(&ui, out.message.clone(), out.level);
            if out.refresh { spawn_refresh_silent(ui.as_weak()); }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 系统 Helper 为旧版（无 trash-paths）时应自动降级为逐项 trash-path，功能不失效。
    #[test]
    fn 旧helper不支持批量动作时自动降级逐项() {
        let dir = std::env::temp_dir().join("kc_fake_helper");
        let _ = fs::create_dir_all(&dir);
        let script = dir.join("fake-helper.sh");
        let calls = dir.join("calls.log");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nif [ \"$1\" = \"trash-paths\" ]; then\n  echo \"拒绝：动作 'trash-paths' 不在白名单内\" >&2\n  exit 2\nfi\necho \"已执行（模拟）$1\"\n",
            calls.display()
        );
        fs::write(&script, body).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _ = fs::remove_file(&calls);
        std::env::set_var("KYLIN_CLEANER_HELPER", &script);
        let out = run_helper("trash-paths", vec!["/tmp/a".into(), "/tmp/b".into()]);
        std::env::remove_var("KYLIN_CLEANER_HELPER");
        assert!(out.message.contains("降级逐项"), "实际返回：{}", out.message);
        assert_eq!(out.level, 0);
        let log = fs::read_to_string(&calls).unwrap_or_default();
        assert_eq!(log.lines().filter(|l| *l == "trash-path").count(), 2,
            "应逐项调用两次 trash-path，实际调用记录：\n{}", log);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 旧版 Helper 无 terminate-process 时，降级为当前用户权限对自有进程发信号。
    #[test]
    fn 降级结束进程_用户态信号生效() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        let out = legacy_terminate(&[pid.to_string(), "term".into()], "（单测）");
        assert_eq!(out.level, 0, "实际返回：{} {}", out.status, out.message);
        assert!(out.message.contains("用户级降级"));
        let _ = child.kill();
        let _ = child.wait();
        assert!(fs::read_to_string(format!("/proc/{pid}/comm")).is_err(), "子进程应已退出");
    }

    #[test]
    fn 降级结束进程_拒绝pid1() {
        let out = legacy_terminate(&["1".into(), "term".into()], "（单测）");
        assert_ne!(out.level, 0);
        assert!(out.message.contains("PID 1"));
    }
}
