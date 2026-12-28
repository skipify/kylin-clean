# 国产操作系统（麒麟 V10 / UOS）系统清理与修复工具规划

> 暂定名：**KylinCleaner**（可复用为 UOS / deepin / openKylin 版本）
> 技术路线：**Rust + Slint 声明式原生 GUI（GTK3 兼容兜底）+ 最小化 pkexec 提权 Helper + CLI**
> 设计核心：**友好的可视化交互界面（一键体检 + 风险分级可视化 + 全程可逆），详见 §5**
> 交付形态：**`.deb`（主推，完整提权管理）+ `.AppImage`（免安装绿色分发），详见 §7**
> 文档日期：2026-12-27

---

## 1. 背景、目标与范围

### 1.1 目标用户与场景
面向银河麒麟桌面/服务器 V10（SP1/SP2/SP3 及更新版本）、统信 UOS / deepin 的桌面运维人员与普通办公用户，解决八类高频痛点：

| 功能 | 用户原始诉求 | 技术本质 | 可行性判断 |
|---|---|---|---|
| 内存释放 | 释放内存 | 清理 PageCache / dentry / inode，可选 zram 压缩交换 | 可行，但需纠正"清缓存=提速"认知 |
| 僵尸进程处理 | 杀死僵尸进程 | **僵尸进程无法被直接 kill**，只能促使父进程 `waitpid()` 或谨慎终止父进程 | 需重新定义交互，见 §6.2 |
| 清理大文件 | 找出并清理大文件 | 文件系统遍历 + 大小/时间/类型筛选 + 风险分级 + 回收站 | 完全可行，可复用成熟库 |
| 清理不常用软件 | 卸载闲置软件 | dpkg/apt 元数据 + 使用痕迹 + 依赖影响评估 + 卸载计划 | 可行，需注意系统元包保护 |
| 安装 deb 包 / libc 修复 | 修复 glibc 版本不匹配 | ELF 符号版本诊断 + 匹配源版本/降级/隔离运行/私有 libc | 可行，但**严禁替换系统 libc6** |
| 启动项清理与设置 | 禁用冗余自启、加速开机 | XDG autostart + systemd 服务/定时器 + rc.local + crontab 统一纳管；开机耗时分析 | 可行，优先"可逆禁用"而非删除，见 §6.6 |
| **系统服务管理** | 单独关闭/开启系统服务 | systemd D-Bus 运行态（start/stop/restart）+ 自启态（enable/disable）+ 依赖与日志 | 可行，须与"启动项"分离且严格保护名单，见 §6.7 |
| **文件/目录搬家** | 把文件、目录搬到其他硬盘/挂载 | 跨文件系统复制+校验+删源、挂载点发现、路径连续性（symlink/bind mount）、回滚 | 可行，核心红线是"先复制、后校验、再删源"，见 §6.8 |

### 1.2 设计原则（贯穿全文）
1. **先评估、再预览、后执行**：任何清理/卸载/安装动作都先生成可读计划（含精确路径、命令、预计释放空间、风险等级），用户确认后才动手。
2. **默认不静默删数据**：普通文件进入 freedesktop 回收站；系统级操作先备份到 `/var/backups/kylin-cleaner/<timestamp>/`，提供一键回滚。
3. **权限最小化**：GUI 主进程始终以普通用户运行；仅在执行受控操作时通过 `pkexec` 调用一个极简 root Helper，Helper 只接受白名单操作与强校验参数。
4. **不挑战系统安全基线**：绝不擅自关闭 KYSEC/SELinux，检测到安全模块拦截时给出明确提示与合规处置建议。
5. **核心库与 UI 解耦**：同一 Rust core 同时服务 GUI 与 CLI，服务器版无图形环境也能用。
6. **启动项禁用可逆且优先于删除**：XDG `.desktop` 用用户级 `Hidden=true` 覆盖、systemd 用 `disable` 而非删 unit 文件，任何启停变更前保存状态快照，支持一键恢复。
7. **"立即停止"与"禁止自启"严格分离**：系统服务的运行态（`stop/start`）与开机自启态（`disable/enable`）是两个独立维度，UI 分别呈现、分别确认，避免"关掉服务却下次开机又起来"或"只想临时停却 permanently 禁用"的误解。
8. **搬家不丢数据**：跨设备迁移一律"先复制 → 完整性校验 → 观察期 → 再删源"，源默认保留并生成 manifest 映射表，任何一步失败都不得删除源；禁止就地边搬边删。
9. **UI 是设计核心**：所有能力以友好、可视化、可撤销的图形交互交付，首页即体检、风险三级可视化、**点击即执行**（不再有「生成计划 → 单独执行」两阶段）；命令行仅为同源 core 的附加入口，界面原型先行并由用户评审（详见 §5）。

---

## 2. 目标环境实测基线

### 2.1 当前开发机实测（银河麒麟桌面 V10 SP1）
```
NAME="Kylin" / VERSION="银河麒麟桌面操作系统V10 (SP1)" / ID_LIKE=debian
Kernel: 4.19.71-46-kr990  aarch64
glibc:  Ubuntu GLIBC 2.31-0kylin9.1k21.6 (2.31)
rustc:  1.100.1 / cargo 1.100.1
已装图形库: libgtk-3-0 3.24.23-1kylin2k16.20
            libwebkit2gtk-4.0-37 2.38.6-0kylin0.20.04.1k0.2
            libsoup2.4-1 2.70.0-1 / libappindicator3-1
权限工具: pkexec 可用，当前用户在 sudo 组
启动项实测: /etc/xdg/autostart/ 系统级 .desktop 数十项（kylin-*、ksc-*、com.huawei.pcmanager 等）
            ~/.config/autostart/ 用户级 2 项
            systemctl list-unit-files --state=enabled 共 129 项
            /etc/rc.local 默认不存在，但 /lib/systemd/system/rc-local.service 存在
            无用户级 crontab
            systemd-analyze blame 首屏耗时：systemd-random-seed 9.1s、biometric-authentication 6.6s、
            docker 4.5s、apt-daily-upgrade 3.9s、110x.service 3.7s、ksc-defender-init 2.4s
系统服务实测: systemctl list-units --type=service --all 共 190 个加载单元；
            list-unit-files --state=enabled 共 96 个 unit 文件；running 状态 64 个服务
            典型用户可管理项：bluetooth、cups、avahi-daemon、certmonger、atd、cron、docker/containerd
            授权策略：/usr/share/polkit-1/actions/org.freedesktop.systemd1.policy 存在
磁盘与挂载实测（lsblk / findmnt / fstab）:
            /dev/sdd3 → /          ext4  107G（已用 32.1G，可用 69.4G）  系统盘
            /dev/sdd5 → /data      ext4  305G（已用 15G，可用 274.5G）   数据盘
                       /home、/root 均为 /dev/sdd5 的 bind mount（现成的"目录搬家"实例）
            /dev/sdd4 → /backup    ext4  52.8G，LABEL=KYLIN-BACKUP，fstab 标记 noauto（未挂载）
            /dev/sdd2 → /boot，/dev/sdd1 → /boot/efi（vfat）；zram0 2G [SWAP]
            预装工具：rsync 3.1.3-8kylin1k4.2、udisksctl(udisks2 2.8.4)、lsof 4.93.2
```

### 2.2 官方版本参数对照（选型依据）

| 系统 | 内核 | glibc | 桌面环境 | 架构 | 来源 |
|---|---|---|---|---|---|
| 银河麒麟桌面 V10 SP1 | 4.19.x | 2.31 | UKUI 2.0 (GTK3) | x86_64 / aarch64 / loongarch64 | 本机实测 |
| 银河麒麟服务器 V10 SP3 2303 | 4.19.90 | 2.28-88 | UKUI 2.0 | x86_64 / aarch64 | 麒麟官方发布说明 |
| 银河麒麟服务器 V10 SP3 2403 | 4.19.90 | 2.28-98 | UKUI 2.0 | x86_64 / aarch64 / loongarch64 | 麒麟官方发布说明 |
| UOS 20 Server / deepin V20 | 4.19.x | 2.28 ~ 2.31 | DDE (Qt5/Qt6) | x86_64 / aarch64 / loongarch64 | 公开适配资料 |

**由此得出三条硬约束：**
1. **构建基线必须锁在 glibc ≤ 2.28**（Ubuntu 18.04 / 麒麟 V10 服务器版容器），否则在桌面 V10 SP1 (2.31) 与服务器 V10 (2.28) 上会出现 `GLIBC_2.3x not found`。CI 用 `objdump -T` 审计所有 ELF，要求最高 GLIBC 符号版本 ≤ 2.28。
2. **麒麟 V10 只有 `libwebkit2gtk-4.0-37`（WebKitGTK 2.38 + libsoup2.4），没有 `libwebkit2gtk-4.1`。**
3. **KYSEC 安全机制**（执行管控 `exctl`、进程防杀 `ppro`、文件保护 `fpro`、联网管控 `netctl`）会影响外来二进制执行与 kill 行为；工具启动时应通过 `getstatus` 只读检测并在 UI 中提示，不自动修改策略。

---

## 3. GitHub 开源项目调研

### 3.1 直接可参考项目

| 项目 | 技术栈 / 协议 | 参考价值与可复用点 | 地址 |
|---|---|---|---|
| **qarmin/czkawka**（新一代前端 Krokiet） | Rust + Slint（旧版 GTK4），MIT（核心）/ GPL-3.0（Krokiet） | 大文件、重复文件、临时文件、空目录、磁盘占用 treemap；**`czkawka_core` 是可直接依赖的 Rust crate**；已在麒麟 V10 软件商店上架，国产系统兼容性有实证 | https://github.com/qarmin/czkawka |
| **zqhaohao/kylin-perf-optimizer** | Bash，MIT | **最贴合本项目的国产系统实证**：针对麒麟 V10 SP1/SP2/SP3 的 zram、journal 限流、sysctl 调优、SSD TRIM、景嘉微显卡驱动死循环修复；`check / all / rollback` 三段式与 `/var/backups` 备份回滚机制可直接借鉴 | https://github.com/zqhaohao/kylin-perf-optimizer |
| **VineTurtleStudio/VinePalmaUninstaller** | Tauri 2 + Rust + React，MIT | 多包管理器（apt/dpkg/Flatpak/Snap/AppImage）统一清单；`assess` 生成卸载计划 → `cleanup` 清残留的两段式；"不静默删数据""错误隔离"设计约定 | https://github.com/VineTurtleStudio/VinePalmaUninstaller |
| **bleachbit/bleachbit** | Python + GTK3，GPL-3.0 | 缓存/日志/隐私清理规则的标准范式；CleanerML 可独立扩展的规则描述（规则 XML 可移植为我们的声明式规则） | https://github.com/bleachbit/bleachbit |
| **oguzhaninan/Stacer**（活跃分支 QuentiumYT/Stacer） | C++ + Qt5/Qt6，GPL-3.0 | 功能全景参考：仪表盘、系统清理、进程管理、服务/启动项、软件卸载、APT 源管理；deepin/麒麟生态常见对照物 | https://github.com/QuentiumYT/Stacer |
| **harry0703/MangoDisk** | Rust + Tauri 2，GPL-3.0 | Rust 磁盘清理+空间分析+应用卸载+启动项管理，强调"安全优先、清理前先看清占用"；证明 Rust 实现该品类可行 | https://github.com/harry0703/MangoDisk |
| **DrizzleTime/Skiff** | Rust 桌面应用 | 风险分级（低风险 / 需确认 / 高风险）、清理前预演、清理记录、包管理瘦身，UI 交互设计参考 | https://github.com/DrizzleTime/Skiff |
| **Ray-lea/Argus** | Rust + GPUI Kit，**AGPL-3.0-or-later**（Windows） | **任务管理器分类的 UI/信息架构参考**：顶部标签（进程/性能/服务/启动/连接/历史）、概况带 CPU/内存/磁盘/网络迷你曲线、可排序列的进程表、右侧详情面板与状态栏；进程/性能/历史回溯/连接与端口/文件占用的功能分层。仅借鉴交互与视觉范式，**不复用其代码、图标与素材**，指标口径按 Linux `/proc`、`/sys` 重新实现（见 §5.11） | https://github.com/Ray-lea/Argus |
| **coatimundiapps/Lumina** | Python + PyQt6 | 面向 Deepin/UOS 的清理工具，每条规则 `safe=true/false`、高风险默认不勾选、孤儿目录清理前自动备份 | https://github.com/coatimundiapps/Lumina |
| **sondertara/xc-compatible-builds** | 兼容构建 CI / Dockerfile | **麒麟 V10 桌面应用兼容构建实务**：明确基线 `glibc 2.31 + WebKitGTK 4.0`，提供 ELF 符号与依赖审计门禁（最高 GLIBC 需求 ≤ 基线），并列出 Tauri 2 在麒麟 V10 的 4.1 迁移坑 | https://github.com/sondertara/xc-compatible-builds |
| **t1meshift/runlatch** | Rust（MIT），`runlatch-core` 库 + CLI | **启动项管理最佳架构参考**：用 trait `AutostartProvider` + `Registry` 统一 systemd unit、XDG `.desktop`、DE 专属会话配置，列出/启用/禁用接口一致，新增后端不改核心；可直接借鉴其 Provider 抽象并扩展麒麟 UKUI 场景 | https://github.com/t1meshift/runlatch |
| **GuillaumeGomez/systemd-manager** | Rust + GTK3 + D-Bus，GPL-3.0 | **D-Bus 集成与信息架构参照**：GUI 直接经 D-Bus 管理 systemd 服务/套接字/定时器单元的启停与 enable/disable、查看 unit 文件与 journal，并集成 `systemd-analyze`——既是 §6.6 启动项也是 §6.7 系统服务管理的直接参照（GUI 层为 GTK3，仅参照其后端与交互设计） | https://github.com/GuillaumeGomez/systemd-manager |
| **plrigaux/sysd-manager** | Rust + GTK4，GPL-3.0 | systemd 单元启停、unit 文件编辑与 journal 查看的现代 GUI 实现（GTK4 需降级参照 GTK3 实现） | https://github.com/plrigaux/sysd-manager |
| **systemd-manager-tui** | Rust + D-Bus（crates.io / 提供 deb） | 经 D-Bus 结构化展示 system/session 单元，支持 start/stop/restart/enable/disable 与内置 journal 查看，服务端操作范式与快捷键交互可借鉴 | https://crates.io/crates/systemd-manager-tui |
| **KDE systemdgenie** | Rust + Qt（KDE 生态） | 图形化列出/启动/停止/重启/启用/禁用 systemd 服务并查看日志，作为服务管理 UI 信息架构参照 | https://invent.kde.org/system/systemdgenie |
| **nijaru/sy** | Rust，MIT | **跨设备迁移引擎参考**：rsync 心智模型，xxHash3 + BLAKE3 分层校验、断点续传、元数据保留（软/硬链接、权限、ACL、xattr）、稀疏文件与 COW reflink 加速、`--dry-run/--verify-only`；其校验与续传设计可用于 §6.8 | https://github.com/nijaru/sy |
| **ssync/ssync** | Rust，Apache-2.0（MSRV 1.85） | 洁净室 Rust 版 rsync（rolling checksum + 强摘要），路径穿越与符号链接隔离（race hardened）、rsync 协议兼容，可作为自研同步/搬迁内核的算法参考 | https://github.com/ssync/ssync |
| **udisks2 / rsync（系统预装）** | C / GPL-3.0（命令行工具） | §6.8 的落地底座：本机已预装 `udisksctl 2.8.4`（经 polkit 允许普通用户挂载/卸载新硬盘）与 `rsync 3.1.3`（`-aHAX --checksum --info=progress2` 保留属性并校验），工具以固定参数调用，不引入 GPL 库依赖 | https://github.com/storaged-project/udisks |

