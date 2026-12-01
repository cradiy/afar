# Agent 隔离工作空间（Agent Spaces）

[English](../agent-spaces.md) | 简体中文

**状态**：已实现（控制协议 v1）

本文档完整规范 Afar 的 **Agent Space** 子系统：供 AI Agent 与自动化客户端运行并操控的无头、完全隔离的虚拟 Wayland 工作空间，在执行 GUI 启动、输入与验证期间完全不打扰用户的交互式桌面。文档涵盖运行时架构、隔离边界、人工实时查看与接管模式、生命周期回收策略，以及 `afar-control` 线缆契约与 `afar-ctl` 命令参考。

---

## 1. 设计目标与解决的问题

传统虚拟桌面共享同一套桌面 `wl_seat`、指针位置、键盘焦点、剪贴板选区与当前激活工作区，导致自动化 GUI 测试容易抢占用户正在使用的窗口焦点、覆盖用户剪贴板或与人工键鼠产生冲突。

Agent Spaces 通过为每次自动化任务分配独立的虚拟输出、独立 Wayland Seat、独立剪贴板作用域和专用客户端套接字解决上述问题，并在需要时支持安全的人工介入：

1. **焦点与输入零干扰**：在 Agent Space 中注入的指针、键盘与文本输入绝不会移动桌面物理光标、改变交互式桌面键盘焦点或覆盖桌面剪贴板。
2. **受控客户端可见性**：为 Agent Space 启动的进程连接至专用 Wayland Socket，其全局注册表将可用 Output 与 Seat 严格过滤为仅限当前 Agent Space。
3. **无打扰人工查看与按需接管**：人类用户可随时以画中画悬浮窗（`preview`）、全屏只读观察（`observe`）或独占/共享交互接管（`takeover`）查看运行现场，并可一键退回原桌面。
4. **明确的自动回收机制**：Agent Space 支持按创建方控制连接断开自动销毁、空窗未查看空闲超时自动回收，或通过 `agent.destroy` 显式清理。

---

## 2. 空间池与运行时架构

`afar-core` 将工作空间划分为两个明确池：

- **交互工作空间（Interactive Spaces）**：带槽位编号的用户工作区（`SpaceKind::Interactive`），显示在物理或嵌套宿主输出上，通过桌面快捷键（`space.switch`、`space.step`、`window.move_to_space`）操作。
- **Agent 隔离空间（Agent Spaces）**：无头虚拟工作空间（`SpaceKind::Agent`），不参与普通工作区轮询，且不包含在交互式 `state.get.windows` 列表中。

```mermaid
flowchart TB
    Desktop["交互式桌面会话<br/>宿主输出 + 桌面 wl_seat + 桌面剪贴板"]
    Ctrl["afar-control 控制套接字（按行 JSON v: 1）<br/>agent.* / state.get / desktop.changed"]
    Agent["Agent Space 运行时（sN）<br/>虚拟输出 + 隔离 wl_seat + agent-N.sock"]
    View["人工查看叠层视图<br/>detached / preview / observe / takeover"]

    Ctrl -->|"create, destroy, spawn, input, screenshot, view"| Agent
    Desktop <-->|"隔离剪贴板选区、Seat 与窗口焦点"| Agent
    Agent -->|"离屏渲染 / PNG 导出"| Ctrl
    Agent -->|"合成器场景元素"| View
    View -->|"画中画预览或全屏查看"| Desktop
```

每个活跃的 Agent Space 拥有独立的 `AgentRuntime`，包含：

- 专用 `Output`（`OutputConfiguration` 默认分辨率 `1280x720`、缩放 `1.0`、刷新率 `60 Hz`）及按空间过滤的 `OutputGlobal`。
- 专用 `Seat`（名称为 `afar-agent-seat-<space_id>`），具备独立的 `PointerHandle`、`KeyboardHandle`、`TextInputHandle`（启用 `set_compositor_input_method(true)`）及独立的剪贴板/主选区焦点。
- 注册在 Wayland 事件循环上的专用 Unix 域套接字（位于运行时目录下的 `agent-<space_id>.sock`）。
- 所属客户端连接列表、已跟踪的 `focused_window`、`InputSerials`、生命周期策略与最近活动时间戳。

---

## 3. 隔离边界模型

