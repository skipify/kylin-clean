# KylinCleaner · 麒麟清理工具

面向银河麒麟 V10 SP1 / UOS 等国产 Linux 桌面的系统清理与维护工具，使用 Rust 实现，中文界面。

## 功能

- 内存释放（PageCache / dentry+inode / 全部缓存，分级执行）
- 僵尸进程：扫描 → 全选 / 全不选 / 逐个勾选 → 结束所选进程
- 大文件与缓存清理、启动项管理、系统服务启停、软件卸载、文件搬家与挂载
- deb / libc 版本不匹配体检
- 需填路径的入口均带内置目录选择器（不依赖 zenity/portal），可浏览目录、快捷跳转挂载点、点选文件
- 任务管理器分类（进程 / 性能 / 资源 / 连接）：概况带迷你曲线、每核心占用、FD 与分区排行、
  端口与连接反查；每 2 秒只读采样 `/proc` 与 `/sys`，结束进程经白名单 Helper 提权

## 组成

| 目录 | 说明 |
| --- | --- |
| `crates/core` | 只读扫描、任务管理器 `/proc`/`/sys` 采样、策略与保护名单 |
| `crates/cli` | 命令行体检工具 `kylin-cleaner-cli` |
| `crates/gui` | Slint 图形界面（中文、亮暗主题、单实例、托盘常驻） |
| `crates/helper` | 唯一 root 组件，白名单动作 + 快照回滚 + 审计日志 |
| `packaging`、`scripts` | deb 打包、polkit 策略、Helper 安装脚本 |

所有受控操作都通过 `pkexec /usr/libexec/kylin-cleaner-helper <白名单动作> --execute` 执行，
不带 `--execute` 为 DRY-RUN；操作记录保存在回滚中心（最近 50 条），审计日志位于
`/var/log/kylin-cleaner/audit.log`，快照位于 `/var/backups/kylin-cleaner/`。

## 构建

```bash
cargo build --release --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
bash scripts/build_deb.sh          # 产出 dist/kylin-cleaner_0.1.0_arm64.deb
```

安装 Helper（需要管理员授权）：

```bash
pkexec bash /绝对路径/scripts/install_helper.sh
```

详细设计与实测记录见 `KylinCleaner_规划.md`。
