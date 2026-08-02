# 架构

[English](ARCHITECTURE.md)

DS5Bridge Runtime 由一个特权 Linux 前台进程和一个独立的 BlueZ preload
库组成。它刻意不是完整的终端用户应用。

```text
bluetoothd
  +-- libds5bridge_bluez_hook.so
        +-- 创建私有、只保留 raw 通道的 UHID 传输
        +-- 把蓝牙报告改写为 runtime 使用的有线封装
        +-- 把麦克风 Opus 帧发送到 <runtime-dir>/mic-*.sock

ds5bridge-runtime
  +-- 占用一个经过 hook 的手柄
  +-- 读写其 hidraw 节点
  +-- 创建一个 ConfigFS 复合设备和 FunctionFS HID 通路
  +-- 通过 ALSA/Opus 桥接扬声器、触觉和麦克风
  +-- 暴露 <runtime-dir>/control.sock
  +-- 保存 <state-dir>/settings.json
```

## 仓库边界

本仓库只负责可复用 runtime：

| Crate | 职责 |
| --- | --- |
| `ds5bridge-core` | 纯协议、USB 描述符、telemetry 和诊断原语 |
| `ds5bridge-linux-io` | hidraw、FunctionFS、手柄访问和单写者传输 |
| `ds5bridge-audio` | ALSA、Opus、固定缓冲与音频/触觉处理 |
| `ds5bridge-runtime` | 原生会话、supervisor、持久化和控制 socket |
| `ds5bridge-bluez-hook` | 运行在 BlueZ 进程内的 fail-open hook |

所有系统定制产品逻辑由下游仓库负责：模块交付、服务监督、权限、持久 udev/
WirePlumber 策略、界面、更新和卸载。

## 会话启动

启动顺序保证半成品 USB 手柄不会被主机看到：

1. 在 UHID sysfs 树下发现且只发现一个 DS5Bridge 私有传输。
2. 建立按蓝牙地址限定的临时 claim，使只有 runtime 能打开 hidraw。
3. 获取所有权锁，只恢复带有精确 runtime 标记的拓扑。
4. 读取必需 Feature 报告并生成不冲突的虚拟 MAC。
5. 创建 ConfigFS function、挂载 FunctionFS 并打开两个 HID 端点。
6. 绑定项目 UDC，但保持 `connect_ready` 关闭。
7. 等待内部 `DS5BridgeInt` ALSA 设备并启动全部必需传输/音频 worker。
8. 打开 `connect_ready`，主机侧才看到原生 USB 复合设备。

任何失败都会回滚本次创建的对象。若 teardown 无法证明清理完成，supervisor
进入 `blocked` 并暂停自动重连，直到显式的所有权校验恢复成功。

## 数据通路

输入是事件驱动的。Hook 在一个 vendor-defined `BUS_VIRTUAL` UHID 设备上把
蓝牙报告转换成有线格式。该内部描述符只注册 hidraw，不注册手柄、触摸板、
电池、LED 或 Sony 控制器。Runtime 从 hidraw 读取并通过 FunctionFS 发布；
只有最终 VHCI 复合设备使用 Sony `054c:0ce6` 并绑定 `hid-playstation`。固定
250/500 Hz 模式可以重复最近状态，`realtime` 每个新状态只发送一次。

所有手柄输出由一个 writer 发送。普通震动、灯光、自适应扳机、扬声器包和触觉
共享序列号与持久 set-state，不允许多个生产者独立写蓝牙节点。队列有界，陈旧
音频会先于交互状态被丢弃。

USB 音频为 S16LE 48 kHz：四路播放（扬声器左/右、触觉左/右）和两路麦克风
采集。内置单声道扬声器遵循系统 DualSense UCM 的 `Channel0 1`，直接采用原始
播放声道 1，不与静音的声道 0 求平均；仅为固定双声道 Opus 编码器复制一份。
插入耳机后才把原始声道 0/1 作为真正的立体声。ALSA 播放/采集、扬声器 Opus
编码、麦克风 Opus 解码和手柄 transmitter
彼此独立执行，每份 codec 状态只归一个 worker。PCM 与麦克风帧使用固定容量
SPSC ring，编码后的扬声器帧对使用预分配、有界、满时丢最旧项的队列。输入热
路径不分配音频缓冲、不等待 codec；蓝牙写入也不持有音频队列锁。

## 进程与路径所有权

Runtime 只以前台方式运行，不 daemonize、不 fork 服务、不安装自己，也不猜桌面
用户。下游监督器必须提供：

- 绝对路径、root 所有的 `--runtime-dir`，存放 socket、锁和 FunctionFS；
- 绝对路径 `--state-dir`，存放私有设置；
- 可选且精确的 `--control-uid`；
- 已加载的兼容内核模块和 BlueZ hook 集成。

Runtime 只创建和删除精确会话对象：自己的 ConfigFS gadget、FunctionFS 挂载、
所有权标记、麦克风 socket、控制 socket 和按手柄限定的临时 udev claim。未知或
外来对象一律不删。

## 线程与性能

数据通路使用普通线程和有界交接结构，不引入 async executor。

| Owner | 工作 |
| --- | --- |
| 蓝牙输入 | hidraw 读取和最新状态发布 |
| FunctionFS input | USB interrupt IN |
| FunctionFS control | EP0 Feature/Get/Set |
| FunctionFS output | USB interrupt OUT |
| ALSA capture/playback/control | 内部 PCM 传输与 mixer 状态 |
| 扬声器 codec | 声道校准、重采样和 Opus 编码 |
| 麦克风 codec | Opus 解码和麦克风校准 |
| Transmitter | 唯一手柄 writer |
| 控制客户端 | 热路径之外的状态/设置 |

多个 worker 同时可运行时，由 Linux 调度器把它们分配到可用 CPU 核心。本项目
不强制绑核或实时优先级：同一处理器还可能在运行游戏，固定放置反而可能加重争
用。空闲 worker 通过不会丢事件的通知休眠，不采用单片机式忙轮询。

Telemetry 只读取 relaxed atomic 快照。控制客户端不能阻塞手柄或音频 worker，
每个订阅客户端都有独立、有界的写循环。

## 稳定边界

- 功能：[`../contracts/features.v1.json`](../contracts/features.v1.json)
- 控制面：[`CONTROL_API.md`](CONTROL_API.md)
- 内核对象：[`KERNEL_INTERFACE.md`](KERNEL_INTERFACE.md)
- 产品接入：[`DOWNSTREAM_INTEGRATION.zh-CN.md`](DOWNSTREAM_INTEGRATION.zh-CN.md)

蓝牙报告细节和实测原生 USB 拓扑保留在 [`PROTOCOL.zh-CN.md`](PROTOCOL.zh-CN.md)
与 [`NATIVE_USB_BASELINE.zh-CN.md`](NATIVE_USB_BASELINE.zh-CN.md)。
