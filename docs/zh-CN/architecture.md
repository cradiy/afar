# 架构设计（Architecture）

[English](../architecture.md) | 简体中文

## 状态与目的

本文档说明 Afar 当前在五个 Cargo 工作区 crate（`afar-core`、`afar`、`afar-control`、`afar-protocols` 与 `afar-portal`）中已实现的架构与运行时边界。

Afar 是一个支持可选 XWayland 兼容层的 Linux Wayland 合成器与窗口管理器。它采用键盘优先的交互模型，同时确保所有窗口与桌面壳层操作均可通过指针和触控输入完整触达。布局选择不会绑定或限制其余合成器架构。

本文档确立模块职责、所有权不变量与架构边界。具体的协议契约与 Schema 分别规范于 [配置、控制协议与布局](configuration-control-layouts.md)、[外部 Shell 集成规范](shell-integration.md) 与 [Agent 隔离工作空间](agent-spaces.md)；工程治理与协议变更审批规则见 [工程约束](constraints.md)。

## 系统边界

```mermaid
flowchart TB
    Clients["Wayland 应用"] --> Core
    XClients["X11 应用"] --> XW["XWayland 与 XWM 集成"]
    XW --> Core
    Input["键盘、指针、触控与数位板"] --> Core
    Policy["交互策略、布局、快捷键与工作空间"] <-->|"内部类型化操作"| Core
    Ctrl["afar-control v1 服务与 afar-ctl"] <-->|"基于 Unix Socket 的按行 JSON"| Policy
    Agent["Agent Space 运行时（隔离输出与 Seat）"] <-->|"虚拟输出、隔离 Seat、agent-N.sock"| Core
    Shell["外部桌面 Shell"] <-->|"Wayland 与 afar-control v1"| Core
    Portal["Portal 后端（GlobalShortcuts 与 afar-portal）"] <-->|"D-Bus 与标准 Wayland"| Core
    Core["合成器核心与权威桌面状态（afar-core）"] --> Scene["场景、外观效果与渲染"]
    Scene --> Backend["输出与呈现后端（嵌套 / DRM）"]
```

核心状态管理、内置策略与布局、场景合成、控制服务及显示后端运行在合成器进程（`afar` + `afar-core`）内。外部桌面 Shell 作为独立 Wayland 客户端进程运行。XWayland 作为按需启动的受管子服务由合成器集成层管理。`ScreenCast` D-Bus 请求由伴随进程 `afar-portal` 通过标准 Wayland 捕获协议与 PipeWire 处理。

| 区域 | 职责 | 禁止拥有 |
| --- | --- | --- |
| Backend（后端） | 会话/设备访问、输出发现、物理输入事件、渲染与呈现资源 | 工作空间或布局策略 |
| Protocol integration（协议集成） | Wayland 对象、请求校验、待提交/已提交协议状态 | 第二套桌面窗口模型 |
| Desktop state（桌面状态） | 窗口身份与生命周期、空间归属、焦点、堆叠、输出分配 | Shell 组件 UI 状态 |
| Interaction policy（交互策略） | 布局状态、导航决策、按键模式、配置项与工作区切换 | 原始客户端协议资源或安全权威 |
| Command handling（命令分发） | 解析意图与目标、鉴权、应用操作并报告结果 | 为不同调用方重复实现窗口操作 |
| Scene and effects（场景与效果） | 视觉合成、损伤区域、裁剪、标题栏、背景模糊、动画采样与命中测试变换 | 独立的逻辑窗口所有权 |
| Agent Spaces（隔离空间） | 独立虚拟输出、隔离的 Wayland Seat/Socket、离屏截屏、查看/接管叠层与生命周期回收 | 直接篡改交互式桌面焦点或剪贴板 |
| XWayland 集成 | X 服务生命周期与 X 窗口管理器职责，并翻译为核心操作 | 平行独立的工作区/焦点系统 |
| Shell 与 Portals | 面板、Dock、启动器、通知 UI 与 D-Bus 桌面门户服务 | 权威桌面状态或直接硬件设备访问 |

## 工作区结构与协议基线

Cargo 工作区包含五个成员 crate：