### 3.2 专项问题参考项目（libc 不匹配 / 僵尸进程）

| 项目 | 技术栈 / 协议 | 参考价值 | 地址 |
|---|---|---|---|
| **corsix/polyfill-glibc** | C，MIT-ish（已停更） | 修改 ELF 的 GLIBC 版本需求与 `--set-interpreter`，UOS 社区实测可把 `libcef.so` 降到 2.28；**有失败率、可能破坏 ELF 完整性，仅作实验性兜底** | https://github.com/corsix/polyfill-glibc |
| **S1nyer/cclibc** | Python + patchelf | `check` 识别 ELF 所需 libc 版本、`switch` 用 patchelf 改 interpreter/RUNPATH、`compile` 针对旧 glibc 编译——诊断思路可直接用 Rust 重写 | https://github.com/S1nyer/cclibc |
| **matrix1001/glibc-all-in-one** | Python，**仅个人/教育用途** | ELF 符号与版本识别思路参考；**许可证禁止商用，不纳入本工具分发** | https://github.com/matrix1001/glibc-all-in-one |
| **GeekCmore/epwn** | Python，MIT | GLIBC 版本管理与 ELF patch 流程参考 | https://github.com/GeekCmore/epwn |
| **krallin/tini**、**gaochuang/containerInitd** | C / Go | 僵尸进程回收正确姿势（`waitpid` / PID 1 收割）的原理参照 | https://github.com/krallin/tini |
| **gitee: seeker_ok/xiaoq-tools（小Q工具箱）** | Shell | 明确兼容 UOS/deepin/麒麟，强制删除与清除只读不可变属性（`chattr -i`），国产系统实战经验 | https://gitee.com/seeker_ok/xiaoq-tools |

### 3.3 调研结论
- **没有发现一个专门覆盖麒麟 V10 / UOS 且包含"内存+僵尸进程+大文件+软件卸载+deb/libc 修复+启动项管理+系统服务管理+文件搬家"全功能的 Rust 开源项目**——本项目有明确空白定位。
- 磁盘分析与软件卸载可站在 `czkawka_core`、BleachBit 规则集、VineUninstaller 设计范式之上；麒麟专属调优可借鉴 `kylin-perf-optimizer`；启动项与系统服务管理可借鉴 `runlatch` 的 Provider 抽象与 `systemd-manager` 的 GTK3+D-Bus 集成；跨设备搬家可借鉴 `sy`/`ssync` 的校验与续传机制，并直接调用系统预装的 `rsync`/`udisksctl`；libc 修复属"诊断 + 引导"型功能，没有可直接整体复用的合规方案，需自研诊断引擎。
- 麒麟 V10 的启动项机制公开资料明确为五类：UKUI「控制面板→开机启动」图形项、`~/.config/autostart/` 与 `/etc/xdg/autostart/` 的 `.desktop`、systemd 用户/系统级 service、`/etc/rc.local`（V10 SP1 默认未启用）、`crontab @reboot`；本机实测与之吻合。
- **最重要的避免踩坑结论**：Tauri 2 依赖 `webkit2gtk-4.1`，与麒麟 V10 原生的 `webkit2gtk-4.0` 不匹配（腾讯云开发者社区实测文章、xc-compatible-builds、Tauri 官方 Debian 文档三方印证），因此 **不把 Tauri 2 作为首选 GUI**。
- **GUI 选型实证结论**：Slint 的 Krokiet（czkawka 新前端）已在麒麟 V10 软件商店上架，证明纯 Rust 声明式 GUI 在国产系统可落地；且 Slint 采用三授权（Royalty-free 闭源桌面免费 / GPLv3 / 商业），并非强制 GPL。因此 §4.1 将 **Slint 定为首选、GTK3 降为兼容兜底**，并以 P0 五项门禁控制中文 IME 风险。

---

## 4. 技术选型与架构

### 4.1 GUI 框架决策（五维评估）

选型权重来自用户明确要求：**先进性、好修改、性能高、漂亮、兼容**，且 UI 为设计核心。兼容是必须达标的门槛，其余四项决定体验与长期维护成本。

| 候选 | 先进性 | 好修改（迭代效率） | 性能 | 漂亮（观感上限） | 麒麟/UOS 兼容 | 结论 |
|---|---|---|---|---|---|---|
| **Slint 1.19**（声明式 DSL + 纯 Rust 原生渲染） | ★★★★★ 活跃迭代（1.19.1 / 2026-11）、Rust 2024、跨端 | ★★★★★ `.slint` UI 与逻辑分离、Live Preview、改界面不动 Rust 代码 | ★★★★★ 编译为原生码、运行时 <300 KiB、无 WebView | ★★★★★ Fluent/Material 风格、可完全自定义、动画与主题自由 | ★★★★☆ glibc ≤2.28 基线编译 + 纯 Rust 不依赖 GTK4/WebKit；**Krokiet 已在麒麟 V10 商店上架实证**；中文 IME 需 P0 实测 | **✅ 首选** |
| **GTK 3 + gtk-rs 0.18** | ★★☆☆☆ GTK3 已停止新特性（现代栈是 GTK4，麒麟 V10 无） | ★★☆☆☆ 命令式堆控件 / XML `.ui`，无实时预览，GObject 样板多 | ★★★★☆ 原生 C 控件、启动快 | ★★★☆☆ 受 UKUI/MATE 主题约束，难以做现代设计 | ★★★★★ 系统原生自带 3.24.23、`fcitx-frontend-gtk3` 现成、中文 IME 零风险 | **✅ 兼容兜底**（P0 实测 Slint 不过关时回退） |
| **iced 0.14** | ★★★☆☆ Elm 架构，但近一年无新 release、大版本重构中 | ★★★☆☆ 单向数据流清晰 | ★★★★☆ wgpu/tiny-skia | ★★★☆☆ 现代自绘、控件生态薄 | ★★☆☆☆ **中文 IME 缺失、无障碍 issue 挂 6 年** | ❌ 不选 |
| **egui / eframe 0.37** | ★★★★☆ 即时模式、活跃 | ★★★★★ 改界面像改代码、上手最快 | ★★★★★ 体量可控 | ★★☆☆☆ 偏工具/调试风，难做消费级原生观感 | ★★☆☆☆ **中文 IME 有已知问题**，需显式加载中文字形 | ❌ 不选 |
| **Tauri 2** | ★★★★★ Web 生态最丰富 | ★★★★★ | ★★★☆☆ WebView 进程树较重 | ★★★★★ | ❌ 需 `webkit2gtk-4.1`（麒麟 V10 仅 4.0），高版本构建引入 `GLIBC_2.33+` | ❌ 兼容不达标 |

#### 最终选择：**Slint 1.19（首选）+ GTK 3 / gtk-rs（兼容兜底）**

**为何从 GTK3 改为 Slint**：在"UI 是核心"与"先进性 / 好修改 / 漂亮"优先的前提下，GTK3 的三项短板（技术栈老旧、改界面成本高、观感受限）直接命中本项目的核心诉求；Slint 在其余四项全面领先，而兼容门槛已被两点实证兜住——① 同为 Slint 的 Krokiet（czkawka 新前端）**已在麒麟 V10 软件商店上架**；② 本机实测 `libgl1/egl1/vulkan1`、`X11/Wayland`、`Noto CJK` 齐备，Slint 的 FemtoVG/软件渲染路径无需 GTK4 或 WebKit。

**授权澄清（纠正此前"GPLv3 传染性"的顾虑）**：Slint 为三授权——开源项目用 **GPLv3**；**闭源桌面/移动/Web 应用可用 Royalty-free 许可，免费且仅需通过 `AboutSlint` 组件或徽标署名**；嵌入式或需支持则购商业许可。因此本项目无论内部商用还是开源发布，都有合规路径，不构成选型障碍。

**唯一技术风险与 P0 门禁**：Slint 在 Linux 经 winit 后端处理中文 IME（`WindowEvent::Ime` → `UpdateComposition/CommitComposition`），本机为 **fcitx 4**（`fcitx-frontend-gtk3` 等已装）。X11 会话下 fcitx 4 走 XIM 通常可用，Wayland 下 fcitx 4 对 `text-input-v3` 支持较弱。因此 **P0 必须先做垂直切片实测**：在麒麟 V10 SP1 上用 Slint 最小窗口完成「中文输入"你好"、候选框位置、读屏、FemtoVG 与软件渲染器对比、`objdump -T` 审计 GLIBC ≤ 2.28」五项验收；若 IME 或渲染存在不可解问题，则回退 GTK3 + gtk-rs（其 fcitx 支持现成可靠）。**一旦 P0 通过即锁定 Slint，不在开发中途切换框架。**

界面语言仅简体中文，不提供中英文切换（按用户要求收敛，避免无谓的 i18n 复杂度）。**完整的界面信息架构、视觉规范、交互范式与验收标准见 §5。**

### 4.2 权限与提权模型

```
[普通用户进程] kylin-cleaner-gui  (Slint, uid=1000)
      │  只读扫描：/proc、/sys、dpkg 数据库、用户目录、XDG/systemd 启动项与服务、
      │            lsblk/findmnt 挂载拓扑 → 直接读
      │  用户级操作：XDG Hidden 覆盖、systemctl --user、用户自有目录搬家、
      │              经 udisksctl 挂载/卸载移动硬盘（polkit 授权） → 直接执行
      │  受控操作：序列化为 JSON 计划 + 一次性令牌
      ▼
[pkexec] /usr/libexec/kylin-cleaner-helper  (root,白名单执行器)
      │  校验：操作类型 ∈ 白名单、路径 ∈ 允许范围、不在系统保护黑名单
      │  服务操作：Systemd Manager D-Bus StartUnit/StopUnit/EnableUnitFiles/DisableUnitFiles
      │  备份：/var/backups/kylin-cleaner/<ts>/（含 fstab、unit 状态快照、搬家 manifest）
      │  执行 + 审计日志：/var/log/kylin-cleaner/audit.log
```
Helper 不接受任意 shell 命令字符串，所有动作由 Rust 代码直接调用 `std::process::Command` 固定参数执行，避免命令注入；`pkexec` 的 polkit 策略文件限定仅 `sudo` 组或管理员可授权。

### 4.3 模块架构