交互工作空间与 Agent Space 之间的隔离由合成器协议层与策略层共同强制执行：

| 资源项 | 交互工作空间 | Agent Space `sN` |
| --- | --- | --- |
| Wayland Socket | 主合成器 `WAYLAND_DISPLAY` | 专用 `agent-<id>.sock` |
| `wl_output` 全局对象 | 仅宿主/桌面输出 | 仅 `sN` 的虚拟输出 |
| `wl_seat` 全局对象 | 桌面 Seat | 仅 `afar-agent-seat-<id>` |
| 剪贴板与主选区 | 桌面客户端共享 | 严格限定在 `sN` 内部客户端之间；跨空间设值校验拒绝 |
| 键盘与指针焦点 | 由物理输入与桌面策略驱动 | 由 `agent.input` 或显式人工 `takeover` 驱动 |
| 文本输入（`zwp_text_input_v3`） | 桌面外部输入法路由 | 运行于 `afar-agent-seat-<id>` 的合成器直连文本提交 |
| `state.get.windows` | 仅返回交互空间窗口 | 默认排除（通过 `agent.state` 单独查询） |

当客户端通过 Agent Space 套接字连入时，`ClientState` 会将其永久标记为归属于该 `SpaceId`。该客户端后续映射的窗口会自动放置到对应 Agent Space 中。桌面剪贴板校验拒绝任何 Agent 客户端访问，Agent 剪贴板校验同样验证请求客户端必须属于该 Agent Space 并持有匹配的焦点序列号。

---

## 4. 人工查看模式与接管语义

人类用户可通过 `agent.view` 或 `afar-ctl agent` 查看或操作某个 Agent Space。同一时刻最多可查看一个 Agent Space。

| 模式 | 画面呈现 | 物理键鼠归属 | 是否允许 `agent.input` |
| --- | --- | --- | --- |
| `detached` | 正常交互式桌面 | 桌面会话 | 允许 |
| `preview` | 桌面 `work_area` 角落画中画悬浮窗（或自定义 `viewport` / `host_window`） | 桌面会话（内置顶栏按钮可点击切换/关闭） | 允许 |
| `observe` | `work_area` 内非全屏居中浮窗 + 背景微暗遮罩（或自定义 `viewport` / `host_window`） | 禁止进入 Agent Space；桌面快捷键、Shell 浮层、`Esc`、点外部及顶栏按钮可用 | 允许 |
| `takeover`（`exclusive: true`，默认） | `work_area` 内非全屏居中浮窗（或自定义 `viewport` / `host_window`） | 仅未被遮挡的 `content_rect` 内指针与当前键盘焦点路由至 Agent Space Seat | 拒绝（返回 `takeover_active`） |
| `takeover`（`exclusive: false`，CLI `--shared`） | `work_area` 内非全屏居中浮窗（或自定义 `viewport` / `host_window`） | 仅未被遮挡的 `content_rect` 内指针与当前键盘焦点路由至 Agent Space Seat | 允许（人机协同操作） |

视图状态转换规则：

- 切换交互工作空间（`space.switch` / `space.step`）会自动将 `observe` 与 `takeover` 退出回 `detached`，但会保留 `preview` 画中画悬浮窗跨工作区持续显示。
- 按下 `Super+Shift+Escape` 会立即脱离任何当前活跃的 `agent_view`（包括 `preview`、`observe` 与 `takeover`）。在 `observe` 模式下（未打开独占键盘浮层且宿主聚焦时），直接按 `Escape` 或点击默认浮窗外部暗色区域也可一键退出。
- 内置控制条（未指定 `viewport`/`host_window` 时默认 `chrome: true`）会绘制模式标识、退出快捷键提示、可点击的 `Observe`/`Takeover` 切换按钮与 `×` 关闭按钮。
- 外部 Shell 托管（传 `viewport` / `host_window` / `chrome: false`）：非窗口宿主模式将画面合成在桌面窗口之上、`top`/`overlay` 层之下，保证 Shell 面板可见且可点击；指定 `host_window` 时将画面贴入该交互窗口的客户区并跟随其层级、几何和动画。关闭 `host_window` 会立即脱离视图；若发起托管的 `afar-control` 连接断开，Afar 会自动清除 `viewport`/`host_window` 并恢复默认 `chrome: true` 兜底界面。
- 会话处于锁屏状态（`session_locked`）时禁止切入任何非 `detached` 查看模式（返回 `locked`），并抑制 AI 输入注入；未锁屏时，即使宿主桌面所在的物理 VT 处于暂停状态（`active: false`），后台无头 Agent Space 的焦点管理与 `agent.input` 虚拟输入仍可正常执行。

