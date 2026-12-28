#!/usr/bin/env bash
# 构建 KylinCleaner .deb（本机麒麟 V10 SP1 验证用；正式跨版本发布应在 glibc 2.28 容器构建）
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="$(dpkg --print-architecture)"
VER="0.1.0"
# 门禁基线：默认取当前构建机 glibc；正式跨版本发布需在 glibc 2.28 容器内构建并传入 2.28
BASELINE="${1:-$(ldd --version | awk 'NR==1{print $NF}')}"
OUT="$ROOT/dist"
STAGE="$ROOT/dist/kylin-cleaner_${VER}_${ARCH}"

cd "$ROOT"
echo "[1/5] 编译 release 产物..."
cargo build --release

echo "[2/5] ELF GLIBC 符号门禁（基线 ${BASELINE}）..."
bash "$ROOT/packaging/audit_glibc.sh" "$ROOT/target/release/kylin-cleaner" "$BASELINE"
bash "$ROOT/packaging/audit_glibc.sh" "$ROOT/target/release/kylin-cleaner-cli" "$BASELINE"
bash "$ROOT/packaging/audit_glibc.sh" "$ROOT/target/release/kylin-cleaner-helper" "$BASELINE"

echo "[3/5] 组装 deb 目录 ($ARCH)..."
rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/libexec" \
         "$STAGE/usr/share/applications" "$STAGE/usr/share/polkit-1/actions" \
         "$STAGE/usr/share/icons/hicolor/64x64/apps" \
         "$STAGE/usr/share/icons/hicolor/128x128/apps" \
         "$STAGE/usr/share/icons/hicolor/256x256/apps" \
         "$STAGE/usr/share/icons/hicolor/512x512/apps" \
         "$STAGE/usr/share/pixmaps" \
         "$STAGE/usr/share/doc/kylin-cleaner"

sed "s/^Architecture: .*/Architecture: $ARCH/" "$ROOT/packaging/DEBIAN/control" > "$STAGE/DEBIAN/control"
install -m 0755 "$ROOT/target/release/kylin-cleaner" "$STAGE/usr/bin/kylin-cleaner"
install -m 0755 "$ROOT/target/release/kylin-cleaner-cli" "$STAGE/usr/bin/kylin-cleaner-cli"
install -m 0755 "$ROOT/target/release/kylin-cleaner-helper" "$STAGE/usr/libexec/kylin-cleaner-helper"
install -m 0644 "$ROOT/packaging/kylin-cleaner.desktop" "$STAGE/usr/share/applications/kylin-cleaner.desktop"
for s in 64 128 256 512; do
  install -m 0644 "$ROOT/packaging/icons/kylin-cleaner-$s.png" \
    "$STAGE/usr/share/icons/hicolor/${s}x${s}/apps/kylin-cleaner.png"
done
install -m 0644 "$ROOT/packaging/icons/kylin-cleaner-64.png" "$STAGE/usr/share/pixmaps/kylin-cleaner.png"
install -m 0644 "$ROOT/packaging/org.kylin.cleaner.policy" "$STAGE/usr/share/polkit-1/actions/org.kylin.cleaner.policy"
cat > "$STAGE/usr/share/doc/kylin-cleaner/README" <<'EOF'
KylinCleaner 0.1.0
面向银河麒麟 V10 / UOS 的可视化系统清理与优化工具（界面仅简体中文）。
运行：kylin-cleaner（图形界面）或 kylin-cleaner-cli report（命令行体检）。
主题：点右上角「☾ 暗色 / ☀ 亮色」切换；或 KYLIN_CLEANER_DARK=1 kylin-cleaner 以暗色启动。
执行方式：所有功能按钮点击即直接执行，没有「生成计划 → 单独执行」两阶段。
    受控操作经 pkexec 白名单 Helper 与 polkit 授权；用户级可逆操作（XDG 启动项
    覆盖、用户目录文件移入回收站、只读修复评估）直接在当前用户态完成。
    执行期间显示醒目 Loading，结果以 Toast、状态条和回滚中心记录反馈。
回滚中心：底部状态条的「回滚中心」按钮进入（全 UI 唯一入口），
    展示最近最多 50 个操作（最新在前，超过自动丢弃最旧）；选中一条可查看命令、
    退出码与 Helper 输出，点「立即回滚」按快照恢复。侧边栏「审计日志」页只读
    查看审计日志末 30 行。
执行链：pkexec /usr/libexec/kylin-cleaner-helper <白名单动作> [参数] --execute
    polkit 由 org.kylin.cleaner.policy 授权；不带 --execute 为 DRY-RUN。
    Helper 白名单动作：drop-caches / systemd-start|stop|enable|disable /
    trash-path / trash-paths（一次授权批量清理系统缓存目录） / apt-remove /
    migrate / sigchld / terminate-process <pid> term|kill（结束进程，固定信号） /
    restore-snapshot。终止进程不可自动回滚，只登记审计与回滚中心。
    执行结果写入 /var/log/kylin-cleaner/audit.log（用户级审计在
    $HOME/.local/share/kylin-cleaner/audit.log），快照与 manifest 在
    /var/backups/kylin-cleaner/<ts>/。