- `crates/afar-core`：Wayland 显示服务器（`WaylandServer`）、状态/窗口/空间生命周期、输入/焦点/抓取路由、场景合成（Pixman 与 GLES 外观/模糊渲染器）、DRM/libinput/libseat/Winit 后端支持、XWayland/XWM 集成以及 Agent Space 运行时。
- `crates/afar`：主合成器可执行文件（`afar`）、KDL 2 配置加载器与原子热重载所有者、内置布局/导航策略、`afar-control` v1 服务端、非阻塞应用启动器工作线程，以及 `org.freedesktop.impl.portal.GlobalShortcuts` 后端。
- `crates/afar-control`：共享的 `afar-control` v1 协议分帧/命令/客户端库，以及 `afar-ctl` 命令行工具。
- `crates/afar-protocols`：由 `wayland-scanner` 生成的 Wayland 协议绑定（`appmenu`、`afar-appmenu-v1`、`afar-always-on-top-v1`、`afar-backdrop-v1`、`xdg-session-management-v1`、`hyprland-focus-grab-v1`、`hyprland-global-shortcuts-v1`）。
- `crates/afar-portal`：独立的 `org.freedesktop.impl.portal.ScreenCast` 服务，将标准 Wayland 屏幕捕获桥接至 PipeWire 流。

### 后端模式与渲染

Afar 基于 Smithay 构建块配合自研桌面状态、场景合成与策略代码运行于两种执行环境：

- **嵌套 Wayland（Nested）**：通过 Winit Wayland 后端运行于现有 Wayland 会话内，用于隔离开发与测试。物理设备与最终屏幕合成由宿主合成器掌控。
- **独立直驱显示（Standalone Direct Display）**：基于 DRM/KMS、GBM、udev、libseat 与 libinput 直接管理硬件显示输出与物理输入设备。

两种环境共享完全一致的桌面模型、场景图与策略实现。不支持 X11 合成器宿主后端。

渲染同时支持 Pixman 软件合成与 GLES 硬件渲染（包括圆角、焦点光环、阴影、服务端标题栏、成组过渡动画，以及 GLES 后端支持下的多级 Dual-Kawase 桌面背景模糊与可组合液态玻璃光学折射背景）。多 GPU 同步、色彩管理与直接扫描输出（direct scanout）在未完成硬件专项验证前不对外宣称支持。

### 已实现的 Wayland 与 XWayland 协议基线

`WaylandServer` 按客户端连接边界隔离并暴露标准协议：

- **核心表面与 Shell**：`wl_compositor`、`wl_subcompositor`、`wl_shm`、`wl_output`、`wl_seat`、`xdg-shell`、`zwlr_layer_shell_v1`、`xdg-decoration`、`xdg-dialog`、`xdg-foreign`、`xdg-activation`、`xdg-session-management-v1`、`zwlr_foreign_toplevel_management_v1`、`xdg_toplevel_icon_v1`、`xdg_toplevel_tag_v1`、KDE `org_kde_kwin_appmenu`（及 Afar 作用域下的 appmenu / always-on-top 集成绑定）。
- **输入与文本**：键盘/指针/触控 Seat、`ext_transient_seat_v1`、`zwp_text_input_v3`、`zwp_text_input_v1`、`zwp_input_method_v2`、`zwp_virtual_keyboard_v1`、`zwlr_virtual_pointer_v1`、`zwp_pointer_constraints_v1`、`zwp_relative_pointer_v1`、`wp_pointer_warp_v1`、`zwp_pointer_gestures_v1`、`zwp_tablet_v2`、`zwp_keyboard_shortcuts_inhibit_v1`、`zwp_input_timestamps_v1`、`hyprland_focus_grab_v1`、`hyprland_global_shortcuts_v1`。
- **会话、空闲、效果与呈现**：`ext_session_lock_v1`、`ext_idle_notify_v1`、`kde_idle`、`wp_security_context_v1`、`ext_background_effect_manager_v1`、`afar_backdrop_manager_v1`、`wp_color_management_v1`（v2，已验证 sRGB 子集：`perceptual`、`parametric`、`srgb` 原色、`gamma22` 传递函数）、`wp_color_representation_v1`（`premultiplied_electrical` + `identity`/`full`）、`wp_viewporter`、`wp_fractional_scale_v1`、`wp_presentation`、`wp_commit_timing_v1`、`wp_fifo_v1`、`zwp_linux_dmabuf_v1`、`wp_linux_drm_syncobj_v1`。
- **屏幕捕获与输出管理**：`zwlr_screencopy_manager_v1`、`ext_image_copy_capture_manager_v1`、`zwlr_export_dmabuf_manager_v1`、`zwlr_output_management_v1`、`zwlr_output_power_management_v1`、`zwlr_gamma_control_manager_v1`。
- **选区剪贴板与系统提示音**：`wl_data_device`、`zwp_primary_selection_v1`、`xdg_system_bell_v1`。