```
kylin-cleaner/
├── crates/
│   ├── core/                 # 纯 Rust 业务库（无 GUI 依赖）
│   │   ├── env.rs            # 发行版/内核/glibc/KYSEC/架构探测
│   │   ├── memory.rs         # /proc/meminfo、drop_caches、zram
│   │   ├── process.rs        # /proc 进程扫描、僵尸诊断、父进程处置
│   │   ├── scanner/          # 大文件、重复文件、缓存规则（可复用 czkawka_core）
│   │   ├── packages.rs       # dpkg/apt 数据库、安装大小、使用痕迹、卸载计划
│   │   ├── deb_doctor.rs     # deb 解析 + ELF GLIBC 符号审计 + 修复路径推荐
│   │   ├── autostart/        # 启动项统一纳管（借鉴 runlatch Provider 抽象）
│   │   │   ├── mod.rs        # AutostartProvider trait + Registry 聚合
│   │   │   ├── xdg.rs        # XDG .desktop（用户级/系统级/Hidden 覆盖）
│   │   │   ├── systemd.rs    # 自启态 enable/disable + D-Bus/systemd-analyze 耗时
│   │   │   └── legacy.rs     # rc.local、crontab @reboot
│   │   ├── services.rs       # 系统服务生命周期：运行态 start/stop/restart、依赖、journal
│   │   ├── migrate/          # 文件/目录搬家（跨文件系统迁移）
│   │   │   ├── mod.rs        # 迁移计划、manifest、回滚
│   │   │   ├── mounts.rs     # lsblk/findmnt/fstab 解析、udisksctl 挂载向导
│   │   │   ├── copy.rs       # 同设备 rename / 跨设备 rsync 或自研校验复制、进度
│   │   │   └── continuity.rs # 路径连续性：symlink / bind mount / fstab 持久化
│   │   ├── policy.rs         # 系统关键路径/元包/关键服务黑名单、风险分级
│   │   ├── plan.rs           # 建议清单、备份目录、审计辅助
│   │   └── policy.rs         # 保护路径 / 保护名单
│   ├── cli/                  # clap CLI，与 GUI 共用 core；--json / --dry-run / --plan
│   ├── gui/                  # Slint 声明式界面（.slint + Rust 逻辑层）
│   │   ├── ui/               # .slint 组件：仪表盘、服务双列开关、搬家双栏、回滚中心
│   │   ├── executor.rs       # 点击即执行：白名单 Helper 调度 / 用户级可逆动作 / 批量
│   │   └── main.rs           # Slint 事件回调 ↔ core channel/async 桥接
│   └── helper/               # pkexec 最小 root 执行器
└── packaging/                # deb 打包、polkit 策略、desktop 文件、CI 门禁脚本
```

### 4.4 统一执行流水线（所有功能复用）
```
① 扫描/诊断 (只读) → ② 用户点功能按钮「执行」(命令/路径/风险在页面与记录中明示)
→ ③ Loading 遮罩 + 后台执行 → ④ 白名单 Helper / 用户级可逆动作自动备份与快照
→ ⑤ Toast + 状态条 + 回滚中心登记结果 → ⑥ 审计日志 → ⑦ 立即回滚(manifest 逆序)
```
按用户要求**取消「生成计划 → 单独执行」两阶段**：点击即真实执行，执行链仍保持
`pkexec /usr/libexec/kylin-cleaner-helper <白名单动作> [参数] --execute`（polkit 授权、
固定参数、保护名单前置校验），不带 `--execute` 为 DRY-RUN。

---

## 5. 交互式 UI/UX 设计（设计核心）

> 本工具面向的是普通办公用户与桌面运维，不是命令行极客。**界面不是功能的"包装"，而是产品本身的核心**：所有能力都必须通过清晰、可视化、可撤销的图形交互交付，命令行只是同源 core 的附加入口。

### 5.1 设计目标与交互原则
1. **首页即体检**：打开应用先看到"一键体检"总览与可视化仪表盘，而不是一堆待配置选项；用户一次点击即可获得"当前系统健康度 + 建议处置清单"。
2. **风险可视化、默认安全**：所有条目以三级色彩编码呈现——低风险（青绿）/ 需确认（琥珀）/ 高风险（红，保护名单锁定并说明原因）；破坏性操作**点击即执行但绝不直接删除**：先备份/移入回收站观察，高风险路径与系统元包由白名单前置拦截。
3. **所见即所得、操作可解释**：按钮文案即动作（「执行缓存清理」「执行卸载」「执行搬家」），页面说明列出精确路径、将执行的命令、预计释放空间与影响范围；提权时明确告知"为什么需要管理员权限"，避免 pkexec 弹窗造成恐慌。
4. **全程可逆、结果可回溯**：任何变更提供「立即回滚」「查看审计日志」「回滚中心记录」入口，执行结果（含退出码与 Helper 输出）写入记录详情，让用户敢于操作。
5. **无阻塞、有反馈**：扫描与搬家在后台线程执行，UI 实时显示进度条、速度、已处理文件数与剩余时间，绝不出现"卡死"；长任务支持取消。
6. **国产桌面原生观感**：遵循 UKUI / DDE 亮暗主题与中文排版习惯，不使用与系统割裂的自定义深色外壳。

### 5.2 信息架构与导航
```
┌─ HeaderBar：应用名 · 一键体检 · 主题切换 · 刷新 ─────────────────┐
│ ┌─ 侧边栏(Sidebar) ─────────┐ ┌─ 主内容区(Stack / 页面切换) ─────┐ │
│ │  ● 总览仪表盘（首页）      │ │  体检卡片 / 交互面板 / 执行反馈    │ │
│ │  ● 内存释放               │ │                                  │ │
│ │  ● 僵尸进程               │ │  底部状态条：最近操作 · 只读徽章  │ │
│ │  ● 大文件与垃圾清理       │ │              · 「回滚中心」按钮   │ │
│ │  ● 不常用软件             │ │                                  │ │
│ │  ● deb 安装 / libc 修复   │ │                                  │ │
│ │  ● 启动项管理             │ │                                  │ │
│ │  ● 系统服务管理           │ │                                  │ │
│ │  ● 文件/目录搬家          │ │                                  │ │
│ │  ─── 任务管理器 ────────  │ │                                  │ │
│ │  ● 进程 / 性能            │ │                                  │ │
│ │  ● 资源 / 连接            │ │  (4 页共用概况带迷你曲线)        │ │
│ │  ──────────────────────  │ │                                  │ │
│ │  ● 审计日志               │ │                                  │ │
│ └──────────────────────────┘ └──────────────────────────────────┘ │
└───────────────────────────────────────────────────────────────────┘
```
- 顶部 `HeaderBar` 统一放置「一键体检」主行动按钮、亮暗主题切换与帮助；菜单收敛，避免右键深层菜单。
- 侧边栏 8 大功能模块 + 总览 + 日志中心，图标 + 中文标签，模块名与用户心智一致（不出现 "drop_caches"、"UnitFileState" 等术语，术语放在"详情/技术说明"折叠区）。
- 底部常驻状态条：最近一次操作状态（单行省略显示）、「KYSEC 只读检测」徽章与「回滚中心」按钮（见 §5.10）。按用户要求不在右下角堆叠文字提示——`getstatus` 的多行原始输出不再进入状态条（此前会溢出到内容区），KYSEC 详细状态仍可由 `kylin-cleaner-cli env` 只读查询。

### 5.3 首页仪表盘与"一键体检"
- **健康度总览**：用 4~6 张卡片展示内存（应用占用 vs 可回收 buff/cache 的堆叠条）、系统盘 `/` 与数据盘 `/data` 占用环/条、僵尸进程数、开机耗时、待清理项总数、异常/失败服务数；数据全部来自只读扫描，秒级呈现。
- **一键体检流程**：点击后逐项扫描并汇总成一张「建议处置清单」（如"可回收缓存 1.8G（低风险）""3 个大文件共 6.2G（需确认）""2 个冗余开机项""1 个失败服务"），每条建议右侧直接是「执行」按钮，点击即按该建议真实执行对应动作，无需再到回滚中心单独执行。
- **引导式空状态**：无僵尸进程、无失败服务时显示正向提示，不制造焦虑；对"清缓存=提速"给出内联科普气泡。

### 5.4 八大模块的界面呈现要点

| 模块 | 核心视图 | 关键可视化控件 | 交互要点 |
|---|---|---|---|
| 内存释放 | 内存构成堆叠条 + 可回收量 | `ProgressIndicator`、分级按钮 | 明确区分"应用占用"与"buff/cache"，按钮显示预计回收量，执行前后对比 |
| 僵尸进程 | 可勾选僵尸列表 + 父进程关联 | 状态标签、父进程树、逐行复选框、保护项置灰 | ① 重新扫描 ② 全选 / 全不选 / 逐个选择 ③ 结束所选进程；通俗解释"僵尸不可直接杀"，实际向父进程发 SIGCHLD 促其回收 |
| 大文件与垃圾 | 可排序文件表 + 磁盘 treemap | `TableView`、占比色块 | 勾选即实时累加"预计释放"，默认回收站还原；系统路径红色锁定 |
| 不常用软件 | 软件卡片（体积/安装时间/建议度） | 排序/筛选、体积条 | 勾选后展开 `apt purge` 依赖影响预览，保护系统元包置灰 |
| deb / libc 修复 | 拖入 deb → 诊断报告 → 方案选择 | 缺失符号高亮列表、方案 radio | 精确列出 `GLIBC_x.y` 缺失与分级方案 A/B/C/D；"替换 libc6" 硬拦截并解释 |
| 启动项管理 | 按来源分组的可排序开关列表 | `Switch`、耗时条、来源标签 | 开关即"可逆禁用"，显示"恢复上次状态"；系统关键项锁定 |
| 系统服务管理 | 服务表 + 详情/日志分栏 | 运行态与自启态**双列开关** | 两列独立操作与确认；反向依赖与 `journalctl` 日志面板；保护名单置灰 |
| 文件/目录搬家 | 左"源"右"目标盘"双栏 + 进度 | 目标盘容量卡片、路径连续性选择 | 拖拽或选目录，实时显示空间预检/FS 限制/冲突；三选一 symlink·bind mount·纯数据；进度条 + "保留源待确认" |

#### 5.4.1 操作入口矩阵（点击即执行版）

每个功能模块必须有**可点击的操作入口**，不允许只有静态说明或只读列表；按用户要求**取消「加入计划 → 单独执行」两阶段**，所有「生成计划」类按钮已改为「执行…」，点击后经 `executor::run` 真实执行并登记回滚中心：

| 页面 | 操作入口 | 回调 | 实际执行 |
|---|---|---|---|
| 健康总览 | 一键体检 / 重新扫描 / 每条建议「执行」 | `run_check` / `execute_advice` | 只读体检；建议按模块映射到 `drop-caches` / `trash-path` / 启动项覆盖 / `systemd-stop`，僵尸建议改为跳页引导勾选 |
| 内存释放 | 级别 1 / 2 / 3 三个按钮 | `drop_caches` | Helper `drop-caches <level> --execute` |
| 僵尸进程 | 「重新扫描」/「全选」/「全不选」/ 每行复选框 /「结束所选进程」 | `zombie_scan` / `zombie_select_all` / `zombie_select_none` / `zombie_toggle` / `zombie_kill_selected` | 三步交互：扫描 → 勾选 → 按选中父进程去重批量 `sigchld <ppid> --execute`；PID 1 与保护进程置灰不可选 |
| 大文件与垃圾 | 「执行缓存清理」+ 每行「移入回收站」 | `clean_cache_plan` / `file_plan` | 复用体检结果的结构化候选，父目录优先去重；用户目录走 XDG 回收站，系统路径合并为一次 `trash-paths`（旧 Helper 自动降级逐项 `trash-path`）；高风险、保护路径与嵌套子目录跳过 |
| 不常用软件 | 每行「执行卸载」（保护包置灰） | `package_plan` | Helper `apt-remove <pkg> --execute`，先模拟依赖、备份 dpkg 状态快照 |
| deb / libc 修复 | 诊断 /「浏览…」选文件 /「执行修复方案评估」/「重新诊断」 | `diagnose_file` / `open_picker` / `deb_fix_plan` | 只读 `apt-get install -s` + ELF DT_VERNEED 诊断，硬红线不替换 libc6；「浏览…」打开内置选择器（目录 + 文件模式） |
| 启动项管理 | 每行 `Switch` 可逆开关 | `autostart_toggle` | 用户级写/删 `~/.config/autostart/<name>.desktop`（Hidden=true），无需 root |
| 系统服务 | 运行态 / 自启态双列按钮 | `service_action` | Helper `systemd-{start,stop,enable,disable} <unit> --execute`，变更前保存状态快照 |
| 文件搬家 | 「浏览…」选源 / 选目标 /「执行搬家」+ 拓扑每行「设为目标」 | `open_picker` / `migrate_preview` / `migrate_select_target` | Helper `migrate <src> <dst> --execute`，同设备 rename、跨设备 rsync 保留源；源走目录+文件模式，目标走仅目录模式 |
| 审计日志 | 「刷新日志」 | `refresh_logs` | 只读显示审计日志末 30 行；回滚入口统一收敛到底部状态条「回滚中心」（原「打开回滚中心」「立即回滚」按钮已按去重要求移除，`rollback` 回调删除） |
| 底部状态条 | 「回滚中心」 | `open_rollback_center` | 任意页面进入最近 50 个操作与「立即回滚」，是全 UI 唯一的回滚中心入口 |
| 任务管理器·进程 | 搜索 / 按 CPU / 按内存 / 刷新 / 自动刷新开关 /「结束所选」/「强制结束」 | `tm_refresh` / `tm_set_sort` / `tm_select_process` / `tm_terminate` | 每 2 秒只读采样 `/proc`；结束进程经 Helper `terminate-process <pid> term|kill --execute`，不可自动回滚 |
| 任务管理器·性能 | 「刷新采样」+ 自动刷新开关 | `tm_refresh` | 概况带曲线、每核心占用条、CPU 频率/温度、内存构成、磁盘与网络速率（只读） |
| 任务管理器·资源 | 「刷新采样」 | `tm_refresh` | FD/线程/连接总数、FD 占用 Top 8、分区容量进度条（只读） |
| 任务管理器·连接 | 端口筛选 /「按端口查找」/「清除」/「刷新」/「结束所选进程」 | `tm_apply_filter` / `tm_refresh` / `tm_select_process` / `tm_terminate` | `/proc/net/{tcp,tcp6,udp,udp6}` + inode→pid 反查；点击行选中进程后按白名单 Helper 结束，不做断开连接的内核操作 |
| 关闭窗口 | 窗口关闭按钮（自动） | `on_close_requested` | 自动最小化到任务栏托盘常驻，不提供单独的「托盘」按钮（见 §5.9） |

