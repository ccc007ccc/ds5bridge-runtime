# 产品规格

[English](SPEC.md)

## 目标结果

一只 DualSense 通过蓝牙连接并启动 DS5Bridge 后，Linux 和应用应通过有线原生
DualSense 使用的标准接口访问它：

- 一个 Sony VID/PID `054c:0ce6` USB 父设备；
- `hid-playstation` 提供按键、触摸板、陀螺仪、电池、灯光、震动和自适应扳机；
- `snd-usb-audio` 与 Sony UCM 提供扬声器、耳机、音频触觉和麦克风；
- 直接访问 DualSense 的程序可使用原生 HID Feature 与输出报告。

应用不应需要 DS5Bridge 专用补丁或兼容层。

## 主机可见身份

生产设备必须公开实测有线 DualSense 的复合身份、HID 报告描述符和 UAC1 拓扑。
枚举前从当前实体手柄读取必需 Feature 报告，硬件版本、固件和校准数据原样透传。
只有公开的配对 MAC 会做确定性派生，避免真实蓝牙条目与虚拟 USB 身份冲突。

Sony 身份门默认关闭。只有描述符授权、Feature 缓存、FunctionFS 端点和必需的
音频/输出流水线全部健康后才能打开。

## 手柄选择

版本 1 的一个 daemon 实例只支持一只被 hook 的蓝牙 DualSense。没有手柄时报告
`no_controller`；存在多只候选时报告 `blocked`，不得猜测。实体 USB 手柄
永远不能作为桥接输入。

## HID 契约

- 有线输入报告：ID `0x01`，64 字节。
- 有线输出报告：ID `0x02`，48 字节。
- 必需 Feature 至少包括校准 `0x05`、配对 `0x09` 和固件 `0x20`；
  原生描述符声明且手柄支持的 Feature 应被缓存。
- 蓝牙输入按真实到达速率进入有界、丢弃最旧数据的队列；配对报告保持顺序，
  畸形或不完整报告不得进入。
- 虚拟高速 HID IN 端点声明 1 ms 上限。运行时支持固定 250 Hz、固定 500 Hz 和
  仅发送新报告的 realtime 模式，默认 realtime，切换时不重新枚举 USB。
- EP0 和 interrupt OUT 的有效原生输出都交给唯一的手柄写入线程。

## 音频与触觉契约

| 方向 | USB 平面 | 手柄平面 |
| --- | --- | --- |
| 播放 | 4 声道 S16LE/48 kHz，FL/FR/RL/RR | Opus 扬声器 + `0x39` 中的两路 3 kHz 触觉 |
| 录音 | 2 声道 S16LE/48 kHz | hook 侧信道中的私有蓝牙麦克风 Opus 帧 |

默认输出和输入跟随手柄插孔状态。运行时可强制内置扬声器、耳机、内置麦克风阵列、
耳机麦克风，或关闭某个方向。可听音频和 HD 触觉彼此独立。UCM 应从同一个 USB
父设备建立标准扬声器/耳机/触觉和麦克风/耳麦路由。

Linux 桌面客户端可保留不带触觉的扬声器/耳机便利 route，但在 emulated
controller 的 Windows USB Container 中不得注册为额外 render interface；唯一
Container-associated render endpoint 是四声道触觉 route。该规则只能匹配
DS5Bridge VHCI 声卡，不能影响实体 USB 手柄。

音频与手柄输出是必需路径。内部 PCM、ALSA control worker、codec、麦克风接收器
或 transmitter 任一失败，都必须拆除完整 USB 父设备；不存在“只输入”或合成
音频回退模式。

## 增益契约

- 遵守原生 UAC mute。
- 在原生 USB control 到蓝牙字段映射完全资格化前，观察 UAC volume 但不重复
  作为 PCM 增益应用。
- 扬声器 L/R、触觉 L/R 和麦克风校准相互独立。
- 默认都是 `0 mB`（0 dB、精确 1.0x）；unity 不得改变样本，非 unity 必须
  饱和而不是溢出。
- 传统震动、HD 触觉和自适应扳机是三个独立的 `-100%` 到 `+100%` 有符号调节项。
  三项默认中性值 `0%`，保留游戏原始力度；向左减弱，向右增强。