---

## 5. 生命周期、空闲回收与彻底销毁

每个 Agent Space 在创建时绑定一种生命周期策略：

- `manual`：保持存活直至显式调用 `agent.destroy` 或触发可选空闲超时回收。
- `owner_connection`：绑定至创建该空间的 `afar-control` 连接 ID。当该控制连接断开时，合成器在回收阶段自动销毁对应 Agent Space。

可选空闲超时回收（`idle_timeout_secs >= 1`）：

- 创建空间、注入输入、切换聚焦窗口、新客户端连接及截图操作均会刷新最近活跃时间戳。
- 当 `now - last_activity >= idle_timeout_secs` 且同时满足以下两个条件时自动回收：
  - 当前无任何已映射窗口（`window_count == 0`）；**且**
  - 当前未处于人工 `agent_view` 查看/预览状态。

执行 `destroy_agent_space`（无论是显式销毁、属主断连还是空闲过期）时：

1. 若当前 `agent_view` 正附着到该空间，自动重置为 `None`（`detached`）。
2. 注销该空间在事件循环上的监听令牌并删除磁盘上的 `agent-<id>.sock` 文件。
3. 撤销并禁用该空间专属的 `wl_output` 与 `wl_seat` 全局对象，清空剪贴板、键盘、文本输入及指针焦点。
4. 若曾有桌面所属窗口被放置到此 Agent Space，将其平滑迁回当前激活的交互空间；强制断开通过 Agent Socket 连入的客户端并清理其已退出连接。
5. 移除仅由 Agent 客户端持有的残留窗口并删除空间记录。

---

## 6. 控制协议规范（`v: 1`）

Agent Space 控制接口集成于既有按行分隔 JSON 的 `afar-control` 协议（`hello.protocol == 1`）。

### 6.1 能力发现与状态扩展

- 顶层 `afar-control` v1 控制方法新增：
  `agent.create`、`agent.list`、`agent.state`、`agent.destroy`、`agent.spawn`、`agent.input`、`agent.screenshot`、`agent.clipboard.get`、`agent.clipboard.set`、`agent.window`、`agent.resize`、`agent.view`。
- `hello.actions` 中面向 `command.execute` 的交互工作空间动作包括：
  `space.switch`、`space.step` 与 `window.move_to_space`。
- `state.get` 返回对象新增字段：
  - `active_space`：当前激活的交互工作空间句柄（如 `"s1"`）
  - `agent_view`：当前人工查看视图 `{ "space", "mode", "exclusive", "chrome", "viewport", "host_window", "content_rect" }` 或 `null`
  - `spaces`：全部空间摘要数组 `{ "id", "kind" ("interactive"|"agent"), "name", "slot", "active", "window_count" }`
  - `windows`：仅包含交互工作空间中的窗口，每条窗口记录均包含 `"space"` 字段。
- `desktop.changed` 在空间增删、切换或 `agent_view` 变更时发出 `spaces.changed` 变更项。

### 6.2 空间管理方法

#### `agent.create`

请求参数：

| 字段 | 类型 | 必填 | 约束 / 默认值 |
| --- | --- | --- | --- |
| `name` | string | 是 | `1..=128` 字节，禁止包含 NUL |
| `width` | integer | 否 | `64..=7680`（默认 `1280`） |
| `height` | integer | 否 | `64..=7680`（默认 `720`） |
| `scale` | number | 否 | 有限浮点数 `0.5..=4.0`（默认 `1.0`） |
| `lifetime` | string | 否 | `"manual"`（默认）或 `"owner_connection"` |
| `idle_timeout_secs` | integer \| null | 否 | `>= 1` 或 `null`（默认 `null`） |

返回结果（`agent_space_record`）：

