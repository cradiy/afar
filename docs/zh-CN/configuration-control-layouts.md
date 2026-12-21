# 配置、控制协议与布局（Configuration, Control, and Layouts）

[English](../configuration-control-layouts.md) | 简体中文

## 状态与范围

本文档规范 Afar 的配置 Schema、本地 `afar-control` v1 协议、`afar-ctl` 命令行工具、内置布局策略，以及尚未实现的扩展提案。

- **已实现**：KDL 2 配置与原子化热重载、`afar-control` v1 Unix Socket 契约与 `afar-ctl` CLI（包含运行时配置、输出配置与缩放、全局快捷键、Switcher/Shell 集成、31 个 `command.execute` 动作以及 Agent Space 控制），以及三套进程内内置布局策略（`scrolling`、`master-stack` 与 `floating`）。
- **提案（尚未实现）**：基于 IPC 认证的会话解锁协议与与语言无关的进程外插件提供方。对应章节用于明确约束与需求，未经独立确认不构成对外部协议或运行时接口的授权。

本规范遵循 [架构设计](architecture.md)、[工程约束](constraints.md) 与 [AGENTS.md](../../AGENTS.md) 中的所有权与审批准则。空间隔离与 Agent Space RPC 细节另见 [Agent 隔离工作空间](agent-spaces.md)。

## 所有权与命令流

合成器事件循环是权威桌面状态的唯一写入者。配置文件读取器、控制连接与外部扩展只能提交准备好的输入或建议方案，不能直接篡改窗口或发布独立的权威桌面模型。

| 组件 | 职责 |
| --- | --- |
| 配置所有者 | 选择配置文件、异步准备完整候选快照、保留活动快照与配置修订版本 |
| 输入绑定 | 匹配键盘/指针绑定、维护按键所有权并生成类型化命令 |
| 命令分发器 | 解析操作目标、检查权限与运行前提并报告结果 |
| 布局策略 | 维护排列状态并提交放置、导航与视口变化方案 |
| 核心层（Core） | 拥有窗口生命周期、映射状态、成员归属、焦点、抓取、协议状态与已接受场景几何 |
| 控制传输层 | 分帧并校验消息、建立连接归属权限并投递有界观测事件 |

键盘绑定、CLI 请求与外部 Shell 控制均进入同一命令分发器；依赖布局的命令通过当前选中策略解释执行。连续指针拖拽与缩放走直接类型化路径，不在每次指针移动事件上执行字符串解析、注册表查找或 IPC 往返。

## KDL 配置

### 文件选择与语法

