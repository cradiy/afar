# Afar

[English](README.md) | 简体中文

Afar 是一个支持 XWayland 的 Linux Wayland 合成器与窗口管理器，围绕**键盘优先的高效操作、完整的键鼠与触控可达性、解耦的外部桌面壳层（Shell）集成，以及面向 AI Agent 与 GUI 自动化的隔离工作空间（Agent Spaces）**构建。

## 核心亮点

- **多布局窗口管理**：支持横向滚动分栏（含分栏标签页与预设列宽）、主从平铺与自由浮动，同时提供单窗口浮动覆盖、置顶、交互式分屏吸附选择器、窗口切换器、全览视图以及编号工作区（`1..=9`）。
- **隔离的 Agent 工作空间**：提供具备独立输出、独立输入与独立剪贴板的无头虚拟工作空间，让 AI Agent 与 GUI 测试可以启动应用、输入文本、发送组合键、滚动并截图，全程不抢占桌面焦点或污染剪贴板。
- **实时预览与人工接管**：随时按需查看或接入任意 Agent Space——支持角落画中画预览（`preview`）、全屏只读观察（`observe`）与共享/独占交互接管（`takeover`），按 `Super+Shift+Escape` 即可随时退出。
- **现代桌面视觉**：原生圆角、焦点光环、窗口阴影、服务端标题栏、流畅过渡动画与合成器背景模糊。
- **KDL 配置与内置控制**：简洁的 KDL 配置与热重载能力，搭配 JSON 控制接口与 `afar-ctl` 命令行工具，方便脚本编写与桌面自动化。
- **模块化 Shell 与广泛兼容**：可搭配外部 Wayland 面板、Dock 与启动器运行，内置 `GlobalShortcuts` 与 `ScreenCast` 桌面门户后端，支持通过 XWayland 运行 X11 应用，并支持嵌套与原生直驱双模式。

## 项目目标

- **键盘高效、鼠标触控同样完整易用**：让所有窗口、工作区与布局操作都能通过可组合快捷键快速触发，同时保留完整的标题栏控件、边缘拖拽与触控板手势体验。
- **核心、布局与 Shell 清晰解耦**：保持合成器核心生命周期与安全策略独立，不绑死在单一布局流派或特定的桌面 Shell UI 框架上。
- **将人机协同与 Agent 自动化作为一等能力**：把无干扰的隔离运行环境与可随时预览/接管的交互视图做进合成器原语，替代脆弱的切窗脚本与屏幕抓取方案。
- **长期规划方向** *(尚未实现的开放设计)*：多显示器工作区切换策略、基于 IPC 认证的会话解锁协议，以及与语言无关的进程外布局/规则插件接口。

## 快速开始

### 构建

```sh
cargo build --release --workspace
```

### 本地全局安装

以当前用户编译并安装到系统标准位置（可执行文件至 `/usr/local/bin`，Wayland 会话入口、XDG 门户与 D-Bus 服务至 `/usr/share`，让系统登录界面与桌面服务直接识别；写入系统目录时自动通过 `sudo` 申请权限），并自动生成经 `afar --check-config` 校验通过的初始启动配置 `~/.config/afar/config.kdl`（自动包含会话环境同步及本机已安装的终端 `Super+Return` / 启动器 `Super+D` 快捷键；若已有配置则完整保留）：

```sh
just install
# 或直接运行脚本：
./scripts/install.sh
```

显式控制会话入口 XWayland 选项或后续卸载：

```sh
just install-xwayland
just uninstall
```

运行 `just --list` 查看全部任务，或 `./scripts/install.sh --help` 查看 `--prefix`、`--bindir`、`--datadir`、`--sessiondir`、`--destdir`、`--no-init-config` 与 `--dry-run` 等选项。

### 运行

在现有 Wayland 会话中嵌套启动，或直接运行于 DRM/KMS：

```sh
afar [--config <PATH>] [--xwayland]
```

查看默认配置或校验配置文件：

```sh
afar --print-default-config
afar --check-config [--config <PATH>]
```

### 使用 `afar-ctl` 控制运行中的会话

```sh
# 查询会话状态并实时订阅桌面变更事件
afar-ctl state
afar-ctl watch

# 切换交互工作区并调整输出缩放
afar-ctl command space.switch --slot 2
afar-ctl output scale --name <OUTPUT> --scale 1.5

# 创建并操作隔离的 Agent Space
afar-ctl agent create --name qa --width 1280 --height 720
afar-ctl agent spawn --space s2 -- foot
afar-ctl agent type --space s2 --text "ls -la\n"
afar-ctl agent combo --space s2 --keys Ctrl+Shift+t
afar-ctl agent screenshot --space s2 --output capture.png --advance-frame
afar-ctl agent preview --space s2
afar-ctl agent destroy --space s2
```

## 文档导航

- [架构设计（Architecture）](docs/zh-CN/architecture.md) — 系统边界、状态所有权与已实现的 Wayland/XWayland 协议基线
- [配置、控制协议与布局（Configuration, Control, and Layouts）](docs/zh-CN/configuration-control-layouts.md) — KDL 2 配置规范、`afar-control` v1 协议、内置布局策略及未实现扩展提案
- [Agent 隔离工作空间（Agent Spaces）](docs/zh-CN/agent-spaces.md) — AI 隔离工作空间架构、人机预览/接管语义及控制 API 完整说明
- [外部 Shell 集成规范（Shell Integration）](docs/zh-CN/shell-integration.md) — 面向外部桌面壳层的 Wayland、`afar-control` 与 `xdg-desktop-portal` 集成契约
- [工程约束（Constraints）](docs/zh-CN/constraints.md) — Afar 开发的工程纪律、安全边界与验证准则
- [AI Agent Skill（供 AI 使用）](skills/afar/SKILL.md) — 面向 AI Agent 的标准 Skill 指令与参考，用于安全操作 Afar 与隔离 Agent Spaces

## 许可证

Afar 基于 [MIT 许可证](LICENSE) 开源。
