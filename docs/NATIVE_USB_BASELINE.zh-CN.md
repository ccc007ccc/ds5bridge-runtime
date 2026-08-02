# 原生 DualSense USB 基线

[English](NATIVE_USB_BASELINE.md)

本文件把实测 USB 行为与 DS5Bridge 适配的蓝牙传输分开。原始抓包位于被 Git
忽略的 `captures/`，可重复采集脚本是
`scripts/capture-dualsense-baseline.sh`。

## 安全与范围

采集器只读 sysfs、udev、hidraw Feature、ALSA/UCM 和 PipeWire，不发送
`SET_REPORT`、配对、固件命令、音频，也不 grab 输入。目录权限为 `0700`，
因为 Feature 含设备 MAC 和校准数据。

```sh
./scripts/capture-dualsense-baseline.sh
```

## 2026-07-27 实测手柄

两只不同硬件 revision 的 DualSense 拥有相同主固件与能力版本。公开文档不保留
实体 MAC：

| 手柄 | Hardware info | Generation / trial | Firmware | Update |
| --- | ---: | ---: | ---: | ---: |
| A | `0x00000810` | `0x08 / 0x10` | `0x0110002a` | `0x0630` |
| B | `0x00000414` | `0x04 / 0x14` | `0x0110002a` | `0x0630` |

二者 build date 都是 `Jul 4 2025`，USB/HID 描述符一致；这不是对所有音频、
触摸、运动、灯光、扳机和 Feature 的完整跨 revision A/B。

## USB 身份与拓扑

| 字段 | 原生值 |
| --- | --- |
| VID/PID | `054c:0ce6` |
| USB | 2.0 high speed，480 Mbit/s |
| Device version | `0x0100` |
| Manufacturer | `Sony Interactive Entertainment` |
| Product | `DualSense Wireless Controller` |
| Serial | 无 |
| USB descriptor | 245 字节，SHA-256 `8575effbce04e66d452ef0219fce7f9eee96fc8d6dc554b5199c1676f8eeb935` |
| HID report descriptor | 289 字节，SHA-256 `4f48767516627510521512af13c20a064877465122b7bcc7cac1f3b608d37994` |

本内核的 sysfs `descriptors` 虽报告固定 `st_size=65553`，顺序读取实际在
245 字节 EOF。采集器用 `dd` 真正读取并与 `lsusb -v` 对照。
`crates/ds5-usb` 用测试锁定 hash、边界、接口顺序、端点和短 Feature Unit。

配置包含四个接口：

| 接口 | 功能 | 端点 |
| ---: | --- | --- |
| 0 | UAC1 Audio Control | 无 |
| 1 | 播放 | `0x01` adaptive ISO OUT，S16LE/48 kHz/4ch，392 bytes，1 ms |
| 2 | 录音 | `0x82` asynchronous ISO IN，S16LE/48 kHz/2ch，196 bytes，1 ms |
| 3 | HID 1.11 | `0x84` IN + `0x03` OUT，interrupt，64 bytes |

播放 channel map 是 `FL, FR, RL, RR`，录音是 `FL, FR`。

## 原生音频控制

| Feature Unit | 控制 | Raw 1/256 dB | ALSA |
| ---: | --- | ---: | ---: |
| 2 | playback volume | `-25600..0` | `0..100`，`-100..0 dB` |
| 2 | playback mute | 反向 boolean | off/on |
| 5 | capture volume | `0..12288` | `0..101`，`0..48 dB` |
| 5 | capture mute | 反向 boolean | off/on |

Linux v6.16.12 的公开范围推导出播放 resolution 256、录音 resolution 122。
Native composite 使用这些值。录音 `GET_RES` 尚未在自然枚举时保留 raw
usbmon payload；不能为了采集而解绑正在使用的 `snd-usb-audio`。

## 原生 HID

`hid-playstation` 创建主手柄、运动传感器、双触点触摸板、耳机插孔开关、
battery、RGB 和五个 player LED。

描述符声明输入 `0x01`、输出 `0x02`，以及 Feature：

| ID | 长度（含 ID） |
| --- | --- |
| `05,08,09,0a,0b,0c` | `41,48,20,27,42,42` |
| `20,21,22` | `64,5,64` |
| `80..85` | `64,64,10,64,64,3` |
| `a0` | `2` |
| `e0` | `64` |
| `f0,f1,f2,f4,f5` | `64,64,16,64,4` |

`0x05` 是运动校准，`0x09` 是配对/MAC，`0x20` 是 build、硬件、固件和
能力版本。蓝牙报告末四字节是 seed `0xa3` 的 CRC，USB 为四个零。hook 验证
CRC 后保留实体字段，只转换尾部；未知 ID、错误长度或错误 CRC 不得伪造。

## 私有 hook 与原生后端的复现范围

早期资格构建曾临时让 hook 后的 UHID 源使用完整 Sony USB 身份，以便用
`hid-playstation` 验证报告转换与 Feature 数据。生产路径不再公开该源：它改用
项目私有的 `BUS_VIRTUAL` 身份和 207 字节 vendor-defined 描述符，只注册
hidraw，不注册输入子设备、电池、灯光或第二个 Sony DualSense；当前手柄自己的
硬件/固件数据仍原样保留。

UHID 本身不能创建 USB 父设备、USB Audio 或 ISO 端点。当前 native candidate
通过项目 HCD/UDC，把实测 UAC1 与 FunctionFS HID 放在同一 USB 父设备下；
只有这个最终 VHCI 复合设备允许公开 Sony `054c:0ce6`。
2026-07-28 的受控 Sony session 通过了描述符 hash、`iSerial=0`、
`hid-playstation` Feature、四个输入子设备、battery/LED、主机 USB 声卡和
Sony UCM。

这些是资格证据，不是发布完成声明。游戏/Proton/社区工具、实体耳机插拔和人工
听感/触觉仍是独立门槛。

## 参考

- <https://controllers.fandom.com/wiki/Sony_DualSense>
- <https://developer.apple.com/documentation/GameController/GCDualSenseAdaptiveTrigger>

公开资料用于核对语义；wire bytes 仍以本项目实测为准。