每个客户端的 Surface 身份通过后端 `ObjectId`（保留客户端归属与对象代数以防御数字 ID 复用）进行索引，而不使用裸数字协议 ID。

## 状态所有权

合成器事件循环是权威桌面状态的唯一写入者。协议分发、输入事件、后端通知、配置候选与控制请求均在清晰的事件循环边界内完成状态切换。异步工作线程（配置文件重载准备、子进程启动）在后台线程准备结果，绝不直接修改存活窗口或发布独立的权威快照。

| 状态 | 所有者 | 关键区分 |
| --- | --- | --- |
| 客户端 Surface 与角色状态 | 协议集成层 | 存在协议对象不代表窗口已完成映射 |
| 受管窗口身份与映射状态 | 桌面状态 | 取消映射（unmap）与销毁（destroy）是独立的状态转换 |
| 空间归属与输出关系 | 桌面状态 | 显示器硬件身份不等同于工作空间身份 |
| 键盘焦点、指针焦点、抓取与文本输入焦点 | 核心输入状态 | 各类关联焦点不可坍缩为单一变量 |
| 布局顺序、分栏宽度、主区比例、浮动几何与滚动偏移 | 内置布局策略 | 策略布局状态与客户端缓冲区尺寸相互独立 |
| 当前已接受的位置与堆叠顺序 | 桌面状态 | 合成器请求的几何矩形可能不同于客户端已提交内容 |
| 损伤区域、渲染资源与呈现追踪 | 场景与后端 | 完成 CPU/GPU 提交不等于完成显示呈现 |
| 启动器查询、任务栏、Dock 目标 UI 与组件状态 | 外部 Shell | Shell 重连后可完全重建 |
| 合成器配置与修订版本号 | 配置所有者 | 设置界面通过 KDL/重载请求提交变更，而非直接修改实时策略 |

逻辑桌面变更会在向订阅方发布 `desktop.changed` 批次之前统一更新所有权、焦点与布局放置状态。客户端的 configure 确认、缓冲区提交与实际显示呈现保持异步，事件循环绝不阻塞等待客户端完成缩放重绘。

## 窗口与表面

窗口生命周期明确区分创建、初始配置、映射、缓冲区更新、取消映射、重新映射、最小化（自身独立最小化 vs 祖先继承隐藏）以及销毁。客户端可在任意阶段断开连接；清理逻辑由对应关系的持有者负责，绝不依赖客户端发来优雅关闭序列。

对于原生 Wayland 客户端，Afar 严格遵循 `xdg-shell` 的 configure / acknowledge / commit 时序，并区分逻辑窗口几何（window geometry）与 Surface 缓冲区尺度。Toplevel、对话框/瞬态窗口、Subsurface、Popup 与 Layer-Shell 表面各自遵循清晰的放置、堆叠、焦点及模态抓取规则。

## 输入与命令

输入处理在分发任意事件前会显式求值会话锁状态、Seat 激活状态、抓取状态、全局快捷键、按键绑定组合与文本输入状态：

- 已被绑定或快捷键消费的按下事件会跟踪按键所有权直至释放，确保焦点切换、快捷键抑制或配置热更新期间不会向应用泄漏孤立的释放事件或造成修饰键卡死。
- 来自键盘绑定、指针动作、Shell Dock 交互及 `afar-control` 请求的离散桌面操作共享同一条类型化命令分发路径（`Action` 与策略执行器）。
- 连续的交互式移动与缩放走直接类型化路径，不在每次指针移动事件上执行 IPC 序列化或字符串解析。
- 进程启动（`spawn-at-startup`、`app.spawn`、`agent.spawn`）在异步启动工作线程上执行，绝不阻塞输入分发或帧回调调度。

## 空间与布局

Afar 将空间明确划分为两个独立池：

1. **交互工作空间（`SpaceKind::Interactive`）**：带槽位（`1..=9`）的用户工作区，通过 `space.switch` / `space.step`（`Super+1..9`、`Super+Page_Up` / `Super+Page_Down`、`window.move_to_space`）切换。切换工作区会完整保留各空间的布局状态与焦点，并干净地隐藏非当前空间的交互窗口。
2. **Agent 隔离空间（`SpaceKind::Agent`）**：无头虚拟工作空间，拥有隔离的虚拟输出、独立 `wl_seat`（启用合成器内置 `zwp_text_input_v3`）、独立剪贴板/主选区作用域、专用 Unix Wayland Socket、离屏 PNG 捕获以及明确的人工查看/接管模式。详见 [agent-spaces.md](agent-spaces.md)。

