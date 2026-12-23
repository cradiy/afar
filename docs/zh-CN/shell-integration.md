# 外部 Shell 集成规范（Shell Integration）

[English](../shell-integration.md) | 简体中文

## 状态与范围

本文档规范 Afar 合成器与外部桌面壳层（Shell）之间通过标准 Wayland 协议、`afar-control` v1 与 D-Bus 桌面门户交互的外部边界。合成器核心不依赖任何特定 UI 工具包；任何标准的外部 Wayland 客户端均可依照本规范集成面板、Dock、启动器与系统界面。

本文档仅定义 Afar 已实现的 Surface 角色约束、视觉效果协议、控制接口与 Portal 契约；Shell 组件内部的 UI 排版、应用索引与系统守护进程逻辑均属于外部 Shell 自身实现。

## 职责边界

| 所属方 | 职责 |
| --- | --- |
| Afar | 受管窗口生命周期、焦点与抓取、输入路由、布局计算、输出状态、Layer 摆放与工作区空间预留、会话锁强制力以及控制服务器 |
| 外部 Shell | 面板、任务栏/Dock、应用启动器、组件显隐与切换、应用发现与图标、界面外观与桌面服务 UI |
| 客户端 Wayland 工具层 | 标准 Wayland 连接、Surface 角色建立、configure/ack/commit 时序、帧调度、输出缩放及键鼠/文本输入集成 |
| 系统/会话服务 | 锁屏认证 UI、音频、网络、电源与通知等独立系统服务 |

外部 Shell 通过既有控制命令驱动窗口操作，不实现第二套窗口管理器、不直接篡改合成器状态，也不依赖截屏像素反推布局状态。即使外部 Shell 进程意外退出或尚未启动，Afar 本身也必须保持完全可操作状态。

外部 Shell 代码与依赖完全独立于 Afar 仓库，不得依赖 `afar-core` 或合成器私有模块。控制线缆协议为与语言无关的按行 JSON（Rust 客户端也可选择复用 `afar-control`）。

## 进程启动与连接接入

外部 Shell 与输入法通过常规 Wayland 监听套接字接入，无需私有文件描述符、专用启动参数或凭 `app_id` 获取特权。原生客户端可绑定标准桌面与输入法协议，包括 `zwlr_layer_shell_v1`（v5）。

Afar 的 KDL 配置支持在启动阶段运行多个程序：

```kdl
spawn-at-startup "shell-executable" "--argument"
spawn-at-startup "input-method-executable"
```

每条启动命令按字面参数数组执行，不经过 Shell 展开；命令在首个显示输出就绪后（若启用 `--xwayland` 则等待 XWayland 就绪后）仅执行一次，热重载与显示器热插拔不会重复拉起。

由合成器启动的进程会收到 `WAYLAND_DISPLAY`（主会话套接字）与 `AFAR_CONTROL_SOCKET`（控制端点）；`WAYLAND_SOCKET` 会被清除，并在脱离任何控制终端的独立新会话中运行，`stdin`、`stdout` 与 `stderr` 均重定向至 `/dev/null`；若启用 XWayland，同时附带 `DISPLAY` 与 `XAUTHORITY`。

无论客户端由谁启动，输入法排他性、虚拟键盘归属、焦点仲裁与会话锁强制力均由核心统一实施，没有任何进程启动特权豁免。

## 外部 Shell 表面结构建议

外部 Shell 通常以单一进程维护面板、任务栏/Dock、启动器与独立设置窗的表面，将内部逻辑拆分为：

- Wayland 客户端角色与生命周期集成；
- `afar-control` I/O 与投影桌面模型维护；
- 异步应用列表发现与启动准备；
- UI 组件绘制与用户动作提交。

阻塞 IPC 读写、文件系统扫描与 D-Bus 服务调用不得停留在 UI 渲染线程中；每次 `desktop.changed` 事件批次应整体原子应用至投影模型后再刷新界面。

## Wayland Surface 职责规范

Shell 表面完全走标准 Wayland 协议，不引入 Afar 私有表面角色扩展：