```json
{
  "id": "s2",
  "name": "ci",
  "socket": "<runtime-dir>/afar-<session>/agent-2.sock",
  "width": 1280,
  "height": 720,
  "scale": 1.0,
  "window_count": 0,
  "lifetime": "manual",
  "idle_timeout_secs": null,
  "view_mode": "detached",
  "exclusive": false
}
```

#### `agent.list`

- 请求参数：`{}`（空对象）。
- 返回结果：`{ "spaces": [<agent_space_record>, ...] }`。

#### `agent.state`

- 请求参数：`{ "space": "<handle>" }`。
- 返回结果：`{ "space": <agent_space_record>, "focused_window": <handle|null>, "windows": [<window_record>, ...] }`。

#### `agent.destroy`

- 请求参数：`{ "space": "<handle>" }`。
- 返回结果：`{ "destroyed": true|false }`。

#### `agent.spawn`

- 请求参数：`{ "space": "<handle>", "argv": [<string>, ...] }`（纯字面参数数组，不经 Shell 展开；空可执行路径或含 NUL 字节将返回 `invalid_params`）。
- 在 Afar 异步启动工作线程上以完全隔离的环境执行：将 `WAYLAND_DISPLAY` 设为该 Agent Space 的 Socket 路径，设置 `XDG_SESSION_TYPE=wayland`、`XDG_CURRENT_DESKTOP=Afar`、`XDG_SESSION_DESKTOP=afar`，并移除 `WAYLAND_SOCKET`、`AFAR_CONTROL_SOCKET`、`DISPLAY` 与 `XAUTHORITY`，防止子进程连接桌面显示、桌面控制接口或 XWayland 服务器。
- 返回结果：`{ "outcome": "accepted", "revision": "<counter>" }`。

### 6.3 输入注入（`agent.input`）

请求参数：`{ "space": "<handle>", "event": <event_object> }`。

分发成功返回：`{ "applied": <bool>, "focused_window": <handle|null> }`。

若当前有用户在该空间激活了独占接管（`exclusive` `takeover`），`agent.input` 将被拒绝并返回错误码 `takeover_active`。

支持的 `event.type` 类型：

1. **`pointer_motion`**：
   `{ "type": "pointer_motion", "x": <f64>, "y": <f64> }`
   将逻辑坐标 `(x, y)` 钳位到虚拟输出边界内并更新指针焦点与位置。
2. **`pointer_button`**：
   `{ "type": "pointer_button", "button": "left"|"right"|"middle"|<u32>, "state": "pressed"|"released" }`
3. **`pointer_click`**：
   `{ "type": "pointer_click", "x": <f64>, "y": <f64>, "button"?: "left"|"right"|"middle"|<u32>, "count"?: <1..=3> }`
   移动至 `(x, y)`，按下时聚焦命中的已映射窗口，并按 `count`（默认 `1`）次依次发送按下与释放事件（默认 `button` 为 `"left"`）。
4. **`pointer_drag`**：
   `{ "type": "pointer_drag", "from_x": <f64>, "from_y": <f64>, "to_x": <f64>, "to_y": <f64>, "button"?: "left"|"right"|"middle"|<u32>, "steps"?: <1..=64> }`
   移动至 `(from_x, from_y)` 并按下 `button`（默认 `"left"`），线性插值发出 `steps`（默认 `8`）次移动事件到达 `(to_x, to_y)` 后释放按钮。
5. **`pointer_scroll`**：
   `{ "type": "pointer_scroll", "x"?: <f64>, "y"?: <f64>, "dx"?: <f64>, "dy"?: <f64>, "source"?: "wheel"|"finger"|"continuous" }`
   - `x` 与 `y` 必须同时提供（有限 `f64`）或同时省略。
   - `dx` 与 `dy` 默认均为 `0.0`（有限浮点数），且至少有一项非零。
   - `source` 默认 `"wheel"`；当来源为 `"wheel"` 时，除连续滚动增量外还会按 `(delta * 8.0).round()` 计算并发送离散 `v120` 步进。
6. **`key`**：
   `{ "type": "key", "keycode": <u32>, "state": "pressed"|"released" }`
   `keycode` 为 Linux evdev 键码（内部换算 `xkb = evdev + 8`）。