审查方法：`app.slint` 声明的回调与 `main.rs` 的 `on_*` 绑定逐一比对，`set_theme` 由 Slint 内部 handler 处理（Rust 侧 `invoke_set_theme` 调用），无遗漏、无多余绑定。

### 5.5 点击即执行统一流水线
所有功能复用同一条执行链，保证交互一致、降低学习成本；**不再有独立的计划预览弹窗**：
```
[① 页面展示扫描结果 / 命令 / 路径 / 风险色标]
             → [② 点击「执行…」按钮]
             → [③ Loading 遮罩 + 后台线程执行（白名单 Helper / 用户级可逆动作）]
             → [④ Toast + 状态条 + 回滚中心记录（含退出码、Helper 输出、审计位置）]
             → [⑤ 静默刷新扫描数据；可在回滚中心点「立即回滚」]
```

#### 5.5.1 操作反馈：Loading 遮罩 + Toast 通知条

状态栏小字不足以让用户感知操作状态，因此补充两层醒目反馈（均由 `AppTheme` 驱动，亮暗双主题适配）：

- **Loading 遮罩**：`busy` / `busy-text` 控制的全屏半透明遮罩 + 居中卡片（`Spinner { indeterminate: true }` 旋转指示器、主文案、副文案「正在处理，请勿重复点击」）；遮罩覆盖全窗口并以 `TouchArea` 吞掉点击，防止重复提交。`executor::run` 在执行前统一置位「正在执行：<操作名>…」，后台线程完成后复位；一键体检 / 重新扫描 / 刷新由 `spawn_refresh` 置位，扫描期间界面保持可渲染不卡死。
- **Toast 通知条**：窗口右上角 356×84 卡片，三色分级（0 成功绿 / 1 需确认黄 / 2 警告红），含彩色边框+竖条、标题「✓ 操作完成 / ⚠ 需要确认 / ⚠ 请注意」、正文与「×」关闭按钮；3.2 秒自动消失，`toast-id` 序号防止旧定时器误关新通知。所有操作结果（执行成功 / 失败 / 拦截 / 体检完成 / 诊断完成 / 刷新日志 / 回滚等）统一走 `show_toast`，状态栏文字降级为辅助信息。
- **结果登记**：执行完成后 `oplog::finish` 把状态改为「执行成功 / 执行失败 / 部分失败」，并把命令、退出码、Helper 输出与审计位置追加到该条记录详情，自动选中该记录，打开回滚中心即可看到。
- **层级**：回滚中心弹窗 / Loading 遮罩 / Toast 三层均为 Window 级绝对定位元素（不在主 `VerticalLayout` 内），保证覆盖正确、不受布局约束。

#### 5.5.2 缓存清理性能与自复制防线（用户：清理缓存特别慢）
- **排查结论**：逐项计时 `kylin-cleaner-cli` 各扫描（`env` 0.06s / `cache` 0.09s / `services` 2.72s / `report` 1.78s）后确认磁盘扫描不是瓶颈；用 `KYLIN_CLEANER_EXEC=cache` + 隔离 `HOME` + 受限开发 Helper 复现，25 秒内生成 3367 个条目、路径逼近 4093 字节上限且仍在增长，界面一直停在 Loading。
- **根因**：`summarize_caches()` 把回收站容器 `~/.local/share/Trash/files` 也列为"缓存"候选；`trash_path()` 对它 `fs::rename` 失败后走跨设备兜底 `copy_tree`，而目标 `Trash/files/files` 就在源内部，于是每递归一层都把新创建的自身子目录再复制一遍，指数级自复制。次要开销：`~/.cache` 与其子目录 `~/.cache/thumbnails` 重复处置、`/var/log` 必然被 Helper 保护名单拒绝却仍白等一次 pkexec、UI 线程同步跑 `summarize_caches()`、批量项无进度文案。
- **修复**：① core 候选去掉回收站容器与 `/var/log`，只保留用户缓存 / 缩略图 / APT 包缓存；② GUI 新增 `CacheRow` 结构化模型，点击直接复用体检结果，体检未回填时改在后台线程扫描一次；③ 候选按路径长度"父目录优先"去重并过滤回收站前缀、高风险与不存在路径；④ `trash_path` / Helper `trash-path` 明确拒绝"目标位于源路径内部"，两处 `copy_tree` 均跳过符号链接并加 64 层深度 + 20000 条目预算；⑤ 系统路径合并为新白名单动作 `trash-paths`（一次 pkexec、一次快照目录，manifest 逐行仍记 `trash-path` 以支持回滚），旧版 Helper 返回"不在白名单内"时自动降级逐项 `trash-path`；⑥ `perform_batch` 每项执行前把 Loading 文案更新为 `[i/n] 正在执行：…`，长批量不再像卡死。
- **实测**：同一隔离环境下修复前 25s 未结束且自复制 3367 条目；修复后仅处置 `~/.cache` 一项（`rename` 秒级，13 个条目稳定不增长），回滚中心出现「执行缓存清理 · 执行成功」并显示回收站与 `.trashinfo` 路径；`trash-paths` 批量动作经开发 Helper 验证一次快照完成 2 个路径、rc=0、manifest 可回滚，旧 Helper 降级路径由 GUI 单测覆盖。
- **注意**：本机 `/var/cache/apt/archives` 不存在，缓存清理只走用户级 XDG 回收站；系统已安装的 Helper 若为旧版，批量动作会自动降级，如需一次授权批量执行可重新 `sudo bash scripts/install_helper.sh`（图形环境用 `pkexec bash /绝对路径/...`）更新。

#### 5.5.3 内置目录选择器（用户：选择目录的地方不要只填路径）

目标机型实测 `zenity` / `kdialog` / `yad` / `xdg-desktop-portal` 均未安装，因此不依赖任何外部对话框，用 Slint 弹窗 + Rust 只读遍历目录自实现：

- **入口**：三处 `LineEdit` 旁增加「浏览…」按钮 —— deb/libc 修复的 ELF/deb 路径、文件搬家的源路径、文件搬家的目标挂载；原手动输入仍保留（选择器内也有「直接输入绝对路径后回车跳转」的输入框）。
- **模式**：`migrate-source` 与 `diag-input` 为「目录 + 文件」模式（点文件即选中回填），`migrate-target` 为「仅目录」模式；均由 `open_picker(string)` 的目标参数决定标题与起始目录（沿用输入框已有值，文件取其父目录，否则回落 `$HOME`）。
- **交互**：`↑ 上级`、快捷入口（主目录 / 根目录 / `/media` / `/mnt` / `/data` 与体检扫到的挂载点，最多 8 个）、点击文件夹进入、点击文件选中、「选择当前目录」、取消/关闭；`picker-go/up/enter/choose_current` 回调由 `picker.rs` 在 UI 线程处理，状态存 `thread_local`。
- **安全与性能**：只做 `read_dir` + `metadata`，绝不写文件；目录在前按名称排序，最多 400 项并提示截断；不可读目录给出中文提示而非崩溃；`is_dir()` 跟随符号链接以便进入 `/bin → /usr/bin` 类链接。选择结果仅回填对应输入框，附 Toast 与状态条提示，不触发任何执行动作。
- **主题与布局**：色值全部走 `AppTheme`，亮暗双主题实测清晰；列表用独立 `Rectangle` + `ScrollView { width: 100%; height: 100% }` 容器，避免 `InfoBox` 内 `VerticalLayout` 的 `alignment: start` 导致 `ScrollView` 无法撑满、只显示 1–2 行。
- **核验**：`KYLIN_CLEANER_PICKER=<目标>` 直接打开弹窗、`KYLIN_CLEANER_PICKER_TEST=<目录>` 走「打开 → 跳转 → 选择当前目录」链路（Wayland 会话下 xdotool 无法操作原生窗口）；`picker::tests` 覆盖排序/仅目录/上限、起始目录回落、不可读目录提示。

### 5.6 视觉规范与国产桌面主题适配
- **Slint 样式机制**：UI 在 `.slint` 中以声明式语法描述，由 Slint 编译器编译为原生码；使用 `Palette` / 全局样式属性与 `Fluent`（默认）/ `Material` 风格，通过 `set-theme(bool)` 统一回调同步自定义颜色令牌（`AppTheme`）与标准控件 `Palette.color-scheme`，实现亮暗主题切换，无需依赖 GTK 版本。视觉上**与 UKUI/DDE 保持协调但不强绑系统控件**——这正是"漂亮"相对 GTK3 的优势。
- **风险配色（亮暗双色板）**：低风险 `#12996D`/暗色 `#34D399`、需确认 `#C4770A`/暗色 `#FBBF24`、高风险 `#D64545`/暗色 `#F87171`，各配对应深色底 `#12352C`/`#3B2C15`/`#3D1E20`；暗色下前景统一提亮以保证 WCAG AA 对比度，所有徽章前景/背景均由 `AppTheme` 驱动，杜绝亮色残留。
- **排版与文案**：全中文常量，无 `@tr()` / `Tr` 字典与语言切换（按用户要求），字体跟随系统（Noto CJK 已装），数字/容量等宽对齐；窗口 `default-font-size` 依次由 12px 提到 13px、14px、再到 **15px（三轮各整体增大 1 个字号）**，自定义 Text 的显式 `font-size` 每轮同步全部 +1px，标准控件 Button/Switch 随基准字号联动；`.slint` UI 文件与 `.rs` 业务逻辑彻底分离，美工/设计可独立迭代界面。
- **控件尺寸收敛**：按钮行显式 `vertical-stretch: 0`，并以 `horizontal-stretch: 1` / `vertical-stretch: 1` 的空白 `Rectangle` 吸收剩余空间，防止 Slint 布局把按钮均分整行宽度或沿纵向拉高；内存释放页「级别 1 / 2 / 3」三个分级按钮按文字内容自适应宽度、靠左紧凑排列（用户反馈「3 个按钮太大」后收敛），与僵尸进程页等工具栏按钮尺寸保持一致。
- **无障碍与细节**：全控件支持键盘导航与焦点态、图标配文字标签、危险操作用红色语义样式；窗口默认 1440×900（已按反馈加大以完整显示 Header 按钮），高 DPI 由 Slint 自动缩放。

### 5.7 GUI 工程实现要点
- **框架**：Slint 1.19（`.slint` 声明式 UI + Rust 逻辑层），经 `include_modules!()` 在编译期生成原生 Rust 类型；业务全在 `core`，GUI 只负责渲染状态与转发事件，通过 channel / callback 与 `core` 通信。
- **防卡顿**：扫描、rsync 复制、D-Bus 调用等耗时任务一律在后台线程/异步执行，经 channel 回传进度刷新 UI（Slint 主线程非阻塞）；长任务支持取消令牌。
- **UI 原型先行**：P0 阶段用 **Slint Live Preview / Slint Pad** 产出**可点击高保真界面原型**（模拟数据），交用户评审确认布局、文案与交互后再填功能；声明式 DSL 使界面迭代成本极低。
- **兼容兜底切换点**：仅当 P0 实测 Slint 在麒麟 V10 的中文 IME 或渲染存在不可解问题时，才回退 GTK3 + gtk-rs 0.18（对应 §5.2/§5.4/§5.6 的 GTK 控件与 CSS Provider 方案作为备选实现）。

### 5.8 UI 参考与验收标准
- **参考**：Slint 官方 Fluent/Material 组件与示例、Krokiet（Slint 在麒麟 V10 商店上架实证）、`GuillaumeGomez/systemd-manager`（GTK3 + D-Bus 布局样板，无论选哪个框架都可参照其信息架构）、deepin/UKUI 主题配色规范。
- **验收标准**：未读文档的首次用户，能在 3 分钟内独立完成「一键体检 → 清理缓存 → 禁用一个启动项 → 停止一个服务 → 把大目录搬到 `/data`」全流程，且能看懂每步风险与如何撤销；界面在麒麟 V10 SP1（UKUI）与 UOS（DDE）亮/暗主题下均无错位、无乱码、无卡顿，中文输入法可正常输入与定位候选框。

### 5.9 单实例限制与任务栏托盘常驻

按用户要求补齐「只能开一个实例」与「任务栏 tray 入口且可常驻」，已在麒麟 V10 SP1（UKUI / Wayland）实机验证。

**单实例（`crates/gui/src/ipc.rs`）**
- 用户级锁文件 `$XDG_RUNTIME_DIR/kylin-cleaner-<uid>.lock` 加 `flock(LOCK_EX | LOCK_NB)`：拿到锁的是主实例，fd 由 `OnceLock` 持有到进程结束，退出时内核自动释放，**不会残留死锁**；`/tmp` 为运行时目录缺失时的兜底，uid 从 `/proc/self/status` 纯 Rust 读取以隔离多用户。
- 主实例监听 `$XDG_RUNTIME_DIR/kylin-cleaner-<uid>.sock`；第二次启动先 connect 成功即发送 `show` 指令**唤起已有窗口**并自行退出（rc=0），不再创建第二个窗口；stale socket 仅由持锁主实例清理，避免竞态；退出时删除 socket 文件。

