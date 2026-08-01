# 架构

[English](ARCHITECTURE.md)

DS5Bridge 只有一个生产后端，不保留功能较弱的回退路径：

```text
蓝牙 DualSense
  -> BlueZ + ds5-uhid-hook
  -> 隐藏的 hook HID 入口
  -> ds5bridged NativeSession
  -> ds5bridge_vhci + ConfigFS + FunctionFS HID + UAC1
  -> 一个 Sony 054c:0ce6 USB 父设备
       -> hid-playstation
       -> snd-usb-audio + Sony UCM
```

hook 的 UHID 设备只是内部蓝牙入口。游戏和桌面音频客户端只能看到原生 USB
复合设备。项目 WirePlumber 规则只处理 DS5Bridge 声卡，保留 Linux 的扬声器/
耳机便利路由，同时避免 Windows USB Container 接口把它们误当成额外渲染端点。

## 仓库和内核边界

主仓库负责蓝牙 hook、报告转换、claim/reconnect、FunctionFS HID、ConfigFS
组合、Opus/音频、daemon、控制协议、UI、普通 Linux 包，以及内核 bundle 的
选择、下载和本地构建编排。

独立 `ds5bridge-kernel` 仓库负责 `ds5bridge_vhci`、
`ds5bridge_gadget`、源码发布 builder、正式预编译的精确内核资格矩阵、资格测试
和可选签名流程。普通包不包含 `.ko`；可下载精确匹配的预编译产物，也可用同一
源码为当前运行内核本地构建。内核模块只提供虚拟高速 HCD/UDC、调度与项目 UAC
function；蓝牙策略、USB 描述符、Feature、Opus 和手柄逻辑留在用户态。

模块不进入启动关键路径。完整 `uname -r`、vermagic、架构、ABI 和 manifest
必须精确匹配；失败时桥接不可用，不切换到旧后端。

## 原生会话启动

启动顺序保证不公开半成品 Sony 设备：

1. 发现且只发现一只 hook 的蓝牙 DualSense。
2. 安装地址级临时 udev claim，只回收它的 hook HID 子节点，不断开蓝牙。
3. 获取原生 ownership lock，只恢复携带精确项目 marker 的对象。
4. 读取并校验必需 Feature；硬件/固件/校准不变，只派生公开配对 MAC。
5. 创建 ConfigFS 复合设备、打开 FunctionFS HID，并在 `connect_ready=0`
   时绑定项目 UDC。
6. 等待内部 ALSA PCM，启动全部必需音频、codec 和输出 worker。
7. 最后写入 `connect_ready=1`，此时才向主机公开 `054c:0ce6`。

第 7 步前任一失败都反向清理。首次启动失败会归还 claim；活动重连失败保留已有
claim，避免 Steam 在下一次重试前抢到新的隐藏节点。

## 数据路径

### 输入

hook 生成精确 64 字节有线格式输入。蓝牙 reader 与内核各使用四项、丢最旧的
有界队列，保留成对 burst 顺序且不制造无界延迟。用户态不做固定轮询；250/500
Hz 模式重复最新状态，realtime 只转发新状态并对空轮询 NAK。

### 输出

FunctionFS EP0 和 interrupt OUT 都接受原生有线输出，交给唯一 transmitter。
它独占蓝牙序列号、持久 set-state、麦克风握手和音频计数。交互状态优先；过期
音频丢弃，不能延迟扳机或震动。

### 音频和触觉

USB 四声道 S16LE/48 kHz 中，前 L/R 是普通音频，后 L/R 是两路触觉。engine
把 512 个 host frame 转为一个 Opus frame 和一个 64 字节触觉块，两个 frame
通过 `0x39` 发送。

hook 从地址级 Unix datagram 侧信道转发私有 `0x31` 麦克风 Opus。engine
解码为 mono，复制到原生双声道 UAC capture，并通过有界低延迟 buffer 写入内部
ALSA playback。

内部 mixer 镜像 UAC mute/volume。mute 在 PCM 边界执行；在真实映射完成前不把
UAC dB 再乘一次 PCM。项目校准独立、默认 unity。扬声器/耳机、内置/耳麦输入
可跟随插孔或被强制选择，音频与 HD 触觉开关独立。