7. **`key_combo`**：
   `{ "type": "key_combo", "keys": [<key_name>, ...] }`
   - `keys`：`1..=8` 个不重复键名（大小写不敏感）或 `"evdev:<u32>"`。
   - 支持常用命名键：修饰键（`ctrl`/`lctrl`/`rctrl`、`shift`/`lshift`/`rshift`、`alt`/`lalt`/`ralt`/`altgr`、`super`/`meta`/`lsuper`/`rsuper`）、导航编辑键（`esc`/`escape`、`enter`/`return`、`tab`、`space`、`backspace`、`delete`/`del`、`insert`/`ins`、`home`、`end`、`pageup`/`pgup`、`pagedown`/`pgdn`、`up`、`down`、`left`、`right`、`capslock`、`printscreen`）、功能键（`f1`..`f12`）、单字符字母 `a`..`z`、数字 `0`..`9` 与常见美式键盘标点（`minus`、`equal`、`leftbrace`、`rightbrace`、`semicolon`、`apostrophe`、`grave`、`backslash`、`comma`、`period`、`slash`）。
   - 按数组顺序依次按下全部键，再按**逆序**逐一释放。
8. **`text`**：
   `{ "type": "text", "text": "<utf8>" }`
   - `text`：`1..=4096` 字节的合法 UTF-8 字符串，禁止包含 NUL（`\0`）。
   - 要求目标 Agent Space 存在存活的聚焦窗口（无聚焦窗口时返回 `no_focused_window`）。
   - **投递策略**：
     - 当聚焦窗口在当前 Agent Seat 上启用了活跃的 `zwp_text_input_v3` 时，直接通过 `commit_string` + `done` 提交完整 UTF-8 字符串（支持任意中文及 Unicode 字符）。
     - 否则自动回退为 US-QWERTY 键盘序列，支持可打印 ASCII（`0x20..=0x7e`）、`'\n'`（Enter）与 `'\t'`（Tab）。若无活跃 `text-input-v3` 且文本中包含任何无法映射到 US-QWERTY 的字符，请求在发出任何按键前整体拒绝并返回 `unsupported_operation`。
9. **`focus_window`**：
   `{ "type": "focus_window", "window": <handle|null> }`
   同步更新窗口激活状态、键盘焦点、剪贴板/主选区焦点以及该 Agent Seat 上的 `zwp_text_input_v3` `enter`/`leave` 状态。

### 6.4 离屏截屏（`agent.screenshot`）

请求参数：

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `space` | string | 是 | Agent Space 句柄 |
| `path` | string | 是 | 输出 PNG 的非空路径（不可含 NUL） |
| `advance_frame` | boolean | 否 | 渲染前先向该空间推送挂起的 frame 回调（默认 `false`） |
| `window` | string | 否 | 目标窗口句柄（如 `"w1"`），仅截取已映射在 `space` 内的该窗口（与 `region` 互斥） |
| `region` | object | 否 | 逻辑裁剪矩形 `{ "x": i32, "y": i32, "width": 1..=7680, "height": 1..=7680 }`，自动钳位至虚拟屏边界（与 `window` 互斥） |

渲染与帧回调行为：

- 当会话挂载有 GPU 渲染器时（嵌套 GLES 或已连接的 DRM/GBM 会话），`agent.screenshot` 会先同步待导入的 DMA-BUF（含多平面缓冲区）并在 GPU 上完成离屏合成后回读编码为 PNG；仅在无可用 GPU 设备时回退到 Pixman 渲染器。
- 带有未决 frame callback 的 Agent Space 会按 60 Hz 虚拟刷新节拍自动持续投递帧回调；若请求时存在挂起回调、`advance_frame` 为 `#true`，或刚向该空间注入过输入尚未收到新帧提交，`agent.screenshot` 会立即推进回调并异步非阻塞等待客户端提交下一帧（超时上限 150 ms）后再渲染截图。

返回结果：`{ "space": "<handle>", "path": "<path>", "width": <i32>, "height": <i32>, "bytes": <usize> }`。

### 6.5 隔离剪贴板（`agent.clipboard.set` / `agent.clipboard.get`）

剪贴板操作仅作用于目标 Agent Space 独占的 `wl_seat`，不会读取或覆盖交互桌面剪贴板：