**托盘入口（`crates/gui/src/tray.rs`）**
- 用 `ksni 0.4`（`blocking` + `tokio`）实现 freedesktop/KDE **StatusNotifierItem**：纯 Rust + D-Bus，不依赖 GTK / libappindicator 的 `-dev` 包，符合无 root 开发与 glibc 2.31 基线；实测本机 UKUI 提供 `org.kde.StatusNotifierWatcher`，DDE 同样支持该协议。
- 图标为内置 **ARGB32 像素数据**（32/48px 蓝底白勾），`IconName` 留空以强制面板走 `IconPixmap`；菜单：显示主界面 / 一键体检 / 分隔 / 隐藏到托盘 / 退出；左键 `Activate` 切换窗口显隐。桌面入口图标另有 `packaging/icons/kylin-cleaner.png`，随 `.deb` 装入 hicolor 主题与 `/usr/share/pixmaps`。
- **UKUI 面板自愈**：UKUI 会把首次出现的新 SNI 应用自动写入 `~/.config/ukui/panel.conf` 的 `[statusnotifier] hideApp`（默认隐藏），导致托盘入口不可见。启动时**及每次关闭窗口时**把本应用 Id `kylincleaner` 从 `hideApp` 移到 `showApp`，**仅改这两行**、改前备份为 `panel.conf.kylin-cleaner-bak`（幂等，不重复备份）；UKUI 面板监听配置变化会即时重载，图标随即出现。DDE 无此文件则自动跳过。

**常驻的关键**
- Slint 默认 `run()` 会在**最后一个窗口关闭后结束事件循环**；改用 `run_event_loop_until_quit()`（关闭 `quit-on-last-window-closed`），`on_close_requested` 返回 `HideWindow`，即**点窗口关闭按钮就自动最小化到托盘**，无需界面上额外的托盘按钮；隐藏时再次执行 UKUI 面板自愈并把状态条文案改为常驻提示。窗口隐藏后事件循环继续，托盘或 socket 指令仍可 `show()` 唤回。
- 若托盘注册失败，关闭窗口改为 `quit_event_loop()` 正常退出，避免"关掉窗口后无法恢复却仍在后台"的死角。
- **Wayland 会话的窗口重建兜底**：winit 0.30 的 Wayland 后端 `set_visible()` 为空实现，Slint 在 hide() 时会 `suspend()` 销毁窗口，而 show() 只能等 winit `resumed()` 事件重建，托盘点击/二次启动不会产生该事件。为此用 `WAYLAND_BACKEND` + `WINDOW_SUSPENDED` 两个原子标记：关闭或隐藏窗口时置位，托盘「显示主界面」/「一键体检」/二次启动的 `show` 指令到达时走 `restart_gui()` —— 主动 `flock(LOCK_UN)` 释放单实例锁、标记 `RESPAWNING` 避免旧进程退出误删新 socket，再 spawn 一次自身重建窗口。X11 会话下 hide/show 走 map/unmap（winit 恢复时自动置顶），不触发重建。
- 统一指令通道 `Command { Show, Toggle, Hide, Scan, Quit }`：托盘菜单、第二个进程的 `show` 汇入 `mpsc` channel，再经 `slint::invoke_from_event_loop` 回到 UI 线程分发；恢复主界面时状态条提示「关闭窗口会自动最小化到托盘常驻」。
- 自动化调试开关 `KYLIN_CLEANER_ALLOW_MULTI=1` 可临时绕开单实例与托盘，用于逐页截图核验。

**实机验证结论**：第二次启动打印「已有一个实例在运行」并 rc=0、进程数保持 1；托盘图标出现在 UKUI 任务栏隐藏图标区；`hide` 后窗口消失而进程与托盘图标仍在；托盘左键 `Activate`、菜单「显示主界面」「隐藏到托盘」均可正确显隐；菜单「退出」后进程结束、socket 清理、SNI 名字释放。

### 5.10 回滚中心与「点击即执行」

把原来易被误解为 Ctrl+Z 的「↺ 撤销入口」改名为**「回滚中心」**，入口唯一：底部状态条的「回滚中心」按钮（按用户去重要求，原「日志与回滚」页内的「打开回滚中心」「立即回滚」按钮已移除，该页改名「审计日志」只保留日志查看）；中心以 980×600 弹窗展示**最近最多 50 个操作**（`MAX_OPERATIONS = 50`，`crates/gui/src/oplog.rs`）。按用户要求，**不再需要到回滚中心单独点「执行计划」**：所有功能按钮点击即真实执行，回滚中心只承担「查看结果 + 立即回滚」。

- **记录内容**：`#id · 本地时间 HH:MM:SS · 模块 · 标题 · 状态 · 风险 · 命令 · 说明`。状态分级着色：执行成功/已完成（绿）、执行中（黄）、执行失败/部分失败/已拦截（红）。`VecDeque` 最新在前，超过 50 条自动丢弃最旧；`push_limited` 有单元测试覆盖 60→50 的裁剪与顺序。
- **记录挂点**：`executor::run` 统一登记「执行中」，完成后 `oplog::finish` 落定状态并追加「执行结果」段落（命令、退出码、Helper 输出、审计位置）；保护名单拦截、一键体检完成、ELF 诊断、刷新日志、选择目标挂载等也经 `thread_local` 登记。界面记录不落盘，持久化由 root Helper 的 `/var/log/kylin-cleaner/audit.log` 与用户级 `$HOME/.local/share/kylin-cleaner/audit.log` 负责。
- **真实执行链**：`pkexec /usr/libexec/kylin-cleaner-helper <白名单动作> [参数] --execute`，由 `/usr/share/polkit-1/actions/org.kylin.cleaner.policy` 授权；Helper 以 root 校验白名单，当前动作集为 `drop-caches`、`systemd-{start,stop,enable,disable}`、`trash-path`、`trash-paths`、`apt-remove`、`migrate`、`sigchld`、`terminate-process`、`restore-snapshot`，全部固定参数、绝不接收任意 shell 命令，**不带 `--execute` 即 DRY-RUN**。用户级可逆动作（XDG 启动项覆盖、用户目录文件移入 XDG 回收站、只读修复评估）由 `crates/gui/src/executor.rs` 在当前用户态完成，无需提权。
- **Helper 发现与失败分类**（修复「内存释放报错」「系统Helper未安装」）：`resolve_helper()` 返回 `(路径, HelperSource)`，依次取 `KYLIN_CLEANER_HELPER`（受限开发验证模式，直接执行）、已安装的 `/usr/libexec/kylin-cleaner-helper`、**与 GUI 同目录的构建产物**；后两者经 `pkexec` 提权，未安装专属策略时由 polkit 默认 exec 规则弹管理员授权窗口，用户输入密码即可真实执行，**源码直接运行不再被「系统 Helper 未安装」阻塞**。三者皆无才给中文 Toast 并在回滚中心详情附安装命令，不再让 pkexec 抛英文 `Error accessing ... No such file or directory`(rc=127)。非零退出由 `classify_helper_failure()` 分为「Helper 未安装/不可执行」「polkit 授权取消」「保护名单或权限拦截」「其它失败」四类。授权窗口需人工输密码，故 `wait_output()` 以 180 秒超时 + `kill` 兜底，`busy-hint` 在需要 pkexec 时显示「若弹出管理员授权窗口，请输入密码后继续」，避免 Loading 无限挂起或误判卡死。正式固定安装可执行 `sudo bash scripts/install_helper.sh`（图形环境亦可 `pkexec bash /绝对路径/clean/scripts/install_helper.sh`，pkexec 会切换工作目录故须绝对路径），安装 Helper、polkit 策略、desktop/图标并创建日志与备份目录；装后走 `auth_admin_keep` 可缓存授权。已在本机实测安装成功并以 `pkexec /usr/libexec/kylin-cleaner-helper drop-caches 1 --execute` 端到端执行（rc=0，审计日志有 `helper EXEC drop-caches level=1`）。
- **drop-caches 健壮性**：Helper 先固定调用 `sync`，写 `/proc/sys/vm/drop_caches` 失败改为 `deny()` 友好拒绝并写审计（原 `.expect()` 会 panic 输出 Rust 栈信息）；级别仍只允许 1/2/3。
- **备份与回滚**：变更前在 `/var/backups/kylin-cleaner/<ts>/` 生成 `manifest.tsv` 与状态快照（`*.state` / `dpkg-status.txt`）；回滚中心选中记录点「立即回滚」，调用 `restore-snapshot latest --execute` 按 manifest 逆序恢复；用户目录文件也可从 XDG 回收站还原。跨设备搬家保留源观察，绝不静默删源。
- **调试开关**：`KYLIN_CLEANER_ROLLBACK=1` 直达中心、`KYLIN_CLEANER_FILL_OPS=N` 填充演示记录核验上限与滚动、`KYLIN_CLEANER_EXEC=1` 触发一次安全只读执行、`KYLIN_CLEANER_HELPER=<本地 Helper 路径>` + `KYLIN_CLEANER_DEV_LOCAL=1` 进入受限用户态验证模式，配合 `KYLIN_CLEANER_DARK` / `KYLIN_CLEANER_PAGE` / `KYLIN_CLEANER_ALLOW_MULTI` 用于自动化截图。已实机核验亮/暗两套：50/50 计数、列表滚动、选中详情与状态变更均正确，无亮色残留或文字溢出。

---

### 5.11 任务管理器分类（信创适配，参考 Argus 信息架构）

用户要求把任务管理器作为独立分类纳入本工具，并补齐进程、性能、资源、连接等能力。Argus 是 AGPL-3.0 的 Windows 任务管理器（Rust + GPUI Kit），本项目**只参考其信息架构与视觉范式**（顶部概况带 + 迷你曲线 + 可排序表格 + 状态栏），不引入其代码/资源；所有读数改为麒麟 V10 / UOS 的 `/proc`、`/sys` 口径，由 `crates/core/src/taskmgr.rs` 一次性 `sample()` 采集。

**导航**：侧边栏新增「任务管理器」分组（进程 / 性能 / 资源 / 连接 4 页），4 页共用顶部概况带（CPU / 内存 / 磁盘 / 网络 4 张卡，各带最近 60 次采样的迷你曲线柱状图），色值全部走 `AppTheme`，亮暗双主题适配。

**指标口径（依据内核接口，非 Windows 计数）**

| 指标 | 数据源 | 口径 |
|---|---|---|
| CPU 总/每核 | `/proc/stat` | 两次采样 `1 - Δidle/Δtotal`，idle 含 iowait |
| 进程 CPU | `/proc/<pid>/stat` utime+stime | `(Δticks / 100) / Δ秒 × 100`，多核可 >100% |
| 内存 | `/proc/meminfo` | 已用 = MemTotal − MemAvailable；缓存/缓冲/swap 单列 |
| 进程内存 | `/proc/<pid>/status` VmRSS | 常驻集（含共享页，非 Windows 专用工作集） |
| 网络速率 | `/proc/net/dev` | 排除 `lo`，`Δbytes/Δ秒` |
| 磁盘速率 | `/proc/diskstats` | `Δsectors × 512 / Δ秒`，排除 loop/ram |
| 连接 | `/proc/net/{tcp,tcp6,udp,udp6}` + `/proc/<pid>/fd` | inode → `socket:[inode]` 反查所属进程；IPv4 小端 hex、IPv6 4 组小端 hex |
| 温度/频率 | `/sys/class/thermal`、`cpufreq` | 缺失显示「不可用」，不做硬件探测写入 |
| 分区容量 | `df -P -B1` | 排除 tmpfs/devtmpfs |

**4 页功能**：进程页（搜索、按 CPU/内存排序、选中详情含命令行、结束所选/强制结束、自动刷新开关）；性能页（每核心占用条、CPU 频率/温度、内存构成与 swap、磁盘/网络速率、负载与运行时间）；资源页（进程/线程/FD/连接/监听端口总数、FD 占用 Top 8、分区容量进度条）；连接页（协议/本地/远端/状态/PID/进程表、端口筛选、点行选中进程后结束）。

**执行链与边界**：唯一写操作是「结束进程」——`terminate-process <pid> <term|kill>` 经 `executor::run` 走白名单 Helper `terminate-process <pid> <term|kill> --execute`，固定信号（SIGTERM=15 / SIGKILL=9），Helper 二次校验 PID 1、内核线程（ppid=2）、系统保护名单、Helper 自身与 pkexec 提权父进程；**终止进程不可自动回滚，只登记审计与回滚中心**（详情明确写出）。麒麟下「断开单条连接」需内核能力（tcpkill/iptables），本版只做只读定位与结束所属进程，不做破坏性断链。采样线程每 **2 秒**一次（信创机型省资源），仅在任务管理器分类可见**且窗口未隐藏（托盘常驻时休眠）**时才遍历 `/proc`，自动刷新开启时更新属性；`tm_reapply()` 复用 `TM_LAST` 快照供排序/筛选/切页即时重绘；`/etc/passwd` 每次采样只解析一次，进程表限 120 行、连接表限 120 行，**按当前页面按需构建模型**。