传统震动、HD 触觉与自适应扳机还有三项互相独立的有符号力度调节。传统震动和
可识别扳机力度在发送时应用到最新 host 状态副本；HD 触觉使用独立的音圈 PCM
增益。每项中性值 `0%` 都保留游戏拥有的原始路径；扬声器硬件增益仍是独立覆盖。

## 所有权和关闭

`Supervisor` 拥有可重连 claim，`NativeSession` 拥有 gadget、FunctionFS、
ALSA 和 worker。阻塞启动/停止不在 phase lock 内执行。

意外断连或必需 worker 失败会拆除 USB，但为自然重连保留 standing claim；
显式停止先拆 USB 再归还手柄。运行对象只在 ConfigFS/`/run`。持久偏好只有
`/var/lib/ds5bridge/settings.json`，版本化、私有并原子替换。输入页和音频页各由
一次 scope-aware daemon 请求恢复默认值，因此前端不会把某一页恢复一半，也不会
覆盖其他页面拥有的设置。内核模块页通过同一版本化控制协议恢复单独持久化的加载
策略。

teardown 若不能证明 USB/ALSA 对象消失，就进入 `blocked` 并停止自动 attach。
显式 retry 必须先通过 ownership-aware recovery，绝不在不确定对象上再创建第二
个复合设备。

可选 idle disconnect 默认关闭，只观察按键、摇杆、扳机和有效触点，不把 sensor
或 sequence noise 当作活动。到期时只请求 BlueZ 断开当前精确手柄，不 suspend
宿主也不主动重连；standing claim 允许用户按 PS 键自然重连。

## 线程与优先级

| Worker | 唯一所有权 |
| --- | --- |
| Bluetooth input | 手柄读句柄与最新输入 |
| FunctionFS input/control/output | 对应 USB HID 端点 |
| ALSA workers | 内部 PCM 与 mixer |
| audio engine | Opus 与声道校准 |
| transmitter | 唯一蓝牙写入与全部输出状态 |

优先级依次是 USB control/input、扳机和状态输出、触觉、扬声器、麦克风。所有
阻塞操作都有有界 shutdown；FunctionFS data endpoint 使用 native AIO，在超时
时取消并回收精确 USB request，不把未实现的 endpoint `poll()` 当作完成信号。
蓝牙输入按真实到达速率转发。

## 进程与权限边界

`ds5bridged` 是长期 root 服务，拥有 hook、USB 拓扑和内核生命周期。Decky
backend 因 manifest 的 `root` flag 也以 root 运行，但只作为控制/bootstrap
客户端。Decky 更新和卸载都会停止插件进程，所以长期服务不能依赖插件进程存活。

Decky Loader 按文件位置执行根目录 `main.py`，且只把插件的 `py_modules` 目录
加入 Python module path。因此 DS5Bridge 的 Python bootstrap/purge 代码
组成其中私有的 `ds5bridge_backend` package。Decky 前端是适配 Steam 的纵向页面栈：概览
不拦截 B，每个子页通过 `Focusable.onCancelButton` 返回，每个交互项都是全宽
CommonUI 焦点行，下拉与滑杆保持左右调节语义。桌面 shell 保留较宽的 HTML 布局；
两个 shell 共享同一 core 状态、协议、校验和 bridge hook，只分离导航与控件呈现。

桌面 Tauri shell 是非特权进程。两个前端使用同一个版本化、逐行 Unix socket
协议；所有授权、所有权和状态校验都在 daemon 内，UI 按钮不是信任边界。

面板只公开固定的 status、install、daemon-start 和 setup-completion 动词，不接受
shell 片段或任意路径。安装写入不可变版本、验证精确 manifest、原子发布集成，并且
只启动管理 daemon；不会重启 Bluetooth、刷新 WirePlumber 或加载模块。