目录选择：需要填路径的入口（deb/libc 诊断、文件搬家源路径与目标挂载）均带「浏览…」按钮，
    打开内置目录选择器：上级、主目录/根目录/挂载点快捷入口、点击文件夹进入、
    点击文件即选中、也可直接输入路径回车跳转。仅只读浏览目录，不做任何修改；
    本机无 zenity/kdialog/portal，故不依赖外部对话框，亮暗主题均适配。
任务管理器：侧边栏「任务管理器」分组含进程 / 性能 / 资源 / 连接 4 页，
    共用 CPU/内存/磁盘/网络概况带与最近 60 次采样迷你曲线，每 2 秒只读采样。
    进程页可搜索、排序、选中详情、结束所选或强制结束；性能页显示每核心占用、
    频率/温度、内存构成与磁盘网络速率；资源页显示 FD/线程/连接总数、FD 排行与
    分区容量；连接页按端口筛选并反查所属进程。参考 Argus 的信息架构（AGPL-3.0，
    仅借鉴交互与视觉范式，不复用代码/素材），指标全部按 Linux /proc 与 /sys 口径。
僵尸进程交互：①「重新扫描」→ ② 勾选（全选 / 全不选 / 逐行复选框）→ ③「结束所选进程」。
    结束所选会按父进程去重批量发送 SIGCHLD 促其 waitpid() 回收僵尸；
    僵尸本身无法直接 kill，PID 1 与 KYSEC 保护进程自动置灰不可选。
安全红线：Helper 只接受白名单动作与固定参数，绝不执行任意 shell 命令；服务单元、
    软件包、路径与父进程均有保护名单前置校验；严禁升级或替换系统 libc6；
    文件清理先备份/移入回收站观察，跨设备搬家保留源，可一键回滚。
调试：KYLIN_CLEANER_PAGE=<页面id> 可直达指定模块（如 memory / files / migrate / logs）；
    KYLIN_CLEANER_ROLLBACK=1 打开回滚中心、KYLIN_CLEANER_FILL_OPS=N 填充演示记录、
    KYLIN_CLEANER_EXEC=1 触发一次安全只读执行、=memory 触发内存释放、
    =zombie 触发「全选 → 结束所选进程」批量链、=cache 触发缓存清理批量链、
    KYLIN_CLEANER_PICKER=<目标> 直接打开目录选择器、
    KYLIN_CLEANER_PICKER_TEST=<目录> 核验「打开 → 跳转 → 选择当前目录」回填链、
    KYLIN_CLEANER_TM_SEQ=<秒> 单实例轮播任务管理器 4 页、
    KYLIN_CLEANER_TM_TERMINATE=<pid> 核验结束进程链（旧 Helper 自动降级），
    均仅用于自动化截图核验与性能基准。
从源码运行：未安装本 deb 时，GUI 会自动发现与自身同目录的构建产物
    kylin-cleaner-helper，并经 pkexec 提权：点击内存释放等受控操作后弹出
    管理员授权窗口，输入密码即真实执行，无需事先手工安装 Helper。
    Loading 会提示「若弹出管理员授权窗口，请输入密码后继续」，180 秒无响应自动取消。
    如需固定安装到 /usr/libexec（走专属 polkit 策略、授权可缓存），执行
    sudo bash scripts/install_helper.sh，或在图形环境执行
    pkexec bash /绝对路径/clean/scripts/install_helper.sh（pkexec 会切换工作目录，
    必须用绝对路径）；也可直接 sudo dpkg -i dist/kylin-cleaner_0.1.0_arm64.deb。
单实例：默认只允许一个实例；再次启动会唤起已有窗口后退出。
托盘常驻：任务栏托盘提供「显示主界面 / 一键体检 / 隐藏到托盘 / 退出」菜单，
    左键点击图标切换窗口显隐；点窗口关闭按钮即自动最小化到托盘常驻，
    界面右上角不再提供单独的「托盘」按钮；只有托盘菜单「退出」才真正结束进程。
    UKUI Wayland 会话下托盘/再次点击图标会重建窗口（约数秒），属正常现象。
    托盘走 StatusNotifierItem(D-Bus)，
    UKUI/DDE 均支持；UKUI 会在首次启动时自动把本应用加入托盘显示列表。
    自动化调试可用 KYLIN_CLEANER_ALLOW_MULTI=1 临时绕开单实例与托盘。
EOF

echo "[4/5] 打包 .deb..."
dpkg-deb --build "$STAGE" "$OUT/kylin-cleaner_${VER}_${ARCH}.deb"

echo "[5/5] 校验包内容..."
dpkg-deb -c "$OUT/kylin-cleaner_${VER}_${ARCH}.deb"
echo "完成: $OUT/kylin-cleaner_${VER}_${ARCH}.deb"