**性能（实测，海思 Mali 机型）**：
- **GPU 硬件渲染自启**（`gui/src/gpu.rs`）：Mesa glvnd 默认 ICD 只有 `50_mesa.json`，软渲染 swrast/llvmpipe 每帧全窗口光栅化吃掉约 12% CPU（8 个 llvmpipe 线程）；麒麟自带 Mali Blob（`/usr/lib/aarch64-linux-gnu/mali/libEGL.so.1`）但不注册 glvnd vendor（`__EGL_VENDOR_LIBRARY_FILENAMES` 对其无效），唯一可行方式是 `LD_LIBRARY_PATH` 优先搜索 mali 目录。`main()` 最前置 `gpu::maybe_reexec_with_gpu()`：检测到 mali/maleoon EGL 且本进程未加载时，注入环境变量 `posix_spawn` 重执行自身（`KYLIN_CLEANER_GPU_REEXEC=1` 防递归；子进程异常退出则回退软渲染）。实测任务管理器页全进程 CPU **17.3% → 4.9%（-72%）**，RSS **130.7MB → 88.1MB（-33%）**；界面渲染逐页核验正常。`KYLIN_CLEANER_NO_GPU=1` 可关闭。
- **采样智能停摆**：窗口隐藏到托盘（`WINDOW_SUSPENDED`）或分类不可见（`TM_ACTIVE`）时采样线程 `continue`，常驻后台零采样开销。
- 暂停后恢复采样时，`sample()` 的差分基准（`Prev.instant` / 计数器）按真实 elapsed 归一化，速率口径不因暂停失真；系统级 `/proc/stat`、网络与磁盘计数器单调递增，`saturating_sub` 保证无回退。

**核验**：`KYLIN_CLEANER_PAGE=tm-process|tm-performance|tm-resource|tm-connection` 直达，`KYLIN_CLEANER_TM_SEQ=<秒>` 单实例轮播 4 页用于自动化截图（Wayland 会话下 xdotool 无法操作原生窗口）；`taskmgr::tests` 覆盖 `/proc/<pid>/stat` 括号 comm 解析、IPv4/IPv6 地址转换、TCP 状态映射、CPU 差值、内存口径与首次采样快照。四页与亮暗主题均实机核验。

## 6. 八大功能详细设计

### 6.1 内存释放
- **原理**：`sync` 后向 `/proc/sys/vm/drop_caches` 写入 `1`（PageCache）、`2`（dentries+inodes）、`3`（全部），仅释放**干净的可回收缓存**，不清空脏页、不释放应用匿名内存，**无需写回 0**（一次性触发）。
- **UI 设计**：
  - 仪表盘展示 `MemTotal / MemAvailable / Free / Buffers / Cached / Slab / Swap`（从 `/proc/meminfo` 解析），明确区分"应用实际占用"与"可回收缓存"，避免用户误以为"内存快满了"。
  - 三个分级按钮（仅清页缓存 / 仅清目录项 / 全部），显示预计可回收量，执行前后对比。
  - 提示：这是应急手段，不建议做成定时任务；频繁 swap 应查内存泄漏或考虑启用 zram（借鉴 `kylin-perf-optimizer`：约物理内存一半的 zram，优先级高于磁盘 swap）。
- **风险**：低（不丢数据），但短期因重新读盘会降速；需 root（pkexec）。

### 6.2 僵尸进程处理（重点：纠正技术认知）
- **事实**：状态为 `Z`（defunct）的进程已经退出，只保留 `/proc/<pid>/stat` 中的退出码等元数据，**任何 `kill -9` 对僵尸进程本身都无效**。占用的是 PID 表项，不占实际内存。
- **正确处置逻辑**：
  1. 扫描 `/proc/<pid>/stat` 中 `state == 'Z'`，解析 `pid / ppid / comm / uid`，聚合展示父进程信息。
  2. **一级（安全）**：向父进程发送 `SIGCHLD`，唤醒其 `waitpid()` 回收；多数情况立即生效。
  3. **二级（谨慎）**：若父进程非关键、非 KYSEC 防杀列表内、且用户确认，则终止父进程（僵尸被 PID 1=systemd 收养并回收）；UI 必须明确警告"终止父进程可能导致该程序未保存数据丢失"。
  4. **三级（提示）**：若父进程是 PID 1 或受 KYSEC `ppro` 保护，仅给出诊断报告与建议（重启对应服务/联系厂商），不强行操作。
  5. 附带"高内存/高 CPU 用户进程"清单（区分于僵尸），供用户主动结束，并默认保护系统关键进程。
- **界面三步交互（已实现）**：①「重新扫描」调用 `process::scan_zombies()` 刷新 `ZombieRow` 可勾选列表并重置勾选；②「全选 / 全不选 / 逐行复选框」经 `set_zombie_selection()` / `toggle_zombie()` 更新模型与已选计数，`policy::is_protected_parent()` 命中或父进程为 PID 1 的条目自动置灰；③「结束所选进程」把选中项按 ppid 去重后生成 `ExecKind::Batch` 的 `sigchld` 动作批量执行，结果汇总为一条回滚中心记录。总览的僵尸建议不再单独执行，改为跳到僵尸页引导勾选。
- **KYSEC 联动**：读取 `kysec_get ppro -l` 标记受保护进程，禁止清理并说明原因。

### 6.3 清理大文件与系统垃圾
- **扫描引擎**：优先直接依赖 `czkawka_core`（MIT，已验证麒麟 V10 可用），获得大文件 Top-N、重复文件、空目录、临时文件、磁盘占用 treemap；对其未覆盖的国产系统特有路径补充规则：
  - 用户缓存：`~/.cache`、`~/.config/*/Cache`、`~/.local/share/Trash`
  - 系统日志：`/var/log`、`journalctl --disk-usage`（支持按容量/时间 vacuum）
  - 包缓存：`/var/cache/apt/archives`、`apt clean`
  - 麒麟/UOS 特有：UKUI/DDE 缩略图与日志、磐石快照、玲珑应用缓存（按发行版探测后启用）
- **安全策略**：
  - 风险三级：`低风险`（可重建缓存、包缓存、回收站）默认勾选；`需确认`（应用日志、用户目录大文件）默认不勾选；`高风险`（`/usr`、`/var/lib/dpkg`、系统快照）默认锁定并说明原因。
  - 系统关键路径前缀黑名单 + 硬链接/正在被打开的文件检测（`lsof` 或 `/proc/*/fd`），避免误删。
  - 普通文件走 freedesktop 回收站可还原；系统级清理先备份。

### 6.4 清理不常用软件
- **数据来源**：
  - `dpkg-query -W -f='${Package}\t${Status}\t${Installed-Size}\t${Section}\t${Description}\n'` 获取已安装包与体积
  - `apt-mark showauto` 区分自动依赖（可被 `--autoremove` 安全清理）
  - `/var/log/apt/history.log*` 与 dpkg 日志推断安装时间；`atime` 仅作弱参考（`relatime` 下不可靠，UI 标注"参考"）
  - `/var/lib/dpkg/info/<pkg>.list` 计算实际文件占用、`dpkg -S` 查归属
- **"不常用"判定**：按安装时间久 + 无近期访问 + 非系统关键 + 体积大排序，给出"建议清理"清单，用户可自行勾选，不自动判定删除。
- **卸载计划（参考 VineUninstaller）**：展示 `apt purge --autoremove` 的完整预演（含将一并移除的依赖、保留/删除配置文件选项），确认后执行，并清理残留配置与图标缓存。
- **保护名单**：`kylin-*`、`uos-*`、`ukui-*`、`dde-*`、`libc6`、`systemd`、`dpkg`、`apt`、`linux-image-*`、KYSEC 相关包等一律不可卸载。

### 6.5 deb 包安装与 libc 版本不匹配修复（核心亮点）
- **诊断引擎（自研 Rust）**：
  1. 解析 ELF（用 `goblin` 或 `object` crate）读取 `.gnu.version_r` / `.dynsym`，提取所需 `GLIBC_x.y` 符号版本集合；对 deb 包用 `ar` + `tar`/`zstd` 解出 `data.tar.*` 与 `control`（Debian 包格式，解压分析后仅展示，不执行任何脚本）。
  2. 读取系统 `/lib/<arch>/libc.so.6` 提供的最大 GLIBC 版本，输出精确差异：如"需 `GLIBC_2.34`，本系统最高 `GLIBC_2.31`，缺失符号 `pthread_once@GLIBC_2.34` 等 3 个"。
  3. 结合 `apt-cache policy <pkg>` 与麒麟/UOS 源，列出与当前 glibc 匹配的可用版本。
- **分级修复路径（按安全性排序，UI 引导用户选择）**：

| 级别 | 方案 | 说明 | 风险 |
|---|---|---|---|
| A（推荐） | 安装匹配本系统的 deb 版本 / 降级 | 优先 `apt install ./pkg.deb` 由 apt 自动解依赖，而不是 `dpkg -i` 硬装；从麒麟官方源或厂商适配包获取 | 低 |
| B | 私有 libc 隔离 | 为应用单独准备兼容 libc 与 `patchelf --set-rpath` / `--set-interpreter`，不污染系统 | 中，需逐个依赖验证 |
| C | 容器 / Flatpak / AppImage 隔离运行 | 用高版本 glibc 的运行环境封装应用 | 低~中，体积较大 |
| D（实验性） | `polyfill-glibc` 降低 ELF 版本需求 | UOS 社区实证可用于个别库（如 libcef.so→2.28），但作者停更、有失败率、可能破坏二进制 | 高，仅兜底并需备份原文件 |
| ⛔ 红线 | 升级/替换系统 `libc6` | **绝对禁止**：glibc 是系统基石，就地升级或强行覆盖会导致全系统命令崩溃无法启动 | 极高，工具硬性拦截 |

- **deb 安装事务**：安装前用 `apt-get install -s`（模拟）展示依赖变更与潜在冲突，记录 `dpkg --get-selections` 快照与 `/etc` 相关配置备份，执行失败可一键回滚；遇 KYSEC 执行管控拦截时提示用 `kysec_set exectl` 白名单或安全中心认证，不自动关闭安全策略。

### 6.6 启动项清理与设置（新增）
- **目标**：把麒麟 V10 / UOS 分散在多套机制里的开机与登录自启项统一到一张清单，支持查看来源、启用/禁用、**新增/编辑启动项**、开机耗时分析、状态快照与一键恢复。对应麒麟「开始菜单 → 控制面板 → 开机启动」与 systemd 服务的图形化管理。

- **纳管来源（六类，实测与官方文档一致）**：

| 来源 | 路径 / 命令 | 作用域 | 启用/禁用方式 | 是否需 root |
|---|---|---|---|---|
| 用户级 XDG autostart | `~/.config/autostart/*.desktop` | 当前用户会话 | 修改 `Hidden=true` / `X-GNOME-Autostart-enabled=false` 或增删文件 | 否 |
| 系统级 XDG autostart | `/etc/xdg/autostart/*.desktop` | 所有用户会话 | **用户级同名 `.desktop` + `Hidden=true` 覆盖**（不改系统文件） | 否（覆盖方式） |
| systemd 用户级 | `~/.config/systemd/user/*.service`、`.timer` | 当前用户 | `systemctl --user enable/disable`（D-Bus 用户总线） | 否 |
| systemd 系统级（仅自启态） | `/etc/systemd/system/`、`/lib/systemd/system/` | 全系统开机 | `systemctl enable/disable`（D-Bus 系统总线）；**运行态的开启/关闭见 §6.7** | 是（pkexec） |
| rc.local | `/etc/rc.local`（V10 SP1 默认无此文件，需启用 `rc-local.service`） | 全系统开机 | 备份后注释/恢复行 | 是（pkexec） |
| crontab @reboot | 用户 `crontab -l` / `sudo crontab -l` | 用户或系统 | 备份后注释/恢复对应行 | 系统级需 pkexec |

- **关键技术点**：
  1. **可逆禁用优先于删除（XDG 覆盖机制）**：遵循 XDG Autostart Spec，禁用 `/etc/xdg/autostart/` 中的系统项时，在 `~/.config/autostart/` 写入同名 `.desktop` 并置 `Hidden=true`，用户级优先级高于系统级且无需 root、不会被系统更新覆盖；恢复只需删除该覆盖文件。同样支持 `X-GNOME-Autostart-enabled=false` 以兼容 UKUI/GNOME 面板显示。
  2. **D-Bus 集成（参考 `GuillaumeGomez/systemd-manager`）**：经 `org.freedesktop.systemd1.Manager` 的 `ListUnits`/`EnableUnitFiles`/`DisableUnitFiles`/`StartUnit`/`StopUnit` 操作 systemd，配合 `systemd-analyze blame` 与 `systemd-analyze critical-chain` 展示开机耗时。禁用前保存 `is-enabled` 状态快照，支持一键回滚；**`mask` 操作默认禁用**（易造成服务无法启动且难以排查）。
  3. **"冗余/建议清理"判定**：综合「启动耗时 + 启用状态 + 来源（用户新增/第三方优先）+ 是否与已装软件关联（复用 `packages.rs`）+ 是否重复注册（同一应用在 XDG 与 systemd 双份）」排序建议，不自动禁用；区分"开机阶段耗时（boot）"与"登录会话耗时（login）"。
  4. **启动项"设置"能力**：支持添加自定义 `.desktop`（名称、Exec 绝对路径、终端/隐藏、仅当前用户或系统级）与 systemd 用户级 service 模板；校验 `Exec`/`ExecStart` 绝对路径与文件执行权限，规避麒麟文档中常见的"脚本无绝对路径或 `chmod 755 .desktop` 被拒绝加载"坑（`.desktop` 权限应为 `644`）。