- 传统震动只缩放两路 rumble byte，HD 触觉只缩放后置音圈 PCM 声道；自适应扳机
  只缩放可识别官方效果中已有定义的力度字段，未知效果必须逐字节保持不变。
- 扬声器硬件增益默认自动值 `0`，只在发送时修改自己的手柄字段。

## 调度契约

延迟优先级：

1. 蓝牙输入到 USB HID IN，以及 USB control；
2. 自适应扳机、普通震动、灯光和其他状态输出；
3. 触觉音频；
4. 扬声器音频；
5. 麦克风录音。

输入不得等待 Opus、ALSA 或手柄输出。所有蓝牙写入只有一个 owner。字节完全相同
的状态可去重，但真实 USB 状态变化必须立即按顺序发送；迟到音频可丢弃，交互
状态不能排在过期音频后面。

默认每个双帧 `0x39` 的节奏是 `21,333 us`，手柄 buffer 字段默认 `96`。
延迟敏感 buffer 必须有界，只允许有限追赶；任何无界交接在被测量或替换前都属于
发布阻断风险。

每个调参项都作用于当前 session 并跨 daemon 重启持久化；修改设置不得重新枚举
USB 父设备，也不得丢弃无关的 host output state。

## 生命周期契约

- claim 与 gadget 对象只存在于 `/run` 和 ConfigFS。
- 先安装 claim，再回收 hook 的 HID 节点；不主动断开蓝牙或关闭手柄。
- 意外断连先拆 USB，并为同一地址的自然重连保留 claim。
- 显式停止先拆 USB，再归还 hook 的手柄。
- teardown 失败报告 `blocked`，在精确 stale recovery 成功前禁止自动重试。
- 不接管或删除外来/有歧义的 ConfigFS、FunctionFS、udev 或 ownership 对象。
- 内核模块缺失、不匹配或不健康时直接失败，不选择旧后端。
- idle disconnect 默认关闭，只能断开当前精确蓝牙设备，不挂起宿主，也不主动
  重连。
- `/var/lib/ds5bridge/settings.json` 是唯一持久运行偏好文件，必须版本化、
  私有、原子替换，畸形内容整体拒绝。
- 设置 schema 2 分别保存三路有符号反馈调节。schema 1 的触觉增益只迁移到 HD
  触觉，扳机削减迁移成负向自适应扳机调节，传统震动保持为零。
- 恢复默认由 daemon 按页面 scope 执行。输入页和音频页各用一次控制请求恢复该页
  显示的全部设置并保留其他页面；内核模块页只恢复内核加载策略。

## SteamOS 与 Linux 打包

Decky 和普通 Linux 用户态包由本仓库构建；内核模块来自独立内核仓库的精确目标
发布流水线，或为当前完整运行内核使用同源 builder 本地构建。本地源码计划按架构
绑定受审查 builder，不再预登记内核版本。任何可接受 bundle 都必须精确匹配内核
版本、架构、契约、SHA-256、ABI、依赖、ELF、完整 vermagic 和产品 Stage；项目
metadata 签名遵循显式可选策略且默认关闭。本地 `.ko` 默认不签名，强制可信模块
签名的宿主会阻止加载，不会被 DS5Bridge 降低安全策略。失败时除可恢复的
project-owned runtime state 外不改变系统。deb、RPM、Arch 的结构和生命周期逻辑
在 CI 验证，但该包级证据不代表另一发行版获得支持。

## 验收条件

产品只有在 SteamOS 实机上同时满足以下条件才算完成：

- 重复启动/停止/重连始终只有一个 USB 父设备和一张用户可见声卡；
- 按键、摇杆、触摸板和陀螺仪无可感知额外延迟；
- 未修改游戏中的自适应扳机和普通震动正常；
- 两路触觉、手柄扬声器和立体声耳机正常；
- 麦克风质量与延迟足以替代有线手柄；
- Steam Input、代表性原生/Proton 游戏及直接访问工具无需项目专用修改；
- 内核不匹配、daemon 崩溃和部分启动都能恢复，且不会影响 SteamOS 启动或
  修改无关设备。
