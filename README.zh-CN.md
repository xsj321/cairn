# Cairn

**一个用“组件”而不是“页面”搭建起来的 Kubernetes IDE。**

Cairn 是一个原生桌面应用，支持 Windows 与 Apple Silicon macOS。用 Rust 编写，界面由
[GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) 直接画在 GPU 上，
控件来自 [GPUI Kit](https://github.com/longbridge/gpui-kit)。
界面里没有 Electron、没有 Chromium、没有 webview，也没有 JavaScript 运行时：
窗口是一个原生进程，界面是编译出来的，不是解释出来的。

[English](README.md) | **简体中文**

![总览：集群健康度、资源表、详情抽屉、实时 fiber 数](docs/screens/overview.png)

Kubernetes IDE 该做的事，Cairn 都做——浏览所有资源、看日志、改 YAML、端口转发、
管理 Helm release、在 Pod 里执行命令。它与众不同的地方是**如何组装**，而这个差别在日常使用中
直接看得见：

| | |
|---|---|
| **天生可组合** | 每个面板、终端、端口转发都是一个组件 fiber，带显式声明的依赖与可回滚的卸载。停用集群组件，整个界面会按依赖顺序自行退场；再启用，它们自己回来——进程没有重启过。 |
| **低延迟来自架构** | 原生 Rust + GPU 渲染、列表虚拟化、按版本号决定是否重绘、集群 I/O 不占 UI 线程。即使集群很慢或连不上，界面依然可用。 |
| **懂你集群的 BYOK AI** | 自带 Key，四种 API 协议任选，用 `@` 附上真实对象，助手只能以操作卡片的形式提议 `delete` / `restart` / `scale`，由你确认。回复支持鼠标选中复制，每个代码块右侧有独立的 Copy 按钮。Key 只存在 Windows 凭据管理器里。 |

---

## 1. 天生可组合

多数 IDE 是一组固定页面，功能是焊上去的。Cairn 是一个装载组件的运行库，
界面只是这些组件运行起来的样子。

- **每个面板都是一个 fiber。** 打开面板即登记一次携带逆操作的效应；关闭时按 LIFO 依次撤回。
  没有逐面板的清理代码，也没有残留——状态栏的 fiber 数会回到打开之前。
- **依赖是声明的，不是手工连线的。** 面板只声明它需要 `cluster` 或 `catalog`，
  运行库决定它何时激活、何时退场。在 **Composition** 里停用集群组件，
  所有依赖它的面板会在同一瞬间退场；重新启用，它们自己加载回来。进程始终没有重启。
- **第三方组件是一等公民。** 一个组件就是 manifest 加代码，key 形如
  `vendor.package/name@major`，跨边界只传 schema + JSON。它不是特权插件 API：
  运行时它就是普通 fiber，与内置集群组件地位相同。
- **两种加载器，两级信任。** Windows 上原生 `.dll` 组件在进程内运行，必须带操作系统信任的
  Authenticode 签名（或固定 SHA-256）；macOS 目前只加载 `.wasm` 组件。
  `.wasm` 组件有真正的执行边界：只有两个经过能力检查的
  导入、没有 WASI、64 MiB 内存与指令预算，`loop (br 0)` 会陷入而不是卡死窗口。
- **组件可以只交付界面，不交付代码。** manifest 里的面板可以指向一棵声明式 JSON 视图树
  ——标题、键值、列表、徽标——由宿主用自己的主题渲染。第三方面板之所以和整个应用长得一样，
  是因为它们说的是设计令牌，不是像素。

这不是内部比喻。`crates/cairn-core` 是一个不懂 Kubernetes、也不懂 GPUI 的小运行库，
`crates/cairn-app` 是它的第一个真实应用。新增子系统不需要改动运行库。

**三十秒就能看到：** 打开 **Extend → Extensions**，停用 `acme.hello`，
观察依赖它的组件在同一轮里退场；或者打开 **Composition** 停用集群组件。

| | |
|---|---|
| ![组合检查器](docs/screens/composition.png) | ![扩展](docs/screens/extensions.png) |
| 组合检查器：状态、声明的依赖、解析到的提供者、实时事件流 | 扩展：逐组件启停，含级联退场 |

## 2. 低延迟来自架构

这里的快是结构性的，不是调出来的：

- **没有浏览器引擎。** 窗口由 GPUI 在 Direct3D 11 上完成布局与绘制。
  没有 DOM、没有 CSS 级联、没有渲染进程与 UI 进程之间的 IPC。
- **列表只画看得见的部分。** 所有长列表按固定行高虚拟化，滚动 5000 个 Pod 与滚动 5 个同价。
- **重绘是闸门，不是广播。** store 带版本号，窗口只有一个 220 ms 的泵，
  版本没变就不重绘。行缓存只在版本、命名空间或过滤条件真正变化时重建。
- **集群 I/O 从不阻塞窗口。** 凭据解析、API discovery 与首次快照都在工作线程上完成。
  连接一个缓慢或不可达的 API server 时界面照样可用，失败信息会带上所用的凭据，
  而不是只丢一个 `401`。
- **切换上下文不花代价。** 每个集群会话是独立的根上下文，有自己的 fiber、标签页与抽屉。
  切换会话不重连，也不丢状态。

更完整的说明（含失效机制与 store 的数据路径）见
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#3-why-performance-is-structural)。

## 3. 懂你集群的 BYOK AI

**Extend → AI Assistant** 是一方组件，走与其他组件完全相同的扩展规范——
停用它就退场，并关闭它拉起的子进程。

- **自带 Key。** Key 存在 Windows 凭据管理器（DPAPI）里，仅在受管子进程启动时读取一次，
  绝不写进项目文件、配置或日志。
- **四种协议，靠选择而不是靠猜。** Anthropic Messages、OpenAI Chat Completions、
  OpenAI Responses、Gemini API。选择协议即决定端点、请求体形状与鉴权头；
  Base URL 会按协议归一化，context window 与 max output tokens 可按模型配置。
- **它知道你说的是哪个对象。** 输入 `@` 可按名称、命名空间或类型附上资源，
  被附上的 YAML 会随问题一起发送（Secret 已脱敏）。什么都不附时，
  Cairn 会发送集群摘要、不健康的 Pod 与 Warning 事件。
- **流式输出，思考过程可见。** 推理单独显示在灰色区块；最终回答按 Markdown 渲染
  （标题、列表、表格、代码、行内强调）；请求失败时显示网关返回的 HTTP 状态与消息，
  而不是一个空白气泡。
- **提问是对话的一部分。** 运行时调用 `ask_user_question` 时，侧栏展示选项与自定义输入框，
  在回答之前这一轮保持等待。
- **输入框自动换行，@ 检索支持空格。** 长文本会自动折行并撑高输入框（`Shift+Enter` 换行）；
  `@` 检索同时匹配“类型 名称”和“命名空间/名称”，输入 `@Pod ledger` 不会在空格处中断。
  思考内容同时兼容原始与打包后的 `reasoning-chunks` 记录。
- **操作是提议，不是惊喜。** 模型只能提议 `delete`、`restart`、`scale`，以卡片和输入框上方的
  固定确认条呈现；第一次点击是上膛，第二次才执行。对真实集群的写入是真实 API 调用，
  界面会明确说明不可撤回。
- **侧栏可拖宽，输入法可用。** 拖动左边缘改变宽度并跨重启保留；输入框注册了 IME 处理，
  中文等输入法的组合与上屏不会再丢字。
- **运行时随包提供。** `runtime/python` 内含 CPython 3.12 与 DSH SDK，
  不需要 pip 安装、不需要另装 Python、首次使用也不下载。

配置（协议、端点、模型、限额）持久化在 `%LOCALAPPDATA%\Cairn\ai\config.json`，升级后保留；
Key 不在这个文件里。

| | |
|---|---|
| ![AI 侧栏](docs/screens/ai-dock.png) | ![BYOK 设置](docs/screens/ai-byok.png) |
| Copilot 式侧栏：工作区变窄，而不是被遮住 | BYOK：协议、端点、模型与限额 |

配置步骤、操作白名单与安全边界见 [docs/AI.md](docs/AI.md)。

---

## 你能得到什么

**集群**

- 像 `kubectl` 一样读取 kubeconfig：客户端证书、Bearer token、basic auth、`auth-provider`，
  以及 `exec` 插件（`aws eks get-token`、`gke-gcloud-auth-plugin`、`kubelogin`、`oidc-login`），
  token 过期会自动刷新。设置里可以额外指定 kubeconfig 文件，它们先于 `KUBECONFIG`
  与 `~/.kube/config` 读取。
- 通过 Scoop 安装的插件在 Cairn 继承 Windows RedirectionGuard 时也能工作：如果 Scoop shim
  无法穿过 `current` 联接点，Cairn 会解析该联接点并直接运行 shim 的目标程序。
- API discovery：CRD 与内置类型一起出现在 Catalog 里，可以列出、可以同步。
- 每种资源独立 Kubernetes watch，带 `resourceVersion` 游标；`410 Gone` 自动重新 list，服务器或
  代理不支持 watch 时如实降级为轮询。Store 按身份、类型、命名空间、owner 和 node 建索引，
  列表和关系查询不再每次重绘都扫描整个快照。
- 多集群热栏：每个会话是一个根上下文，有自己的 fiber、标签页、抽屉与 AI 会话。
  一键切换，不重连。扩展面板可以固定到同一栏，从任何分区直接打开。
- 一键 **DEMO / LIVE**。顶栏徽标始终标明当前是哪一个，Cairn 不会把模拟数据当作真实数据展示。

**浏览与操作**

- 资源抽屉的标题旁有复制按钮，可直接复制资源名。
  Pod 抽屉还带有按时间倒序排列的相关 Event 列表，并可独立滚动。
  YAML 编辑器改为代码编辑器，编辑时实时高亮、显示行号，支持 `Ctrl+F` 搜索和原生复制粘贴。
  Delete 与 Rollback 按钮点击后进入进行中状态，并等待资源状态反映操作结果后恢复；删除完成后自动关闭抽屉。
- Pod 日志默认定位到最新一行；过滤词在行内高亮，其余文本保持可读。
  Tab 栏左右箭头只在页签超出宽度时亮起，可按页左右滚动。
- Pod、Service、EndpointSlice 在列表和抽屉中展示监听端口。抽屉标题栏或端口行旁的 Forward 会在侧边栏内展开本地端口输入框；启动后注册为会话级转发、在该对象下方列出活动转发，并在监听就绪后自动用默认浏览器打开本地地址。每条转发是由工作区持有的组件 fiber，显示 ready/重试状态、按上限退避重连，停止、切换/停用集群或关闭会话都走同一个卸载逆操作。Network 二级菜单中的 Port forwards 页面集中列出当前会话的转发并提供 Open/Stop；模拟集群拒绝启动，缺少 `kubectl` 时会明确报错，而不是看起来像按钮没反应。
- 展开的指标折线图每个指标独立保存时间区间（30m/1h/3h/8h/12h）；存在 Prometheus provider 时按所选区间查询历史，否则沿用内存中的实时样本。每个 container 的 CPU/内存卡片也可展开，并查询该容器的历史；requests、limits、capacity 阈值用与图例同色的虚线表示。Pod 的 CPU/内存迷你图与展开按钮靠右对齐；抽屉文字进入同一选区，可用 Ctrl/Cmd+C 复制。
- 资源表：按资源类型展示有意义的列，支持排序、过滤、命名空间筛选与跨重启保留的列偏好。
  默认列宽按内容自适应，手动拖过的列固定为操作员宽度；拖动一条分隔线只改该列，超出可用宽度的
  次要列从右侧收起。行支持复选框 / Ctrl / Shift 多选、复制、批量删除与重启，以及悬停 `…` /
  右键上下文菜单。批量删除与重启需要第二次确认，且确认只绑定到当时选中的精确对象集合，失败结果
  会如实显示而不是丢弃。单击行将详情抽屉以覆盖层打开，默认占内容区一半，可拖动调整 50%–100%，
  不再挤压背后的表格列。命名空间筛选支持搜索与多选。
- 集群后台并行执行 API discovery 与首次同步，初始连接失败按退避重试最多五次；其余 kubeconfig
  上下文会列为会话，但工作区、集群 worker 与 AI 句柄只在首次切换过去时才创建；AI 的 Python
  探测与 DSH 子进程也只在第一次使用助手时才启动。支持上下文别名、可收起/展开的左侧资源栏、
  跟随主题的自定义标题栏，以及自动或手动 UI 缩放（75%–200%），偏好跨重启保留。
- Pod 与 Node 的列表和抽屉统一用毫核展示 CPU（始终带 `m`，不会出现没有单位的核心小数），
  内存用 MiB/GiB，并展示 Prometheus 的网络收发速率；抽屉图表标注 Pod 的 requests/limits 位置，
  以及 Node 的 capacity、总 requests 和总 limits 位置。CPU、内存和网络每一行右侧都有展开按钮，
  可查看最近 30 分钟、1 小时、3 小时、8 小时或 12 小时的折线图（默认 1 小时），每 30 秒刷新；
  每个对象的历史保留 12 小时。可同时展开多张折线图。Pod 图叠加 requests 和 limits；
  Node 图叠加该节点全部 Pod 的 requests/limits 累加值以及 capacity。Prometheus 速率查询统一使用 1 分钟窗口。没有采集到数据时显示 `—`，
  不伪造 0。
- 详情抽屉：元数据、标签、容器、conditions、rollout、routing、事件与高亮 YAML。
  **编辑后 Apply** 在 LIVE 上走真实 `PUT`。值可一键复制，`kubectl apply` 留下的
  last-applied 配置会单独展示。拖动左侧边缘可以改变宽度，宽度会跨重启保留。
- Pod 的每个容器一张卡片：状态、重启、镜像、端口、挂载、探针、requests/limits、
  实时 CPU/内存与 sparkline。
- 用量数据默认来自 `metrics.k8s.io`，也可以来自 Prometheus：设置里填端点，或自动发现
  `prometheus-k8s` / `prometheus-operated` / `prometheus-server` 服务并用 `kubectl`
  在本地转发。没有人应答时卡片会如实说明，而不是画一条让人安心的空曲线。
- 常用类型有专门视图：Job/CronJob、Service、Ingress、RBAC、ConfigMap、Secret（默认掩码，
  可在本地解码；TLS PEM 会解析出 subject、issuer、SAN、序列号与有效期，并标出过期证书）、
  PVC/PV、HPA、Node。
- 有意义的写操作：删除（二次确认）、经 `/scale` 子资源扩缩容、用 `restartedAt` 注解重启，
  以及从 ReplicaSet 历史回滚 Deployment——与 `kubectl rollout undo` 一样整份替换 template。
- **Create**：从 YAML 模板创建任意对象（`Ctrl+K → New resource`）。

**排障**

- **日志**：走 `pods/log`，支持容器选择、Previous、级别着色、文本过滤、跟随/暂停、行数统计。
- **终端**：在 Pod 内运行真正的 pty，走 Kubernetes WebSocket 通道协议
  （`v4.channel.k8s.io`），带 VT 模拟器、真彩色、滚动历史与实时窗口尺寸协商，
  `vim`、`top`、`less` 都能正常使用；会话结束会说明原因。
![终端：真正的 pty、ANSI 颜色与已协商的窗口尺寸](docs/screens/terminal.png)

- **端口转发**：每条转发都是一个组件 fiber，卸载时结束自己的子进程——
  停止、关闭面板、停用集群都收敛到同一个 retire。
- **指标**：来自 metrics-server，折回对象上，表格、节点条与总览读同一个来源。
  没有 metrics-server 时卡片会直说，而不是画一条假装零负载的平线。
- **事件**：按对象查看；命令面板（`Ctrl+K`）可搜命令、类型，以及所有已打开会话中对象的
  真实名称、命名空间与标签。

**交付**

- **Helm**：直接从 `helm.sh/release.v1` Secret 读 release，同名只显示最新 revision，
  保留完整历史；LIVE 上通过本机 `helm` CLI 执行 install / upgrade / rollback / uninstall。

**看见机制本身**

- **Catalog**：集群服务的全部资源类型，带对象计数。
- **Composition** 检查器：fiber 状态、声明的依赖、解析到的提供者、已安装的绑定与实时事件流。

## 安装

### Windows 安装包（推荐）

从 [Releases](https://github.com/youjia0721/cairn/releases/latest) 下载
**Windows x64 安装包** 并运行。

- 按用户安装到 `%LOCALAPPDATA%\Programs\Cairn`：不需要管理员权限，不弹 UAC。
- 创建开始菜单快捷方式（桌面快捷方式可选），在「应用和功能」里注册卸载程序。
- 安装后约 250 MB，大部分是 AI 面板自带的 CPython 运行时。
- 要求：**Windows 10 或 11，x64**。启动不依赖 Rust、Python 或 `kubectl`。
  Cairn 自带 Python，只在 exec、端口转发和 Helm 写操作时才调用 `kubectl` / `helm`，
  缺失时会明确说明。

### macOS（Apple Silicon）

下载 `Cairn-0.1.6-macos-arm64.dmg`，打开后把 `Cairn.app` 拖到窗口里的
**应用程序**快捷方式上即可安装。要求 **macOS 14 或更新版本**、Apple Silicon
（内置 DSH 运行时声明的平台是 `macosx_14_0_arm64`）。

这个包只做了 ad-hoc 签名、**没有公证**，所以首次双击会被 Gatekeeper 拦下。
可以右键点击应用选择「打开」，或者执行一次：

```sh
xattr -dr com.apple.quarantine /Applications/Cairn.app
```

macOS 包由 `macOS` 这条 GitHub workflow 在 Apple runner 上编译、打包并做 ad-hoc 签名。
exec、端口转发与 Helm 写操作仍然需要本机的 `kubectl` / `helm`，与 Windows 相同。

### 便携版

解压 Windows x64 便携包到任意目录，运行 `Cairn.exe`。
`runtime/` 与 `extensions/` 必须与它放在一起——它们相对可执行文件解析，而不是工作目录。

### 从源码

```bash
git clone https://github.com/youjia0721/cairn.git && cd cairn
./scripts/run.sh
```

Release 构建需要 Windows SDK 的 `fxc.exe`，因为 GPUI 在构建期预编译 shader；
`scripts/build-release.ps1` 会定位它，找不到时说明要装什么。本仓库的构建目标是
`x86_64-pc-windows-gnu`（见 `.cargo/config.toml`）；如果机器上有 Visual Studio Build Tools，
删掉该 target 段并把 toolchain 改回 `stable` 即可。

### 首次运行

Cairn 启动时连接 kubeconfig 里的 `current-context`，和 `kubectl` 一致。
没有 context 时它**保持断开**并说明原因，而不是编造一个集群。想在没有集群时看界面，
就显式要求内置模拟集群：

```bash
CAIRN_CONNECT=demo ./dist/Cairn.exe
```

也支持 `CAIRN_CONNECT=<context>` 与 `CAIRN_CONNECT=auto`，`KUBECONFIG` 可指向另一个文件。
指定了不存在的 context 会给出提示，绝不会静默假装成功。

### 窗口打不开时

`failed to open window: … Creating DirectX renderer` 表示 GPU 层启动失败——
常见于虚拟机、远程桌面会话，或使用 Microsoft Basic Display Adapter 的机器。

```bash
Cairn.exe --diagnose
```

会在不打开窗口的情况下打印渲染环境事实（会话类型、屏幕尺寸、`d3d11.dll` / `dxgi.dll` /
`dcomp.dll` 能否加载、shader 是否在构建期嵌入）。同样的报告和完整错误链会写入
`%APPDATA%\cairn\startup.log`。

## 明确的边界

Cairn 宁愿说「未实现」，也不伪造结果：

- **终端要求 Kubernetes 1.30 或更新版本。** Exec 直接使用 WebSocket 通道协议，而不是调用
  `kubectl`，这正是它能拿到真 pty 的原因；但 1.30 之前的 API server 只提供 SPDY。
  Cairn 会如实报告这次拒绝，而不会悄悄退回逐条命令的模式。从 1.35 起，WebSocket 升级还需要
  在 `pods/exec` 上具备 `create` 权限（除 `get` 之外）。
- **Watch，失败时如实降级轮询。** 每种资源通过带 `resourceVersion` 的 watch 流式接收事件并
  逐条应用；服务器或代理在连续失败后无法保持 watch 时，先做一次最终 relist，再把该资源切换到
  每 3 秒轮询，状态栏会标明当前实际使用哪条路径。
- **Prometheus 的自动发现基于 Service 约定。** Cairn 列出 Service，识别 Operator 与常见
  chart 的命名和标签；它不读取 `monitoring.coreos.com` 资源，不发现 GKE Managed Prometheus，
  也不使用 recording rules。发现到的服务通过 `kubectl port-forward` 子进程访问，因此自动模式
  需要 PATH 上的 `kubectl` 以及 `services/portforward` 的 `create` 权限；缺少任一项时设置页
  会说明原因，metrics-server 继续负责指标。
- **传输层是委托的。** 端口转发与 Helm 写操作调用本机 `kubectl` / `helm`；
  Cairn 自己既不实现 SPDY 多路复用，也不实现 Helm 的 chart 渲染。两者在 DEMO 上直接禁用，
  而不是模拟。
- **原生组件没有沙箱，且目前仅限 Windows。** `.dll` 组件以宿主信任运行——只有进程边界
  才能改变这一点——而原生加载器在 macOS 上还没有实现。`.wasm` 组件在两个平台都能加载，
  使用同一套 SHA-256 固定策略；随包发行的组件里没有任何一个依赖原生模块。
- **不支持 `insecure-skip-tls-verify`。** Cairn 会失败，并提示提供 CA。

这些都位于组件边界之内：补上它们不需要改动 `cairn-core`。
与 Freelens 2.1 的逐项对比（哪些设计值得借鉴）见 [docs/FREELENS.md](docs/FREELENS.md)。

## 测试

```bash
cargo test --workspace --exclude cairn-ext-sample
```

工作区共 241 个测试，全部通过：运行库的可组合性定理（LIFO 卸载、Theorem 70 顺序、
reconciliation 不动点、hot swap 回滚）、Kubernetes 客户端对本地 HTTP 服务器的行为
（list 解析、CRD discovery、指标折算、凭据与 401 路径）、组件边界（key 命名、schema 校验、
能力拒绝、原生与 WASM 加载器、信任策略）、AI sidecar 协议，以及 UI 的纯函数。

## 文档

| | |
|---|---|
| [AGENTS.md](AGENTS.md) | 有约束力的工程契约：公理、反模式、自检清单 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 论文如何变成产品；分层与可替换点 |
| [docs/EXTENSIONS.md](docs/EXTENSIONS.md) | 第三方组件规范 v1，含 WASM ABI |
| [docs/AI.md](docs/AI.md) | AI 配置、协议、操作白名单、安全边界 |
| [docs/FREELENS.md](docs/FREELENS.md) | 与 Freelens 2.1 的对比及由此得出的路线 |

仓库结构：

```
crates/
  cairn-core/   运行库：上下文、效应、余效应、fiber 状态机、声明式装载器
  cairn-kube/   Kubernetes 领域：对象模型、store、模拟集群、kubeconfig
  cairn-ext/    组件边界：manifest、key 命名空间、值协议、加载器
  cairn-ai/     BYOK AI 组件：DSH 子进程、会话状态、操作提议
  cairn-ui/     主题与控件库（表格、标签页、代码视图、日志视图、输入框），基于 GPUI Kit
  cairn-app/    IDE 本体：工作台、导航、面板、检查器
```

依赖单向：`cairn-core` 既不懂 GPUI 也不懂 Kubernetes，`cairn-ui` 不懂 Kubernetes，
`cairn-ai` 不懂 GPUI。

## 许可证

[Apache License 2.0](./LICENSE)。分发或发布修改版本时需在根目录保留 `LICENSE` 文件。