内置交互式布局策略运行于合成器进程内：

- `scrolling`（默认）：横向滚动分栏布局，支持预设列宽循环、合并/拆分分栏、分栏标签页（tabbed columns）、视口居中及聚焦自动滚入视口。
- `master-stack`：主从分割平铺布局，支持可配置的 `master-ratio` 与间距。
- `floating`：自由放置的逻辑几何，支持方向导航/循环切换焦点、分屏吸附选择器、边缘贴靠最大化以及键鼠移动与缩放。

窗口可独立设置浮动覆盖（`window.toggle_floating`、`window.set_floating`）与置顶覆盖，而不与最大化或全屏状态混淆。工作区任意嵌套、多显示器独立工作区切换语义、进程外第三方布局以及跨重启会话恢复仍属于未决的开放设计议题。

## XWayland

XWayland 作为可选的受管子 X 服务器运行（`--xwayland`）。XWM 集成层将 X11 窗口生命周期、激活、瞬态堆叠、窗口提示（hints）与几何请求转换为 Afar 核心窗口模型，并将 override-redirect 窗口与受管布局窗口区分处理。若 XWayland 意外退出，原生 Wayland 客户端仍可正常受管且相互隔离。

X11 边界内的剪贴板共享与输入按兼容路径单独隔离；共享同一个 XWayland 服务器的 X11 客户端之间不具备原生 Wayland 客户端级别的隔离性，且 X11/XIM 输入法桥接仍需独立于原生 `zwp_text_input_v3` 的验收。当前 Agent Spaces 不为其内部启动独立的 XWayland 实例。

## Shell、Portal 与控制集成

外部桌面 Shell 以普通 Wayland 客户端身份连入，同时连接 `afar-control` v1 Unix Socket（详见 [shell-integration.md](shell-integration.md)）。即使外部 Shell 退出或重启，合成器仍可完整运行，Shell 重连时通过 `events.subscribe` 原子重建投影模型。

桌面门户集成使用标准 `xdg-desktop-portal` 接口：

- `org.freedesktop.impl.portal.GlobalShortcuts` 运行在 `afar` 内，与 KDL 按键绑定和 `shortcuts.*` RPC 共享同一解析器与优先级仲裁引擎。
- `org.freedesktop.impl.portal.ScreenCast` 由 `afar-portal` 提供，基于标准 Wayland 捕获协议与 PipeWire 输出媒体流。

通知展示、音频/网络/电源设置界面与锁屏认证 UI 均位于合成器核心之外；`ext_session_lock_v1` 安全锁边界严格由 `afar-core` 强制执行。

## 配置、自动化与扩展

- **配置管理**：由 `crates/afar` 中的 KDL 2 配置所有者负责启动校验、目录监听、原子候选切换及 `config.check` / `config.reload` / `config.get` / `config.apply`。
- **控制协议（`v: 1`）**：监听于 `$XDG_RUNTIME_DIR/afar-<session>/control.sock`，供同用户自动化脚本、`afar-ctl`、外部 Shell 与 Agent Space 驱动使用。详见 [configuration-control-layouts.md](configuration-control-layouts.md)。
- **待定扩展提案**：与语言无关的进程外布局/规则/命令提供方插件协议，以及经认证的会话解锁 IPC 仍属于未实现提案，需待独立线缆契约确认后再行实现。

## 开放架构决策

以下能力仍属于未解决的架构设计主题，不属于当前已实现范围：

| 决策项 | 影响范围 / 依赖前提 |
| --- | --- |
| 多输出空间策略 | 多显示器独立切换 vs 统一工作区切换，以及热插拔/拔除后的窗口迁移规则 |
| 空间嵌套与窗口组 | 任意层级空间嵌套以及跨合成器重启的持久化会话恢复 |
| 会话解锁认证协议 | Token / PAM 认证解锁对应的 IPC Schema 与认证服务握手契约 |
| 进程外插件提供方协议 | 进程外布局/规则插件的线缆 Schema、注册机制、执行预算与状态提交握手 |
| X11/XIM 输入法桥接 | 端到端 X11 文本输入法组合验收 |
| 硬件与性能基线 | 直驱多屏基准测试、显式同步/VRR/色彩管理与 direct scanout 硬件实测验证 |