| 组件 | 建议 Surface 行为 |
| --- | --- |
| 面板 / Dock | Layer Shell `top` 层；锚定到屏幕边缘与左右/上下两边；请求的自动分配维度填 `0`；默认 `keyboard_interactivity = none` |
| 启动器 | Layer Shell `overlay` 层；`exclusive_zone = 0`；仅在模态交互可见期间请求 `exclusive` 键盘焦点 |
| 壁纸 | Layer Shell `background` 层；零独占预留、无键盘焦点、空输入区域 |
| 设置窗口 | 普通 `xdg-shell` toplevel 窗口，遵守常规窗口管理与焦点规则 |

面板厚度与 `exclusive_zone` 使用桌面逻辑单位，由 Layer Shell 直接声明保留区域；切勿在 Afar 布局 `padding` 中重复扣减相同边距。Afar 的窗口最大化仅使用扣除 Layer 预留后的工作区，真全屏覆盖完整输出。

场景堆叠顺序规则：

- 被动 `top` 层表面（无焦点或交互抓取时）位于已提交的可见全屏窗口之下；`overlay` 层位于全屏窗口之上。
- 当 `top` 层表面获得排他键盘交互权、键盘焦点或处于活跃弹出抓取期间，该表面及其 Popup 会临时升至全屏之上，失去焦点后恢复被动层级。
- 渲染、点击/触控命中测试与层级排序保持严格一致；完全被遮挡的面板不再接收 frame 回调，现有输入抓取仍维持正常生命周期。
- 严格管理输入区域：隐藏后的启动器必须及时撤销地图/清空输入拦截，禁止残留透明输入遮罩阻挡桌面点击；菜单必须使用标准 Layer Shell popup 关联，避免产生污染任务栏的伪顶层窗口。

## 桌面背景模糊

桌面背景模糊是合成器内置渲染能力；客户端侧的背景效果仅能采样其自身表面内部内容，无法越界读取背后其他应用或桌面像素。

Afar 实现标准 `ext_background_effect_manager_v1`（v1），**不实现** `org_kde_kwin_blur_manager`。需要背景模糊的外部客户端须绑定标准扩展。在基于 GLES 渲染器的嵌套或直驱会话中，能力事件就绪后模糊即生效（Pixman 软件渲染器不提供模糊）；图形设备重置或热插拔期间会先撤销能力再于重建后恢复，且会保留客户端此前提交的模糊区域。

对每个需要背景模糊的已映射表面：

1. 绑定 `ext_background_effect_manager_v1` 并通过 `get_background_effect` 创建效果对象。
2. 在表面局部逻辑坐标系下构造 `wl_region` 并通过 `set_blur_region` 提交（初始区域为空；请按真实圆角与遮罩形状裁剪区域，用区域相减挖空非模糊孔洞）。
3. 提交 `wl_surface` 使挂起区域生效；设置为 `null` 区域或销毁效果对象即可关闭模糊。

Layer 表面、受管顶层窗口、Popup 与 Subsurface 均可独立请求模糊（遵循表面树局部坐标与同步子表面提交语义）。Afar 仅采样请求表面下方场景内容，支持对单表面内多独立圆角胶囊（如顶栏多枚胶囊）自动反推独立圆角 SDF 遮罩，使用缓存多级 Dual-Kawase 金字塔（`1/2 → 1/4 → 1/2`，大模糊半径自适应叠加 `1/8`）执行无回读 GPU 模糊，并在窗口关闭淡出或会话锁切换时自动裁剪与隔离。客户端仍负责管理单表面内各元素之间的混合与半透明底色。

对于需要自定义跨窗口光学材质（液态玻璃弯曲边缘折射、对称 RGB 色散、高清边缘+磨砂中心双纹理混合、四角独立半径与超椭圆连续圆角、鲜活度/亮度/对比度/着色、方向性顶光泽与底边焦散、微粒噪声）的 Shell 或客户端，Afar 额外提供纯 MIT 协议 `afar_backdrop_manager_v1`（v1）：通过 `create_region` 复用描述符配置所需光学参数，经 `afar_backdrop_surface_v1.add_region` 按值快照挂载（单表面上限 32 个，随 `wl_surface.commit` 原子替换，优先于 `ext-background-effect-v1` 且清空后自动回退），能力位掩码与 GLES 渲染器生命周期同步广播。

## 通知归属