- **UI 设计**：按来源分组的可排序列表（名称 / 来源标签 / 启用开关 / 预计耗时条 / 风险标记），搜索过滤、批量禁用、添加/编辑对话框、开机耗时 Top 榜、变更前后对比与"恢复上次状态"按钮。

- **保护名单（默认锁定，禁止禁用）**：`kysec-*`、`ksc-*`（麒麟安全中心/防护）、`kylin-activation-*`、`kylin-device-daemon`、`fcitx-autostart`、`gnome-keyring-*`、`systemd-*`、`dbus`、`udisks2`、`accounts-daemon` 等系统与安全关键项；UI 标明"系统关键项，不建议修改"，KYSEC `ppro` 受保护进程同样提示。

- **权限与风险**：用户级 XDG 覆盖、用户级 systemd 无需提权，可直接执行；系统级 systemd 服务、`/etc/rc.local`、系统 crontab 经 pkexec Helper 白名单执行并先备份原文件。风险主要为"禁用必要服务导致功能异常"，通过保护名单 + 状态快照 + 一键恢复 + 审计日志兜底。

### 6.7 系统服务管理（新增：单独开启/关闭系统服务）
- **与 §6.6 的分工**：§6.6 管「开机/登录会不会自动起来」（自启态 + 各类自启来源），本节管「系统级 systemd 服务当前正在运行还是停止」以及两者的独立控制。用户诉求的"系统启动的服务单独管理、可以关闭、开启"落在此模块，提供独立页面，不混在启动项列表里。
- **两个正交维度（UI 必须分列、分别确认）**：

| 维度 | 操作 | 生效时机 | 对应 D-Bus / 命令 |
|---|---|---|---|
| 运行态 | `start` / `stop` / `restart` / `reload` / `try-restart` | 立即生效，重启后按自启态恢复 | `StartUnit` / `StopUnit` / `RestartUnit` / `ReloadUnit` |
| 自启态 | `enable` / `disable` | 下次开机生效，不影响当前运行 | `EnableUnitFiles` / `DisableUnitFiles` |

  典型组合：「临时停止但不改开机」= `stop`；「永久关闭开机自启且当前也停」= `disable` + `stop`；「恢复」= `enable` + `start`。禁用 `mask` 默认关闭（与 §6.6 一致）。

- **信息展示（参考 `systemd-manager` / `systemd-manager-tui`）**：
  - 服务清单来自 `org.freedesktop.systemd1.Manager.ListUnits`，按 `.service` 过滤，展示 名称 / `ActiveState`(active/inactive/failed) / `SubState`(running/dead/exited) / `UnitFileState`(enabled/disabled/static) / 描述 / 内存 CPU 占用（经 cgroup `/sys/fs/cgroup/.../memory.current` 读取）。
  - 选中后展示：unit 文件来源与内容、`systemctl list-dependencies --reverse`（**谁依赖它**，停止前必须提示受影响服务）、`journalctl -u <unit> --no-pager -n 200` 最近日志（便于排查 failed 服务）、启动耗时。
  - 搜索/筛选：仅看运行中、仅看开机自启、仅看 failed、按内存/CPU 排序、按麒麟/第三方来源分组。
- **交互与安全**：
  - 所有变更经 pkexec Helper 调用 `org.freedesktop.systemd1` 系统总线（固定方法名 + 参数白名单，禁止任意 `systemctl` 字符串拼接）；变更前保存 `is-active` + `is-enabled` 状态快照，提供「恢复本次变更」与审计日志。
  - **保护名单（默认锁定，禁止 stop/disable）**：`systemd-journald.service`、`dbus.service`、`systemd-udevd.service`、`polkit.service`、`accounts-daemon.service`、`NetworkManager.service`、`udisks2.service`、`kylin-*`、`ksc-*`、`kysec-*`、`com.kylin.*` 等系统与安全关键服务；KYSEC `ppro` 受保护进程同样提示。
  - 停止高风险服务前二次确认，明确提示"依赖此服务的其他单元将受影响""部分服务被依赖拉起时会自动重启"；`failed` 服务提供"查看日志 / 重启服务"快捷入口。
- **权限与风险**：全部系统级操作需 pkexec 授权；主要风险是误停关键服务导致桌面/网络/安全功能异常，通过保护名单 + 反向依赖提示 + 状态快照 + 一键恢复 + 审计日志兜底。

### 6.8 文件/目录搬家（新增：迁移到其他硬盘/挂载点）
- **目标场景**：系统盘 `/`（本机 sdd3，107G）空间紧张时，把大目录（如 `~/Downloads`、`~/Videos`、`/opt/<app>`、虚拟机镜像、应用数据）迁到数据盘 `/data`（sdd5，274G 可用）、备份分区 `/backup`（sdd4，52.8G，默认 `noauto`）或外接移动硬盘/U 盘/NAS 挂载点；可与 §6.3「大文件扫描」联动——扫描结果可直接选「搬家到目标盘」作为"不删除但释放系统盘"的替代处置。
- **目标发现与挂载向导（`migrate/mounts.rs`）**：
  - 解析 `lsblk -J` / `findmnt -J` / `/etc/fstab`，列出所有块设备与挂载点：设备名、UUID、LABEL、FSTYPE、总容量/已用/可用、是否只读、是否系统盘、`noauto` 状态；UI 以"目标盘卡片"呈现可用空间。
  - 未挂载分区或外接盘：普通用户经 `udisksctl mount -b <device>` / `udisksctl unmount`（polkit 授权，本机已预装 2.8.4）；需要开机自动挂载时，由 Helper 备份 `/etc/fstab` 后用 `UUID=` 追加条目（避免设备名漂移），再 `mount -a` 验证；卸载前检测目标是否被占用。
- **迁移引擎与关键判定（`migrate/copy.rs`）**：
  1. **同设备 vs 跨设备**：比较源与目标的 `stat().st_dev`；相同则用 `rename(2)` 原子秒搬（零拷贝，瞬时完成）；不同则走"复制 + 校验 + 删源"流程。
  2. **复制**：优先固定参数调用本机预装 `rsync -aHAX --info=progress2 --checksum --partial`（保留权限/属主/时间戳/硬链接/ACL/xattr，支持断点续传与校验），UI 解析进度显示速度、已拷贝量、剩余时间、文件数；未来可替换为自研 Rust 内核（借鉴 `sy`/`ssync` 的 xxHash3/BLAKE3 校验、COW reflink 同 FS 加速、并行传输）。
  3. **空间与冲突预检**：目标可用空间 ≥ 源实际占用 + 5% 安全余量；检测目标同名文件并让用户选「跳过 / 覆盖 / 自动重命名」；识别目标 FS 限制（vfat/exfat/ntfs 单文件 4GB、大小写不敏感冲突、非法字符、不支持 xattr/软链接）并提前告警。
  4. **占用检测**：`lsof +D <src>` / 扫描 `/proc/*/fd`，若源目录含正在被打开的文件（如运行中的程序数据、被加载的 `.so`），提示先关闭程序或联动 §6.7 停止对应服务，禁止强制搬走活动文件。
- **路径连续性（关键设计，`migrate/continuity.rs`）**：目录搬走后原路径消失会导致应用/快捷方式失效，UI 提供三选一并由用户确认：
  - **符号链接（推荐，用户级可完成）**：在原路径创建指向新位置的 symlink，对绝大多数程序透明；适合用户目录、应用数据目录。
  - **bind mount（需 root + fstab 持久化）**：本机 `/home`、`/root` 即为 `/data/home`、`/data/root` 的 bind mount 实例，兼容性最好（部分程序/沙箱不跟随 symlink），需 Helper 写 fstab 并 `mount --bind`。
  - **仅数据搬家（不建链接）**：适合视频、归档、下载等无程序引用的纯数据，或用户自行更新路径。
- **安全红线与回滚**：
  - **先复制 → 完整性校验（大小 + 校验和）→ 观察期 → 再删源**：默认复制校验完成后**保留源**，列入"待确认清理"清单（或保留 N 天/移入回收站），用户确认新位置可用后再手动删源；任何一步失败绝不删除源，严禁边搬边删。
  - 搬家前生成 `manifest`（JSON：源/目标路径、设备 UUID、文件数、字节数、校验和、链接或 mount 方式），存于 `/var/backups/kylin-cleaner/<ts>/`；**一键回滚** = 删除 symlink / 卸载 bind mount 并清理 fstab 条目 → 将目标按 manifest 反向搬回原路径。
  - **保护名单**：禁止整目录搬迁 `/usr`、`/bin`、`/sbin`、`/lib*`、`/etc`、`/boot`、`/boot/efi`、`/proc`、`/sys`、`/dev`、`/var/lib/dpkg`、`/var/lib/apt` 等系统根路径；仅放开用户目录、`/opt`、`/data` 及用户显式选择的非保护路径，系统级目录需管理员确认。
- **权限与风险**：用户自有目录之间搬家、创建用户级 symlink、经 udisksctl 挂载外接盘无需 root；系统路径搬家、bind mount、fstab 修改经 pkexec Helper。风险为"中断/校验失败导致数据不完整""破坏路径导致应用异常""大小写不敏感 FS 丢文件"，通过先复制后校验再删源、manifest 回滚、FS 预检、保护名单兜底。

---

## 7. 打包、构建、分发与多架构适配

**交付形态矩阵**：同时产出 `.deb`（主推：政企装机 / 软件商店 / 完整提权功能）与 `.AppImage`（辅助：免安装绿色试用 / 跨发行版分发），以及源码与 CLI 二进制。

### 7.1 统一构建基线（两种包共用）
| 项目 | 方案 |
|---|---|
| 构建基线 | 在 `ubuntu:18.04` 或麒麟 V10 服务器版容器（glibc 2.28）内构建，保证兼容桌面 V10 (2.31) 与服务器 V10 (2.28)；**遵循"在最低版本 glibc 上编译"原则** |
| 目标架构 | x86_64、aarch64、loongarch64（麒麟 V10 SP3 2403 已支持龙芯）；mips64el 按需 |
| CI 门禁 | ① 校验构建容器 `glibc == 2.28`；② `objdump -T` / `readelf -V` 审计全部产物的最高 GLIBC 符号版本 ≤ 2.28；③ 禁止出现 `webkit2gtk-4.1` / `libsoup-3.0` 依赖；④ 在麒麟 V10 SP1(aarch64) 与服务器 V10 SP3(x86_64) 实机冒烟测试 |
| 许可合规 | 核心自研 MIT；复用 `czkawka_core`(MIT)；不使用 `glibc-all-in-one`（非商用许可）；**Slint 选 Royalty-free 许可（闭源桌面免费，仅 `AboutSlint` 署名）或 GPLv3（开源）**，无强制商业费用；若回退 GTK3 亦为 LGPL，均可合规 |

### 7.2 `.deb` 包（主推交付形态）
- **目录结构**：`/usr/bin/kylin-cleaner`（GUI）、`/usr/bin/kylin-cleaner-cli`、`/usr/libexec/kylin-cleaner-helper`（root Helper，仅 pkexec 可调）、`/usr/share/polkit-1/actions/org.kylin.cleaner.policy`、`/usr/share/applications/kylin-cleaner.desktop`、图标与语言包、`/usr/share/doc/kylin-cleaner/` 免责声明。
- **依赖声明**：Slint 为纯 Rust 原生渲染，**不再依赖 `libgtk-3-0` / `libwebkit2gtk`**；`Depends` 仅声明系统自带的 `libfontconfig1`、`libfreetype6`、`zlib1g` 及图形栈（`libx11-6` / `libwayland-client0` / `libgl1` 或软件渲染器），依赖面更窄、跨麒麟/UOS 版本更稳；`rsync`、`udisks2`、`lsof` 作为 `Recommends`（预装即可用固定参数调用，缺失时降级为自研 Rust 复制/挂载逻辑）。
- **安装脚本**：`postinst` 刷新 desktop 数据库与图标缓存、校验 Helper 权限为 `0755 root:root`；`prerm` 不清用户数据，仅停辅助服务；适配麒麟软件商店与 UOS 应用商店的上架规范（签名、RK/龙芯多架构、分类与图标）。
- **优势**：唯一能完整交付「pkexec 提权 Helper + polkit 策略 + 系统服务/启动项/挂载管理」的形态，适合政企统一装机与内网分发。

### 7.3 `.AppImage` 包（免安装 / 跨发行版分发）
- **构建方式**：在 glibc 2.28 构建容器内用 `appimagetool` + `AppDir` 打包（Slint 无需 `linuxdeploy` 的 GTK/Qt 插件，打包更简单），产出 `KylinCleaner-<ver>-<arch>.AppImage`；`ARCH` 覆盖 `x86_64 / aarch64`，loongarch64 视 AppImage runtime 支持情况提供"解压即用的绿色目录"兜底。
- **打包内容**：只打包应用自身二进制与 Slint 渲染器及私有 Rust 依赖；**不依赖宿主 GTK3/WebKit**，因此 AppImage 在麒麟 V10 与 UOS 上界面观感完全一致（自带 Fluent/Material 风格）、体积可控（数 MB 级）；内部附 `AppRun` 启动脚本与 `.desktop`、图标。
- **麒麟 / UOS 兼容性关键坑（实测资料印证）**：
  1. **FUSE 缺失**：麒麟 V10 与 UOS V20 常不预装 `libfuse.so.2` / 未加载 `fuse` 内核模块，双击报 `error loading libfuse.so.2` 或 `Failed to mount AppImage`。**对策**：`AppRun` 与 `.desktop` 默认优先尝试 `./xxx.AppImage --appimage-extract-and-run`（解压到临时目录运行，绕过 FUSE，国产系统实测兼容性最好）；同时提供 `--appimage-extract` 生成的绿色目录，并在帮助页给出 `sudo apt install libfuse2 && sudo modprobe fuse` 引导，**不自动改动系统内核模块**。
  2. **执行管控**：UOS 首次运行弹「未验证来源→信任并启动」，麒麟 KYSEC `exctl` 可能拦截外来二进制；启动前只读检测 `getstatus`，给出合规白名单/信任指引，附 `sha256sum` 供校验，绝不自动关闭安全策略。
  3. **权限与架构**：`chmod +x` 为硬性前提；`AppRun` 先校验 `uname -m` 与包架构一致，避免 `Exec format error`。