使用 [KDL 规范](https://kdl.dev/spec/) 定义的 KDL 2 语法。默认配置文件路径为 `$XDG_CONFIG_HOME/afar/config.kdl`（当 `XDG_CONFIG_HOME` 未设置时回退至 `$HOME/.config/afar/config.kdl`）。通过 `--config` 可指定显式路径；相对显式路径在启动时基于工作目录解析，并在后续重载期间沿用同一解析位置。

默认文件不存在时使用内置默认配置。显式指定的配置文件缺失、不可读或现有配置存在语法/语义错误时，启动将直接失败并给出包含路径、节点与位置信息的诊断提示。空合法文档等效于全部使用默认配置。

### Schema 与顶层节点

内置默认配置（可通过 `afar --print-default-config` 查看）默认采用 `"scrolling"` 布局，并预设了按键绑定、键盘重复率与步进、指针行为、视觉外观及窗口切换器设置。KDL 校验器接受以下顶层节点：

- **可重复节点**：
  - `output "<NAME>" { mode "<W>x<H>[@<Hz>]"; position x=<i32> y=<i32>; transform "<name>"; scale <f64>; }`：按显示输出名称设置显示器配置（至少包含 `mode`、`position`、`transform`、`scale` 之一；`transform` 支持 `normal`、`90`、`180`、`270`、`flipped`、`flipped-90`、`flipped-180`、`flipped-270`）。`config.get --source runtime` 导出运行时缩放时会保留既有的 `mode`、`position` 与 `transform`。
  - `spawn-at-startup "<EXECUTABLE>" ["<ARG>"...]`：字面参数数组，在输出就绪后仅于启动时执行一次（若启用 `--xwayland` 则等待其就绪）。
- **全局单例节**：
  - `animations`：`enabled`（`bool`）、`speed`（`f64`）、`dock`（`"genie"` | `"scale"` | `"card"` | `"suck"` | `"fold"` | `"vortex"`，默认 `"genie"`，应用从 Dock 启动、最小化及恢复共用，自动适配底部/顶部/左侧/右侧停靠栏方向）。
  - `appearance`：`corner-radius`、`focus-ring`（`width`、`color`）、`shadow`（`enabled`、`radius`、`unfocused-radius`、`spread`、`offset-x`、`offset-y`、`color`、`unfocused-color`、`floating-only`）、`titlebar`（`enabled`、`height`、`theme`、`buttons-side`、`buttons`、`button-style`、`title-align`、`show-icon`）。
  - `bindings`：`bind "<CHORD>" [allow-when-locked=#true] { <action> ...; }` 与 `unbind "<CHORD>"`。`allow-when-locked=#true` 仅允许配合 `app.spawn` 使用；`bindings` 亦支持未锁屏时触发正常退出的 `session.quit`，以及用于触发 `hyprland_global_shortcuts_v1` 客户端全局快捷键的 `shortcut.trigger app-id="<APP_ID>" id="<ID>"`。
  - `keyboard`：`xkb`、`repeat-delay`、`repeat-rate`、`operation`（`step`、`fine-step`、`fast-step`）。
  - `cursor`：`theme`（Xcursor 主题名；次级光标图标缺失时自动回退到默认指针光标）、`size`（`8..=256` 整数）、`hide-when-typing`（`bool`，按下非修饰键后隐藏指针直到指针活动恢复）。
  - `input`：libinput 输入设备与触控板配置块（`mouse`、`touchpad` 与 `device "<NAME>"` 子节均支持 `accel-speed`、`accel-profile`、`natural-scroll`、`left-handed`、`middle-emulation`、`scroll-factor`（`0.05..=20.0`）；`touchpad` 与具名 `device` 额外支持 `tap`、`tap-drag`、`disable-while-typing` 与 `click-method`（`"button-areas"` 或 `"clickfinger"`））。
  - `pointer`：`move-modifier`、`resize-modifier`、`top-edge-maximize`、`edge-threshold`、`snap-distance`、`focus-follows-mouse`（悬停切换窗口焦点，不自动置顶，也不与键盘切焦抢夺焦点）。
  - `switcher`：`wrap`。
  - `gestures`：`enabled`、`fingers`、`threshold`、`natural`。
  - `layout`：`default`（`"scrolling"` | `"master-stack"` | `"floating"`）、`padding`（`top`、`right`、`bottom`、`left`）、`scrolling`（`column-width`、`width-presets`、`gap`）、`master-stack`（`master-ratio`、`gap`）。
  - `window-rules`：`rule` 支持按 `app-id="<GLOB>"` 与/或 `title="<GLOB>"` 匹配（支持 `*` 通配符；多条命中规则按声明顺序叠加合并），可配置 `open-floating`、`open-at-cursor`（按当前鼠标位置及其所在输出就近弹出浮动窗口，自动在屏幕边缘翻转并钳制到工作区，不向客户端暴露全局坐标）、`tabbed`、`titlebar`、`focus-on-open`、`always-on-top`、`sticky`、`scratchpad`、`open-maximized`、`open-fullscreen`、`open-on-space`（`1..=9`，除非同时显式设置 `focus-on-open #true`，否则保持当前空间激活）、`open-on-output`、`opacity`、`focus-color`、`column-width` 与 `floating-size`。单条规则中 `open-maximized #true` 与 `open-fullscreen #true` 不能同时启用；`sticky #true`、`open-at-cursor #true` 与 `scratchpad` 均隐含浮动放置，不可与 `open-floating #false` 或 `column-width` 组合。

```kdl
bindings {
    bind "Super+Q" { window.close; }
    bind "Super+H" { focus.direction direction="left"; }
    bind "Super+Shift+F" { window.toggle_fullscreen; }
    bind "Super+M" { window.toggle_maximized; }
}

keyboard {
    operation {
        step 16
        fine-step 1
        fast-step 64
    }
}

pointer {
    move-modifier "Super"
    resize-modifier "Super"
    top-edge-maximize #true
    edge-threshold 8
}

layout {
    default "scrolling"
}
```

每条 `bind` 接收一个组合键参数和一个带类型化属性的命令子节点，编译为与 IPC 完全一致的操作表示，不包含可执行 Shell 字符串或隐式 Shell 展开。用户 `bind` 会覆盖内置默认绑定，`unbind` 显式移除默认绑定；同一规范化组合键的重复定义视为错误。所有未知节点、未知属性、不支持的动作或越界参数均会整份拒绝候选配置。

## 配置热重载

热重载在输入与渲染分发路径之外的后台工作线程准备完整、不可变的候选快照。解析、语义校验、命令编译与所需资源准备全部完成后，事件循环在单次原子切换中安装新快照，并仅在配置实际发生改变时递增配置修订号。

- 最多保留一个准备中的任务与最新一次待处理文件变更请求；利用代际编号避免旧结果覆盖新候选。
- 若候选无效，保留当前活动快照并报告错误，绝不“部分应用”合法子集。
- 通过监听父目录捕获编辑器“写临时文件再 rename 替换”的保存模式；在 inotify 队列溢出时重新读取目录状态。文件被删除或临时损坏时保留当前有效配置，不隐式重置设置。

只需要在启动时读取配置或手动重载的会话可使用 `afar --no-config-watch`。
目录监听被拒绝时，Afar 仍会使用可读的配置，并保留手动重载功能。

### 热重载期间的输入连续性

- 跨绑定替换保留已按下按键及对应释放事件的原有消费/投递归属，绝不向客户端漏发孤立的释放事件。
- 激活新快照时，取消旧生成期排队的重复动作；按住未放的键在重新按下前不触发新绑定。
- 当窗口拖拽/缩放、切换器选窗、指针/触控抓取或数据拖放正在进行时，推迟配置激活，待交互结束或取消时再安装最新完整候选。
- 绝不通过强行释放客户端抓取、合成虚假输入、中断输入法组合或重启桌面服务来迁就热重载。
- 若会话处于锁屏或未激活状态，可完成配置校验准备，并将激活推迟到恢复正常桌面策略后执行。

重载状态明确区分 `applied`、`unchanged` 与 `deferred`。启动前校验使用 `afar --check-config [--config PATH]`；运行时检查、重载、读取与下发使用 `afar-ctl config check|reload|get|apply`。

## 本地自动化与控制协议（`v: 1`）

### 已实现的请求族（`v: 1`）

| 方法 | 用途 |
| --- | --- |
| `hello` | 返回协议版本号（`1`）、会话 ID、后端类型（`"nested"` \| `"direct"`）以及 `command.execute` 动作列表 |
| `state.get` | 返回一致性桌面状态快照与单调修订号 |
| `events.subscribe` | 返回初始快照，并持续推送有序 `desktop.changed` 事件批次 |
| `command.execute` | 调用 31 个类型化桌面动作之一 |
| `window.screenshot` | 离屏捕获单个已映射窗口为 PNG（`{target?, path?}` → `{window, path, width, height, bytes}`） |
| `config.check` | 校验当前会话选中 KDL 文件，不应用变更 |
| `config.reload` | 重载当前选中 KDL 文件并返回 `applied`、`unchanged` 或 `deferred` |
| `config.get` | 读取 `file` 或 `runtime` 来源的 KDL 文本（`{"source": "file"\|"runtime"}`） |
| `config.apply` | 校验并应用传入 KDL 文本（`{"kdl": string, "persist": bool}`） |
| `output.set_scale` | 调整指定输出缩放（`{"name": string, "scale": number}`） |
| `shortcuts.register` / `shortcuts.unregister` / `shortcuts.check` | 注册、注销或查询与当前连接生命周期绑定的运行时全局快捷键 |
| `switcher.set_presenter` / `switcher.action` | 声明外部窗口切换器 UI 接管权（`{"enabled": bool}`）并确认或取消切换器会话 |
| `shell.set_dock_targets` | 上报 Dock/任务栏图标逻辑矩形，供最小化/恢复动画定位 |
| `agent.create` / `agent.list` / `agent.state` / `agent.destroy` / `agent.spawn` / `agent.input` / `agent.screenshot` / `agent.view` | 管理隔离的 Agent Spaces（详见 [Agent 隔离工作空间](agent-spaces.md)） |

`command.execute` 请求示例：

```json
{
  "v": 1,
  "id": "request-1",
  "method": "command.execute",
  "params": {
    "action": "window.set_mode",
    "target": "w12",
    "args": {"mode": "maximized"}
  }
}
```

### 提案：会话解锁与认证（尚未实现）

以下需求描述拟议中的会话解锁认证机制，当前尚未在 `afar-control` 中实现：

- **Token 与密码解锁**：锁屏 UI、本地工具、自动化客户端与受保护远程控制端最终将共享统一的认证服务与核心解锁转换；解锁前先提交认证凭据（解锁态签发的不透明 Token 或经由 PAM 验证的账户密码），不能通过常规环境变量、CLI 参数或 KDL 明文传递凭据。
- **强制解锁前提**：锁屏期间常规桌面变更操作始终被拒绝，且锁客户端失败或凭据无效时会话保持锁定。对应 RPC Schema 与认证服务连接契约仍需在实现前另行评审确认。

### 身份、线缆分帧与状态类型（`v: 1`）

- 外部窗口句柄（`"w1"`、`"w2"`...）标识单次映射生命周期，窗口取消映射、角色替换或断连后句柄立即失效，不可与原始 Wayland/X11 ID 混淆。
- 空间句柄（`"s1"`、`"s2"`...）标识交互或 Agent 工作空间。
- 命令受理结果（`applied`、`unchanged`、`accepted`）、布局意图更新、客户端缓冲区提交与实际显示呈现彼此独立；`focused` 目标在事件循环接纳请求时立即锁定，不会因后续异步焦点变化而漂移。
- 修订号使用十进制无前导零字符串（从 `"1"` 开始）；`events.subscribe` 在同一所有权边界上同时注册订阅并截取快照，保证与后续 `desktop.changed` 事件无缝衔接。

#### 端点发现与权限

- 正常启动时在 `$XDG_RUNTIME_DIR/afar-<session>/control.sock` 创建套接字（默认目录权限 `0700`，套接字 `0600`），仅接纳内核 `SO_PEERCRED` 有效 UID 相同的本地同用户进程；`--control-socket PATH` 可显式指定绝对路径。
- 环境变量 `AFAR_CONTROL_SOCKET` 会传递给由合成器启动的服务与客户端；`afar-ctl --socket PATH` 优先于非空的 `AFAR_CONTROL_SOCKET`，均未指定时自动扫描 `$XDG_RUNTIME_DIR`（若未设置则回退到 `/run/user/<uid>`，且支持直接扫描单会话目录中的 `control.sock`）以发现唯一存活会话；存在多个实例时列出并要求显式选择，忽略陈旧失效端点并对无权限连接的套接字返回明确的权限错误。

#### 分帧、信封与错误码

每帧为单行换行符（LF）结尾的 UTF-8 JSON 对象。请求必须包含精确的 4 个字段：`v`（整数 `1`）、`id`（`[A-Za-z0-9._:-]{1,64}`，同一连接内不与未决请求冲突）、`method` 与 `params`（对象）。

响应携带对应 `id` 以及 `result` 或 `error`（`{code, message, data}`）之一：

| 错误码 | 含义 |
| --- | --- |
| `invalid_request` | 非法信封、JSON/UTF-8 语法错误、重复键或未决请求 `id` 复用 |
| `unsupported_version` | `v` 不是整数 `1` |
| `unknown_method` | 未知方法名 |
| `invalid_params` | 方法或动作参数缺失、多余、类型错误或越界 |
| `not_found` | 指定的输出、快捷键、窗口或 Agent Space 不存在 |
| `unsupported_operation` | 当前后端、窗口或文本输入目标不支持该操作 |
| `stale_target` | 格式合法的显式窗口或切换器会话句柄已失效 |
| `no_focused_window` | 依赖当前聚焦窗口的操作找不到存活受管窗口 |
| `blocked_target` | 模态关系或核心权限不允许该目标 |
| `busy` | 存在冲突交互或切换器已有 presenter 持有 |
| `not_presenter` | 非当前 presenter 连接尝试调用 `switcher.action` |
| `duplicate_shortcut` | 同一连接上重复注册相同快捷键 ID |
| `shortcut_conflict` | 请求触发键与现有配置或运行时绑定冲突 |
| `takeover_active` | 人类独占接管期间拦截 `agent.input` |
| `launch_failed` | 子进程启动失败（`app.spawn` / `agent.spawn`） |
| `locked` | 会话锁定状态拒绝当前桌面变更操作 |
| `inactive` | 核心操作需要活跃 Seat |
| `no_output` | 操作需要可用输出但当前无输出 |
| `invalid_config` | 配置不可读或语法/语义校验失败 |
| `superseded` | 旧重载候选在入队前已被更新请求取代 |
| `resource_limit` | 达到连接数、帧大小、订阅缓冲、绑定数、Dock 目标或并发任务上限 |
| `internal_error` | 运行时内部故障导致请求未能完成 |

#### 快照结构与全量动作列表

`state.get` 返回对象字段如下：

| 字段 | 类型与含义 |
| --- | --- |
| `revision` | 单调递增发布计数器（从 `"1"` 开始） |
| `windows` | 交互空间内窗口记录数组，按从后到前场景顺序排列（不含 Agent Space 窗口） |
| `focused_window` | 当前键盘聚焦窗口句柄或 `null` |
| `outputs` | 按输出名排序的输出记录列表 |
| `focused_output` | 当前操作目标输出名或 `null` |
| `active` | 主桌面 Seat 是否处于激活可用状态 |
| `locked` | 当前会话是否已锁定 |
| `active_space` | 当前激活交互空间句柄（如 `"s1"`） |
| `agent_view` | 当前人工查看视图 `{ "space", "mode", "exclusive" }` 或 `null` |
| `spaces` | 全部空间记录数组（`{ "id", "kind", "name", "slot", "active", "window_count" }`） |
| `configuration` | `{path, revision, pending}` 配置状态对象 |

每条窗口记录包含：`id`、`space`、`backend`（`"wayland"` | `"xwayland"`）、`x11_window_id`、`title`、`app_id`、`parent`、`output`、`minimized`、`minimized_requested`、`always_on_top`、`app_menu`、`geometry`、`mode`（`"normal"` | `"maximized"` | `"fullscreen"`）与 `pending`。

`hello` 返回 `{protocol: 1, session, backend, actions}`，其中 `actions` 包含全部 31 个受支持的 `command.execute` 动作：

| 动作 | `args` 参数 | 含义 |
| --- | --- | --- |
| `app.spawn` | `{argv: [string, ...]}` | 通过异步启动器执行字面参数数组（不接受 `target`） |
| `window.focus` | `{}` | 按核心模态/最小化规则激活窗口 |
| `window.close` | `{}` | 发送正常关闭请求 |
| `window.snap_picker` | `{}` | 开关交互式分屏吸附选择器（不接受 `args` 与 `target`） |
| `window.move` | `{dx: i32, dy: i32}` | 按逻辑像素增量移动浮动窗口 |
| `window.resize` | `{dx: i32, dy: i32}` | 按逻辑像素增量调整窗口大小 |
| `window.set_minimized` | `{minimized: bool}` | 设置最小化状态意图 |
| `window.set_mode` | `{mode: "normal"\|"maximized"\|"fullscreen"}` | 设置窗口模式 |
| `window.toggle_fullscreen` | `{}` | 切换全屏模式 |
| `window.toggle_maximized` | `{}` | 切换最大化模式 |
| `window.set_floating` | `{floating: bool}` | 设置浮动覆盖状态 |
| `window.toggle_floating` | `{}` | 切换浮动覆盖状态 |
| `window.set_always_on_top` | `{enabled: bool}` | 设置置顶状态 |
| `window.toggle_always_on_top` | `{}` | 切换置顶状态 |
| `window.move_to_space` | `{slot: 1..=9}` | 将目标窗口移动到指定交互工作空间槽位 |
| `focus.direction` | `{direction: "left"\|"down"\|"up"\|"right"}` | 按当前策略向指定方向移动焦点 |
| `focus.cycle` | `{previous: bool}` | 在当前空间循环切换焦点 |
| `space.switch` | `{slot: 1..=9}` | 切换激活交互空间（不接受 `target`） |
| `space.step` | `{previous: bool}` | 切换到上/下一个交互空间（不接受 `target`） |
| `layout.move` | `{direction: "left"\|"down"\|"up"\|"right"}` | 在当前布局中移动窗口或分栏 |
| `layout.join` | `{direction: "left"\|"right"}` | 将窗口并入相邻滚动分栏 |
| `layout.split` | `{direction: "left"\|"right"}` | 将窗口从堆叠/标签页分栏拆分出来 |
| `layout.set_tabbed` | `{enabled: bool}` | 设置当前分栏是否以标签页模式显示 |
| `layout.toggle_tabbed` | `{}` | 切换当前分栏标签页模式 |
| `layout.toggle_full_width` | `{}` | 切换滚动分栏全宽模式 |
| `layout.cycle_width` | `{}` | 在配置的预设列宽之间循环 |
| `layout.center_column` | `{}` | 将当前分栏居中到视口 |
| `screenshot` | `{}` | 未锁屏时进入交互式选区截屏模式（不接受 `target`） |
| `screenshot.screen` | `{}` | 截取当前活动输出全屏，自动保存 PNG 并复制到剪贴板（不接受 `target`） |
| `screenshot.window` | `{}` | 离屏截取目标窗口，自动保存 PNG 并复制到剪贴板 |
| `session.quit` | `{}` | 未锁屏时请求合成器正常退出（不接受 `target`；锁屏时返回 `locked`） |

#### 订阅事件与资源上限

`desktop.changed` 事件负载为 `{v: 1, event: "desktop.changed", data: {revision, changes}}`，支持以下变更项：`window.upsert`、`window.remove`、`order.changed`、`focus.changed`、`outputs.changed`、`focused_output.changed`、`session.changed`、`spaces.changed`、`configuration.changed` 与 `configuration.finished`。

既定资源边界：最多 64 个并发连接、每连接最多 64 个未决请求；单条请求帧上限 64 KiB、响应/事件帧上限 1 MiB、慢订阅者输出缓冲上限 4 MiB；全局最多 8 个排队控制文件准备操作；单次轮询最多读/写 64 KiB 或接纳 8 个请求帧。

`afar-ctl` 提供 `hello`、`state`、`watch`、`config check|reload|get|apply`、`output scale`、`shortcuts check|listen`、`command <ACTION>`、`window screenshot` 与 `agent <SUBCOMMAND>`，并与服务器错误、连接断开与参数错误使用一致的退出码策略（0 / 1 / 2 / Ctrl+C 130）。

## 布局模型

### 状态与提案边界

核心与布局策略之间保持清晰的职责划分：策略层接收合法已映射窗口列表、客户尺寸约束、可用工作区与交互上下文，计算放置矩形、视口偏移与导航候选；核心层先校验句柄存活与当前授权边界，再原子提交政策状态与目标放置位置，客户端重绘与显示呈现在后台异步推进。

### 内置布局策略与交互

| 策略 | 状态与操作 |
| --- | --- |
| 横向滚动（`scrolling`，默认） | 分栏顺序、标签页分栏（`layout.set_tabbed`、`layout.toggle_tabbed`，支持通过 `Super+Ctrl+T` 将跨应用堆叠分栏切换为标签页）、合并/拆分分栏（`layout.join`/`layout.split`）、预设列宽切换（`layout.cycle_width`、`layout.toggle_full_width`）、分栏居中（`layout.center_column`）、视口滚动以及聚焦窗口自动滚入视口 |
| 主从平铺（`master-stack`） | 主/从顺序、可配 `master-ratio` 与间距、顺序移动（`layout.move`）及分区尺寸调节 |
| 自由浮动（`floating`） | 自由放置逻辑几何、方向/循环焦点切换、键鼠移动与缩放、边缘拖放最大化及交互式分屏吸附选择器（`window.snap_picker`） |

浮动操作作用于浮动窗口或带浮动覆盖的窗口，不会静默将平铺窗口转为浮动状态。在 `scrolling` 与 `master-stack` 平铺布局中，非浮动窗口的客户端自发最大化请求会被忽略（仍按协议回复非最大化配置），以便启动时自发请求最大化的应用（如 Blender）直接适配当前平铺分栏；用户主动最大化（如 `Super+M`）、`open-maximized` 规则、客户端取消最大化/全屏请求、浮动窗口以及 Agent Spaces 均不受影响。交互槽位（`1..=9`）彼此保留独立布局状态；无头 Agent Spaces 则持有独立虚拟输出与 Seat（见 [Agent 隔离工作空间](agent-spaces.md)）。

## 提案：与语言无关的进程外插件（尚未实现）

Afar 计划在后续单独确认的协议基础上支持独立的进程外扩展，使开发者可用任意语言（Python、JavaScript、Lua、C/C++、Go、Rust 等）实现布局策略、事件驱动规则、命名空间命令与外部自动化组件，避免依赖不稳定的 Rust ABI 共享库。

拟议边界准则包括：进程隔离提供崩溃遏制而非 OS 沙盒；主机为未过时输入修订号接收有界放置提案，在提供方超时、崩溃或响应无效时直接降级并显式回退到内置浮动策略；任何外部提供方握手、权限授予、队列预算与状态提交协议均须先另行提交设计评审再行实现。

## 开放设计项

以下未实现项保持明确挂起状态：

- 会话解锁认证请求类型、Token 生命周期管理与系统认证服务集成细节；
- 进程外插件提供方握手、权限模型、执行预算与状态提交反馈契约；
- 多显示器独立切换 vs 统一工作区切换策略、运行时任意嵌套空间以及跨重启工作区持久化恢复。