桌面通知投递属于独立通知守护进程或外部 Shell 组件，经由会话 D-Bus 实现 `org.freedesktop.Notifications` 规范；通知正文不经由 Afar 控制协议流转。通知弹窗可通过标准 Layer Shell 定位，但被动通知不应请求排他键盘焦点或占用工作区空间，并在会话锁屏时被核心场景屏蔽。

## 既有控制协议契约

Shell 应严格按照环境变量 `AFAR_CONTROL_SOCKET` 连接当前实例，当显式给出地址时切勿自行扫描运行目录误连其他实例。

协议运行于 Unix 流套接字，采用按行分隔的 UTF-8 JSON（协议版本 `v: 1`）。既有分帧与缓冲上限为：请求帧 64 KiB、响应/事件帧 1 MiB、单个订阅连接排队输出 4 MiB。

建议维护两条连接或清晰分离角色：

1. 使用一条专用订阅连接先发 `hello`，再调用 `events.subscribe` 原子获取初始快照并持续读取后续 `desktop.changed` 事件（切勿分开调用 `state.get` 与 `events.subscribe`，以免两者之间产生状态空隙）。
2. 使用另一条请求连接执行命令（`command.execute`、`shell.set_dock_targets`、`switcher.*`、`config.*`、`output.set_scale`），避免被慢消费者事件流阻塞按钮操作。

快照与窗口记录包含：

- 快照顶层：`revision`、`windows`（仅交互空间窗口，已排除 Agent Space 窗口）、`focused_window`、`outputs`、`focused_output`、`active`、`locked`、`active_space`、`agent_view`、`spaces` 与 `configuration`。
- 窗口记录：`id`、`space`、`backend`（`wayland` | `xwayland`）、`x11_window_id`、`title`、`app_id`、`parent`、`output`、`minimized`、`minimized_requested`、`always_on_top`、`app_menu`（KDE AppMenu v2 的 D-Bus 服务地址或 `null`）、`geometry`、`mode`（`normal` | `maximized` | `fullscreen`）与 `pending`。

`desktop.changed` 支持变更类型：`window.upsert`、`window.remove`、`order.changed`、`focus.changed`、`outputs.changed`、`focused_output.changed`、`session.changed`、`spaces.changed`、`configuration.changed` 与 `configuration.finished`。

- 修订号为十进制字符串且须连续递增；发生断连、版本号断档或解析错误时，丢弃不完整状态并重新建立 `events.subscribe` 同步快照。
- 事件读取应当运行在独立 I/O 线程并配备退出唤醒，切勿阻塞 UI 主线程，也不必为保持空闲订阅而轮询心跳。

### 任务栏操作、Dock 目标与外部切换器

- 点击任务栏按钮恢复最小化窗口时，应显式传参 `target` 调用 `window.set_minimized` 与 `window.focus`，不要隐式回退到当前聚焦窗口。
- 交互工作区归属（`space`、`spaces`、`active_space`）已包含在快照与 `spaces.changed` 中；单个窗口当前是否处于布局浮动覆盖及应用图标仍不在控制快照内，Shell 不应通过窗口矩形去猜测布局归属。
- `shell.set_dock_targets`：上报逻辑坐标下的窗口或 `app_id` 目标矩形（`output?`、`windows?`、`apps?`，每连接合计上限 256 项），用于驱动最小化/恢复动画终点对齐。
- `switcher.set_presenter` 与 `switcher.action`：外部 Shell 可声明接管窗口切换器 UI，并通过确认/取消操作驱动切换选择。
- 除常规窗口与布局动作外，Shell 还可调用 `space.switch`、`space.step`、`window.move_to_space`、`config.get`、`config.apply`、`config.check`、`config.reload` 与 `output.set_scale`。

### 应用启动

应用列表发现、展示名称检索与 `.desktop` 解析属于外部 Shell。触发启动时直接通过 `app.spawn` 提交已解析的字面参数数组（不带 `target`），严禁将参数拼成 Shell 命令行字符串或硬编码终端程序。

### 运行时全局快捷键

任意控制连接均可通过 `shortcuts.register`（`{"id", "trigger"}`）、`shortcuts.unregister` 与 `shortcuts.check` 注册或查询全局快捷键。绑定归属注册连接，连接断开即自动释放；每连接上限 64 个、会话上限 256 个。

