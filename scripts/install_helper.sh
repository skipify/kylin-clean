#!/usr/bin/env bash
# 从源码直接运行 GUI 前，安装白名单 root Helper 与 polkit 策略（需要管理员权限）。
# 安装后受控操作（内存释放、服务开关、卸载、搬家等）经 pkexec 授权即可真实执行。
# 图形环境无终端 sudo 密码时可用（pkexec 会切换工作目录，必须写绝对路径）：
#   pkexec bash /绝对路径/clean/scripts/install_helper.sh
# 也可直接安装完整发行包：sudo dpkg -i dist/kylin-cleaner_0.1.0_arm64.deb
# 注：不安装也能用——GUI 会自动发现同目录构建产物 Helper，经 pkexec 授权执行受控操作。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HELPER="$ROOT/target/release/kylin-cleaner-helper"
POLICY="$ROOT/packaging/org.kylin.cleaner.policy"
DESKTOP="$ROOT/packaging/kylin-cleaner.desktop"
ICON="$ROOT/packaging/icons/kylin-cleaner.png"

if [ "$(id -u)" -ne 0 ]; then
    echo "请以管理员运行：sudo bash scripts/install_helper.sh" >&2
    exit 1
fi

for f in "$HELPER" "$POLICY" "$DESKTOP" "$ICON"; do
    if [ ! -f "$f" ]; then
        echo "缺少 $f；请先执行 cargo build --release --workspace" >&2
        exit 1
    fi
done

install -D -m 0755 "$HELPER" /usr/libexec/kylin-cleaner-helper
install -D -m 0644 "$POLICY" /usr/share/polkit-1/actions/org.kylin.cleaner.policy
install -D -m 0644 "$DESKTOP" /usr/share/applications/kylin-cleaner.desktop
install -D -m 0644 "$ICON" /usr/share/icons/hicolor/64x64/apps/kylin-cleaner.png
install -D -m 0644 "$ICON" /usr/share/pixmaps/kylin-cleaner.png
install -d -m 0755 /var/log/kylin-cleaner /var/backups/kylin-cleaner

echo "完成：/usr/libexec/kylin-cleaner-helper 与 org.kylin.cleaner.policy 已安装"
echo "现在重新运行 GUI，点击内存释放等按钮会弹出 polkit 授权框。"