- **`agent.clipboard.set`**：
  - 请求参数：`{ "space": "<handle>", "text": "<utf8>", "mime"?: "<string>" }`。
    - `text`：长度 `0..=49152` 字节的合法 UTF-8 字符串，禁止包含 NUL（`\0`）。
    - `mime`：可选的非空 MIME 字符串（`<= 128` 字节，无空白字符和 NUL），默认 `"text/plain;charset=utf-8"`（使用默认值时会同时提供 `"text/plain;charset=utf-8"` 与 `"text/plain"`）。
  - 若当前空间处于人类独占 `takeover` 模式，则返回 `takeover_active` 错误。
  - 返回结果：`{ "space": "<handle>", "mime": "<string>", "bytes": <usize> }`。
- **`agent.clipboard.get`**：
  - 请求参数：`{ "space": "<handle>", "mime"?: "<string>" }`；省略 `mime` 时优先匹配 `"text/plain;charset=utf-8"`，其次 `"text/plain"`。
  - 返回结果：`{ "space": "<handle>", "mime": <string|null>, "text": <utf8|null>, "available_mimes": ["..."] }`。
  - 无选区或无匹配 MIME 时返回 `"mime": null`、`"text": null` 及当前 `available_mimes`。
  - 若客户端选区超过 `262144` 字节返回 `resource_limit`；非 UTF-8 内容返回 `unsupported_operation`。

### 6.6 窗口控制与虚拟屏调整（`agent.window` / `agent.resize`）

- **`agent.window`**：
  - 请求参数：
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "close" }`
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "move", "x": <i32>, "y": <i32> }`
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "resize", "width": <1..=7680>, "height": <1..=7680> }`
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "set_mode", "mode": "normal"|"maximized"|"fullscreen" }`
  - 目标 `window` 必须是当前已映射在 `space` 内的窗口（否则返回 `not_found`）。人类独占 `takeover` 期间返回 `takeover_active`；`move` 与 `resize` 仅支持 `normal` 模式窗口（否则返回 `unsupported_operation`）。
  - 返回结果：`{ "space": "<handle>", "window": "<window_handle>", "applied": <bool> }`。
- **`agent.resize`**：
  - 请求参数：`{ "space": "<handle>", "width": <64..=7680>, "height": <64..=7680>, "scale"?: <0.5..=4.0> }`。
  - 更新目标 Agent Space 虚拟 `wl_output` 的分辨率与缩放系数，刷新表面缩放偏好，并将该空间内已最大化或全屏的窗口重配到新的虚拟屏幕边界。
  - 返回结果：更新后的 `<agent_space_record>`。

### 6.7 视图控制（`agent.view`）

请求参数：

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `mode` | string | 是 | `"detached"`、`"preview"`、`"observe"` 或 `"takeover"` |
| `space` | string \| null | 非 `detached` 时必填 | 目标 Agent Space 句柄 |
| `exclusive` | boolean | 否 | 仅 `"takeover"` 模式使用，默认 `true` |
| `viewport` | object \| null | 否 | 自定义视口 `{ "x": f64, "y": f64, "width": f64 (>= 64), "height": f64 (>= 64), "output"?: string \| null, "radius"?: 0..=32 }`；无宿主时相对输出左上角，指定 `host_window` 时相对该窗口左上角 |
| `chrome` | boolean \| null | 否 | 是否绘制 Afar 内置顶栏与边框；未传 `viewport`/`host_window` 时默认 `true`，否则默认 `false` |
| `host_window` | string \| null | 否 | 承载视图的桌面交互窗口句柄（如 `"w1"`） |

返回结果：

```json
{
  "space": "<handle|null>",
  "mode": "<mode>",
  "exclusive": false,
  "chrome": true,
  "viewport": { "x": 0.0, "y": 0.0, "width": 1280.0, "height": 720.0, "output": "DP-1", "radius": 12 },
  "host_window": "w1",
  "content_rect": { "x": 0.0, "y": 0.0, "width": 1280.0, "height": 720.0, "output": "DP-1" }
}
```

### 6.8 错误码