- **提权能力的现实约束与对策**：AppImage 是单文件、无安装路径，无法自动安装 root Helper 与 polkit 策略。因此 AppImage 版默认以**普通用户态运行**（只读体检、内存/缓存、用户目录清理、用户级启动项、用户目录搬家、deb/libc 诊断）；凡需 pkexec 的系统级操作，UI 明确提示"请安装 `.deb` 版以启用完整管理功能"，或提供一键导入 Helper 的引导。**结论：`.deb` 为完整功能主形态，`.AppImage` 为免安装体验/分发补充形态。**

### 7.4 分发与版本策略
| 渠道 | 形态 | 说明 |
|---|---|---|
| 政企内网 / 统一装机 | `.deb`（x86_64/aarch64/loongarch64） | 完整功能，签名 + 离线依赖自检 |
| 麒麟 / UOS 应用商店 | `.deb` | 按商店规范提交、适配 RK/龙芯与亮暗主题 |
| 绿色试用 / 跨发行版 | `.AppImage` + 绿色目录 | 免安装、不写系统，含 `--appimage-extract-and-run` 兜底 |
| 运维/自动化 | CLI 二进制 | 与 GUI 共用 `core`，`--json / --dry-run / --plan` |

---

## 8. 风险清单与红线

| 风险 | 缓解措施 |
|---|---|
| 误删用户/系统文件 | 黑名单 + 风险分级 + 默认 dry-run + 回收站/备份 + 二次确认 + 审计日志 |
| 提权被滥用 | pkexec + 白名单 Helper + 固定参数执行 + polkit 限定管理员组 |
| 破坏 glibc 导致系统不可用 | 硬性禁止替换系统 libc6；仅提供诊断与隔离/匹配版本方案，安装前模拟+快照 |
| 僵尸进程处理伤及父进程 | 先 SIGCHLD，再谨慎终止父进程并明确警告；KYSEC 防杀与 PID 1 一律不碰 |
| KYSEC 执行管控拦截新装二进制 | 只读检测 `getstatus`，给出合规白名单/认证指引，不自动关闭安全模块 |
| 清理缓存短期降速 | UI 明确说明 buff/cache 属可回收内存，不作为定时任务推荐 |
| 不常用软件误判 | 仅排序建议、不自动删除；保护系统元包清单 |
| 禁用关键启动项导致系统/安全功能异常 | 系统关键项与 KYSEC 相关服务保护名单 + 默认锁定；XDG 用可逆覆盖、systemd 用 `disable` 且禁 `mask`；变更前保存状态快照、支持一键恢复 + 审计日志 |
| 误停关键系统服务导致桌面/网络/安全异常 | 运行态与自启态分离确认；保护名单默认锁定 `dbus`/`systemd-journald`/`NetworkManager`/`kylin-*`/`ksc-*` 等；停止前展示反向依赖受影响单元；状态快照 + 一键恢复 + 审计日志 |
| 文件/目录搬家丢数据或路径失效 | "先复制→校验→观察期→再删源"红线，默认保留源；manifest 映射表 + 一键回滚；symlink/bind mount 保持路径连续性；目标 FS 限制与空间预检；占用检测与系统根路径保护名单 |
| AppImage 在麒麟/UOS 因 FUSE/KYSEC 无法运行 | 默认 `--appimage-extract-and-run` 绕过 `libfuse.so.2` 缺失 + 绿色目录兜底；只读检测 KYSEC 并给出合规信任指引 + sha256 校验；主推 `.deb` 承担完整提权功能 |

---

## 9. 开发路线图

| 阶段 | 周期 | 交付内容 | 验收标准 |
|---|---|---|---|
| **P0 基线验证 + UI 原型 + 框架门禁** | 1~2 周 | **Slint 垂直切片实测（中文 IME、候选框定位、读屏、FemtoVG/软件渲染对比）**、可点击高保真 UI 原型（首页仪表盘 + 计划预览弹窗 + 侧边栏框架）、pkexec Helper 原型、容器 glibc 2.28 构建链、ELF 符号门禁脚本 | 五项门禁在麒麟 V10 SP1 (aarch64) 全部通过并锁定 Slint（不通过则回退 GTK3）；产物 GLIBC ≤ 2.28；原型经用户评审确认 |
| **P1 核心框架 + UI 骨架 + 磁盘分析** | 3~4 周 | core/cli 骨架、§5 信息架构与主题适配落地、统一执行流水线、大文件/重复文件/缓存清理、回收站与备份 | CLI 可完成扫描→计划→dry-run→清理→回滚；GUI 可完成一键体检→预览→清理→撤销 |
| **P2 内存与进程** | 2~3 周 | 内存构成可视化仪表盘与 drop_caches、zram 可选启用、僵尸进程诊断与分级处置、KYSEC 检测 | 僵尸进程可诊断并安全回收，不误伤受保护进程；界面通俗呈现内存构成 |
| **P3 启动项与服务管理** | 3~4 周 | ① XDG/systemd/rc.local/crontab Provider 聚合、开机耗时分析、可逆禁用、自定义启动项添加/编辑；② 系统服务 D-Bus 运行态/自启态**双列独立开关**、依赖与 journal 查看、保护名单；状态快照恢复 | 可统一列出本机 6 类来源并可逆禁用/恢复；可安全独立开启/关闭系统服务，不误伤 KYSEC 服务 |
| **P4 文件/目录搬家** | 2~3 周 | 挂载拓扑解析与 udisksctl 挂载向导、同设备 rename / 跨设备 rsync 复制校验、symlink/bind mount 路径连续性、manifest 与一键回滚、双栏拖拽 UI 与进度反馈 | 可把大目录从 `/` 迁到 `/data` 或外接盘，路径不失效、中断不丢源、可一键回滚 |
| **P5 软件与 deb 修复** | 3~4 周 | dpkg/apt 分析、卸载计划、ELF GLIBC 诊断、deb 模拟安装与回滚、修复路径引导与可视化诊断报告 | 能准确报出缺失 GLIBC 符号并给出匹配版本方案 |
| **P6 UI 打磨 + 双形态打包** | 3 周 | 完成 §5 全部可视化交互、风险分级与日志/回滚中心、亮暗主题兼容；产出 `.deb` 与 `.AppImage`（含 `--appimage-extract-and-run` 兜底） | 交互友好、无需命令行即可完成全部八大功能；两种包均可在麒麟 V10 安装/运行 |
| **P7 多机型适配与发布** | 2 周 | 麒麟桌面/服务器、UOS/deepin 多机型测试（含 UKUI/DDE 亮暗主题与 AppImage FUSE/KYSEC 兼容），多架构 CI，文档与免责声明 | x86_64/aarch64/loongarch64 均通过冒烟测试，UI 验收标准达标 |

### 9.1 P0 落地实现成果（2026-12-27，本机麒麟 V10 SP1 实测）

已在工作区搭建完整 Rust workspace 并编译运行通过，作为 P1~P7 的功能底座：

```
Cargo.toml                       # workspace: core / cli / gui / helper
crates/core/src/                 # env, memory, process, scanner, packages, autostart,
                                 # services, mounts, deb_doctor, policy, plan
crates/gui/ui/app.slint          # Slint 1.19 声明式 UI：仪表盘 + 8 模块 + 计划预览弹窗
crates/gui/src/main.rs           # core ↔ Slint 桥接（后台线程扫描 + invoke_from_event_loop）
crates/cli/src/main.rs           # 同源 core 的只读 CLI（report/--json/elf/deb 等）
crates/helper/src/main.rs        # pkexec 白名单 root Helper（固定参数 + 保护名单 + 审计）
packaging/                       # desktop、polkit 策略、deb control、ELF 符号门禁脚本
scripts/build_deb.sh             # 一键编译 + 门禁 + 打包 .deb
dist/kylin-cleaner_0.1.0_arm64.deb  # 已构建产物
```

**P0 三项关键实测发现（已固化进构建方案）**：
1. **无 root 也能编译 Slint**：本机只有运行时 `libfontconfig1`、缺 `pkg-config` 与 `libfontconfig1-dev` 且 sudo 需密码。通过合并 `i-slint-common/fontconfig-dlopen` + `yeslogic-fontconfig-sys/dlopen` 两个 feature，运行时用 `dlopen` 加载系统 `libfontconfig.so.1`，**完全绕开 pkg-config 与 -dev 头文件**；Slint 1.19 的 `include_modules!()` 需由 `build.rs` 经 `slint_build::compile` 注入 `SLINT_INCLUDE_GENERATED`。此路径已在麒麟 V10 SP1 原生编译运行成功。
2. **GLIBC 门禁真实生效**：本机 glibc 2.31 编译出的最高符号需求为 `GLIBC_2.30`，在 2.28 基线门禁下正确判定 FAIL、在 2.31 基线判定 PASS；证明正式跨版本发布必须在 glibc 2.28 容器内构建（本机产物仅适用于 V10 SP1 桌面版）。
3. **自研 ELF 诊断已验证**：纯 Rust 解析 ELF64 `DT_VERNEED`/`.gnu.version_r`，对 `/bin/ls` 准确报出 `aarch64 / GLIBC_2.17 / 兼容 2.31`。

**本机真实体检基线**：内存 7.57 GiB（应用 5.59 GiB / 可回收 1.68 GiB）、僵尸进程 2 个、可清理缓存 2.2 GiB、XDG 启动项 80 项、系统服务 190 项、软件包 2095 个、挂载点 7 个（含 `/data` 275G 可用、`/backup` 52.8G `noauto` 未挂载）；KYSEC `enabled(softmode)` 只读检测。GUI 已在本机 UKUI 桌面实际启动、截图核验中文清晰无乱码、卡片与内存堆叠条布局正常。

**P0 尚未覆盖、留待 P1~P7**：真实执行层（备份/回滚/rsync/D-Bus 实操）、中文 IME 实际键入候选框与读屏验证、系统级 systemd/rc.local/crontab 启动项 Provider、AppImage 打包、glibc 2.28 构建容器。

---

## 10. 待确认事项（启动开发前）

1. **优先适配机型**：先做麒麟 V10 桌面 SP1 (aarch64，即当前开发机) 还是服务器 V10 SP3 (x86_64)？建议以桌面版为主、服务器版 CLI 兼容。
2. **是否允许 zram / sysctl 等系统级调优**：属于"优化"而非"清理"，建议做成独立可选模块，默认关闭。
3. **libc 修复的目标场景**：是"给特定第三方软件装兼容 deb/降级包"，还是"修复已安装软件的 GLIBC 缺失"？两者 UI 入口不同，建议都覆盖但以诊断引导为主。
4. **发行与授权**：内部工具（闭源商用）还是开源发布？决定 Slint 采用 Royalty-free 许可（闭源免费、需 `AboutSlint` 署名）还是 GPLv3（开源）——两者均无需付费，但需提前确定。
5. **是否需要离线运行**：政企内网常见，建议所有诊断与规则本地化，不强制联网。
6. **启动项管理深度**：是否允许修改系统级 systemd 服务与 `/etc/xdg/autostart`（本机实测系统级 XDG 数十项、enabled 服务 96 个 unit 文件）？建议默认仅放开用户级 + XDG 可逆覆盖，系统级服务需管理员确认后启用，并强制保护名单。
7. **系统服务管理默认策略**：是否允许 `stop`/`disable` 系统级服务？建议默认允许但强制保护名单 + 反向依赖提示 + 状态快照，禁用 `mask`；是否需要在停止前自动提示"依赖它的服务"并二次确认（推荐开启）。
8. **文件搬家默认行为**：目录迁移后原路径默认采用「符号链接」还是「仅数据搬家不建链接」？源目录在校验完成后是「默认保留待手动确认删除」还是「移入回收站」？建议默认 symlink + 保留源，以最大程度降低误操作风险；是否允许写 `/etc/fstab` 做开机自动挂载与 bind mount（需管理员确认）。
9. **UI 视觉与交互风格**：偏好「Slint Fluent/Material 现代卡片风格（推荐，观感统一、亮暗主题与自定义自由，跟随本方案首选）」还是「与 UKUI/DDE 系统控件 100% 原生一致（则选 GTK3 兜底方案）」？首页是否需要「一键体检」总览（推荐）？是否需要高保真可点击原型先评审？
10. **分发形态优先级**：`.deb`（完整提权功能，主推）与 `.AppImage`（免安装绿色分发）是否都需要，还是先只做 `.deb`？若两者都要，AppImage 可接受的权限边界（仅普通用户态、系统级操作引导安装 .deb）是否认可？
11. **UI 框架最终确认**：是否认可「Slint 1.19 首选 + P0 五项门禁（中文 IME/候选框/渲染/读屏/glibc）+ GTK3 兼容兜底」的决策？