事件帧使用 `shortcut.activated`、`shortcut.deactivated`（含单调毫秒时间戳字符串）以及当 KDL 热重载引入按键冲突时发送的 `shortcut.revoked`（`reason: "configuration_conflict"`）。系统锁屏、Seat 失活或快捷键抑制期间不触发激活，但仍保留原有绑定占坑。

### 标准 XDG Desktop Portals（`GlobalShortcuts` 与 `ScreenCast`）

Afar 提供两个内置桌面门户后端：

- **`GlobalShortcuts`**（`org.freedesktop.impl.portal.desktop.afar`，v1）：运行于 `afar` 主进程内，与 KDL 绑定和 `shortcuts.*` RPC 共享解析、冲突检测与优先级仲裁。
- **`ScreenCast`**（`org.freedesktop.impl.portal.desktop.afar.screencast`，由 `afar-portal` 提供）：基于标准 Wayland 屏幕捕获协议将画面输出至 PipeWire 流，并支持通过 `--access-backend` 对接外部 Shell 提供的授权选择器界面。

打包桌面会话时，将 `data/afar.portal` 与 `data/afar-screencast.portal` 安装至 `$datadir/xdg-desktop-portal/portals/`，将 `data/afar-portals.conf` 安装至 `$datadir/xdg-desktop-portal/`（其中将 `GlobalShortcuts` 路由至 `afar`、`ScreenCast` 路由至 `afar-screencast`，并将其余标准接口如 `Settings`、`FileChooser`、`OpenURI` 通过 `default=gtk` 回退至 GTK Portal），并将 `data/org.freedesktop.impl.portal.desktop.afar.screencast.service` 安装至会话 D-Bus 服务目录。

## 集成验证要点与重启重连

| 检查项 | 集成重点 | 验收标准 |
| --- | --- | --- |
| 面板与 Dock | 连接 Wayland + `afar-control`、声明 `exclusive_zone`、上报 `shell.set_dock_targets` | 面板正常绘制、工作区留白生效、最小化落点对齐 Dock 图标、重连无残留预留 |
| 任务栏与切换器 | 原子维护事件投影、显式 `target` 下发 `command.execute`、可选接管 `switcher.*` | 开关窗、最小化、工作区切换与断连清理一致无悬空句柄 |
| 启动器 | `overlay` 层按需获取 `exclusive` 键盘焦点、输入法组合键与 `app.spawn` | 中文/IME 文本检索正常、可启动应用、关闭后焦点正常交还桌面且无透明遮罩 |
| Shell 重启与锁屏 | 重启 Shell 进程与启用 `ext_session_lock_v1` | 无 Shell 时合成器可正常操作；Shell 重连可完整恢复状态；锁屏下屏蔽桌面/Shell 叠层 |

当外部 Shell 重启并重新连入 `WAYLAND_DISPLAY` 与 `AFAR_CONTROL_SOCKET` 时，Afar 会自动清理旧连接遗留的表面、焦点、Dock 目标、切换器主持权与独占区域，无需重启合成器或私有重连握手。

## 实现参考

- [进程启动引导](../../crates/afar/src/startup.rs)
- [应用启动工作线程](../../crates/afar/src/launch/mod.rs)
- [ScreenCast Portal 后端](../../crates/afar-portal/src/main.rs)
- [Layer Surface 接纳与工作区计算](../../crates/afar-core/src/wayland/layer.rs)
- [场景堆叠排序](../../crates/afar-core/src/wayland/scene.rs)
- [背景模糊协议集成](../../crates/afar-core/src/wayland/background.rs)
- [GLES 背景模糊渲染器](../../crates/afar-core/src/wayland/background/gles.rs)
- [背景模糊与 GPU 回归测试](../../crates/afar-core/src/wayland/tests/shm/render/window/background.rs)
- [Subsurface 模糊与成组动画测试](../../crates/afar-core/src/wayland/tests/shm/render/window/background/subsurface.rs)
- [控制状态快照与事件产生](../../crates/afar/src/control.rs)
- [控制线缆分帧与限制](../../crates/afar-control/src/protocol.rs)
- [控制客户端订阅处理](../../crates/afar-control/src/client.rs)
- [控制命令载荷定义](../../crates/afar-control/src/command.rs)
- [Layer 生命周期与重连测试](../../crates/afar-core/src/wayland/tests/shm/render/window/layer.rs)