- `invalid_params`：参数格式错误、尺寸/缩放越界、未知字段、`key_combo` 键名无效或重复、`pointer_scroll` 坐标未成对或增量为零。
- `not_found`：未知或非 Agent 空间句柄，或窗口未在该空间映射。
- `takeover_active`：人类独占接管启用期间拦截 AI `agent.input`。
- `no_focused_window`：在无聚焦窗口时调用 `text` 文本输入。
- `unsupported_operation`：文本含非 ASCII/不可映射字符，且聚焦表面未启用 `zwp_text_input_v3`。
- `locked`：会话已锁定（桌面常规操作在宿主 Seat 未激活时可能返回 `inactive`）。
- `launch_failed`：`agent.spawn` 子进程派生失败。
- `resource_limit`：应用启动工作队列已满。
- `internal_error`：Socket 绑定失败或 PNG 编码/写入失败。

---

## 7. `afar-ctl` 命令行参考

`afar-ctl agent <subcommand>` 封装了全部 Agent Space RPC 方法：

- `afar-ctl agent create --name <NAME> [--width 1280] [--height 720] [--scale 1.0] [--lifetime manual|owner_connection] [--idle-timeout <SECS>]`
- `afar-ctl agent list`
- `afar-ctl agent state --space <HANDLE>`
- `afar-ctl agent destroy --space <HANDLE>`
- `afar-ctl agent spawn --space <HANDLE> -- <PROGRAM> [ARGS...]`
- `afar-ctl agent screenshot --space <HANDLE> --output <PATH> [--advance-frame] [--window <WINDOW_HANDLE> | --region <X,Y,W,H>]`
- `afar-ctl agent click --space <HANDLE> --x <X> --y <Y> [--button left|right|middle] [--count 1..=3]`
- `afar-ctl agent drag --space <HANDLE> --from-x <X> --from-y <Y> --to-x <X> --to-y <Y> [--button left|right|middle] [--steps 8]`
- `afar-ctl agent motion --space <HANDLE> --x <X> --y <Y>`
- `afar-ctl agent key --space <HANDLE> --keycode <EVDEV> [--state pressed|released]`
- `afar-ctl agent type --space <HANDLE> --text <STRING>`
- `afar-ctl agent combo --space <HANDLE> --keys Ctrl+Shift+t`
- `afar-ctl agent scroll --space <HANDLE> [--x <X> --y <Y>] [--dx <DX>] [--dy <DY>] [--source wheel|finger|continuous]`
- `afar-ctl agent focus --space <HANDLE> [--window <WINDOW_HANDLE>]`
- `afar-ctl agent clipboard get --space <HANDLE> [--mime <MIME>]`
- `afar-ctl agent clipboard set --space <HANDLE> (--text <STRING> | --stdin) [--mime <MIME>]`
- `afar-ctl agent window close|move|resize|mode --space <HANDLE> --window <WINDOW_HANDLE> ...`
- `afar-ctl agent resize --space <HANDLE> --width <WIDTH> --height <HEIGHT> [--scale <SCALE>]`
- `afar-ctl agent preview --space <HANDLE>`
- `afar-ctl agent observe --space <HANDLE>`
- `afar-ctl agent takeover --space <HANDLE> [--shared]`
- `afar-ctl agent detach [--space <HANDLE>]`

交互工作空间命令（通过 `afar-ctl command`）：

- `afar-ctl command space.switch --slot <N>`
- `afar-ctl command space.step --direction prev|next`
- `afar-ctl --target <WINDOW_HANDLE> command window.move_to_space --slot <N>`

---

## 8. 验证范围与开放边界

- 已通过单元测试与进程内合成器客户端回归覆盖：
  - 按空间隔离的 Socket、`wl_output`、`wl_seat`、剪贴板/主选区及 `zwp_text_input_v3`（对照桌面客户端零干扰验证）。
  - 离屏渲染（`render_agent_space_elements`）、PNG 导出、`agent_view`（`preview`、`observe`、`takeover`）场景渲染、接管期间物理输入重路由及 `Super+Shift+Escape` 脱离热键。
  - `owner_connection` 断连自动清理、未查看空空间 `idle_timeout_secs` 超时回收，以及查看中的空间防误回收保护。
  - `afar-control` RPC 参数校验与 `afar-ctl` 全部子命令参数解析。
- 明确不在当前实现范围内的开放设计主题：
  - 任意层级空间嵌套、跨合成器重启的持久化会话恢复、多 Agent 并发写锁仲裁，以及按 Agent Space 独立隔离的 XWayland 实例。