bootstrap 会把当前 boot ID，以及安装时 BlueZ 和 WirePlumber 的 systemd invocation
ID 写入经 schema 验证的 `/var/lib/ds5bridge/integration-activation.json`，并把同样
受验证的 `/var/lib/ds5bridge/integration-readiness.json` 置为待确认。daemon
加载并验证内核 bundle 后，“完成首次设置”先重启当前 SteamOS 用户的 WirePlumber，
再重启 Bluetooth。只有两个当前 invocation
ID 都不同于安装基线且 readiness 已确认，或二者都在后续 boot 中处于活动状态，才
认定集成生效。桥接入口与自动附加循环都会读取这个门禁，所以用户态更新后不能在旧
Bluetooth hook 尚未刷新时提前桥接。它们还会把固定的 systemd、Bluetooth 和
WirePlumber 文件与当前不可变版本逐项比较；集成缺失或被修改时失败关闭，并让概览
引导用户修复。因此页面刷新和 SteamOS 重启都恢复真实状态，不信任内存中的 UI
标记。bootstrap 与
daemon 的所有内核生命周期事务还共同持有
`/var/lib/ds5bridge/.bootstrap.lock`；构建、加载、停止或删除运行期间，用户态更新和
服务刷新会在停止 daemon 之前明确拒绝，不能截断长事务。Decky Loader
替换插件版本时也会调用同一个 backend 卸载 hook，因此 hook 只发布独立的延迟清理
任务，不同步修改宿主状态。新版本从 `_main` 取消任务；任务发现插件目录已经恢复时
也会拒绝继续。只有真卸载能超过宽限期，随后任务使用固定协议和已安装不可变版本，
依次删除受管模块、系统集成和通过 schema 验证的状态。“删除模块”事务仍保持较窄
语义：停止、卸载并清理管理器拥有的模块和构建状态，但保留用户态集成和普通设置；
插件目录只由 Loader 删除。

## 内核获取与回滚

内嵌 consumer contract 固定仓库、schema、metadata 签名策略、可选公钥、bundle
名、描述符 revision、模块 ABI、加载顺序和最低产品 Stage。

```text
请求桥接
  -> 识别发行版和当前完整内核版本
  -> 按配置的 metadata 策略获取并验证稳定索引
  -> 选择完整 uname -r + 架构
  -> 验证 manifest、hash、ELF、依赖与可选签名
  -> 没有产物时从源码计划解析当前内核本地构建
       SteamOS：下载或复用预制 builder，并获取精确 Valve headers
       其他 Linux：当前返回 local_build_steamos_only
  -> podman load 预制 builder，禁网双构建并验证同一合同
  -> 记录 pending
  -> 固定顺序加载并做健康检查
       成功：记录 ownership 与 last-known-good
       失败：反向卸载并隔离精确 manifest
```

缓存与状态位于 `/var/lib/ds5bridge/kernel`。未知 schema fail-closed。跨重启
遗留 pending 会隔离精确 manifest，避免无限重试可能崩溃的 bundle。稳定索引按
完整架构和内核版本 append-only，撤销通过新索引表达。项目 metadata 签名默认
关闭，严格部署仍可要求保留的 Minisign 信任链；关闭 metadata 签名不会关闭
hash、ABI、Stage、vermagic 或所有权验证。

SteamOS 是当前唯一开放的本地构建 provider。Debian/Ubuntu、RPM、Arch 仍共用
只读平台 probe 和用户态包契约，但能力层明确返回 `local_build_steamos_only`。
未来接入点固定在 `platform::Provider`、`HeadersSource` / `ResolvedHeadersInput`、
源码计划的 `provider + architecture` builder 选择和统一 `BuildExecutor`；新增
provider 不得复制或绕过 ABI、ELF、vermagic、可复现性与 Stage 校验。

## 必需验收

晋级需要全部满足：

- Rust/UI/打包门禁；
- 精确目标内核上的 HID、四声道 OUT、双声道 IN 和负载 teardown；
- 重复启动/停止后 HID、ALSA、UCM、PipeWire、KDE 对象不累积；
- `hid-playstation` 可见真实 Feature 和硬件信息；
- 游戏/Proton/直接访问工具无需项目补丁；
- 人工确认输入延迟、扳机、触觉、扬声器、耳机路由和麦克风质量。
