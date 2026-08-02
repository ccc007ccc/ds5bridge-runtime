# 蓝牙协议

[English](PROTOCOL.md)

`crates/ds5-protocol` 负责字节布局和纯转换，`ds5-transport` 负责节奏、
计数器和唯一手柄 writer。通过资格验证的抓包与可执行测试向量是事实来源；社区
固件只在与实测一致时作为辅助证据。

## 输出封装

大部分输出报告在 `[report id][sequence]` 后由 tagged block 组成：

```text
tag = base_id | 0x80    一个 block
tag = base_id | 0xC0    两个连续 block
```

| Base | Block |
| --- | --- |
| `0x10` | 63 字节持久 set-state |
| `0x11` | audio-control header |
| `0x12` | 64 字节触觉 |
| `0x13` | 200 字节扬声器 Opus |
| `0x16` | 200 字节耳机 Opus |

`0x31` 是关键例外：byte 2 必须是裸 `0x10`，没有 multiplicity bit 和长度。
写成语法上正常的 `0x90` 时 CRC 仍正确，但手柄会静默忽略。

双 block tag 后的长度是单个 block 长度，不是总长度。序列化必须由 base-id enum
生成 tag，不能散落硬编码 tag。

## 共享计数器

所有输出报告共用且只由 transmitter 管理两个计数器：

- `byte[1] = (sequence++ & 0x0f) << 4`；
- 紧凑 `0x32` 状态握手不携带 audio counter，也不消耗 audio slot；
- `0x36` 先写 audio counter，再加 1；
- `0x39` 因包含两个 audio slot，先加 2 再写。

只有已经取得发送 buffer 并准备发送时才能推进计数；分配或 queue admission 失败
不得消耗计数。

## 规范输出报告

长度都包含末尾四字节小端 CRC；报告先清零再填字段。

### `0x31`：状态，78 字节

```text
[0]       0x31
[1]       sequence 高半字节
[2]       0x10
[3..65]   63 字节 set-state
[66..73]  0
[74..77]  CRC
```

它承载震动、扳机、灯光、mute 和 volume。`0x39` 音频期间发生的交互状态变化
仍必须单独发送 `0x31`。

### `0x32`：音频状态，142 字节

```text
[0]        0x32
[1]        sequence
[2]        0x91
[3]        1
[4]        0x03 麦克风活动 / 0x02 关闭
[5..137]   0
[138..141] CRC
```

这个紧凑状态报告只切换麦克风流，不携带音频 slot。固件在同一 ID 下还有无关的
set-state body；项目只使用 audio-status variant。

### `0x36`：单音频 slot，398 字节

抓包布局包含 audio header、一个 set-state、一个触觉和一个 Opus block。项目仅
保留解析/文档，不提供发送器，因为 `0x39` 用相同 BR/EDR airtime 携带两倍音频。

### `0x39`：实时双帧，547 字节

```text
[0]        0x39
[1]        sequence
[2]        0x91
[3]        6
[4]        0x7f 麦克风活动 / 0x7e 关闭
[5..8]     buffer 长度，重复四次
[9]        audio counter，+2
[10]       0xd2
[11]       64
[12..139]  两个触觉 block
[140]      0xd3 扬声器 / 0xd6 耳机
[141]      200
[142..541] 两个 Opus frame
[542]      0
[543..546] CRC
```

这里没有 set-state。`547 + 1` HIDP + `4` L2CAP 正好是 552 字节 3-DH3
payload 上限，多一个字节就会进入更长的 baseband packet。

协议库在调用方传零时使用实测固件 fallback 48；产品当前传入可调值并默认 48，
所以正常 wire report 使用显式运行值。

## Set-state 合并

63 字节状态跨报告保留，包含震动、三个音量、mute、两组 11 字节扳机效果、
player LED 和 lightbar RGB。字段和对应 validity bit 必须一起更新。

rumble mode bit 始终透传；没有选择任何 rumble mode 时必须显式清零 motor，防止
旧效果持续。传统震动和自适应扳机在序列化前分别应用到状态副本，两项都是以中性
值 `0%` 为中心的有符号百分比。传统震动只改两路 motor byte；扳机只改可识别的官方
feedback、weapon、vibration mode 中已定义的力度字段，未知或畸形 mode 逐字节保持
不变。HD 触觉力度是独立 PCM 增益，不修改 set-state。手柄原始扬声器预放大仍是
“0 表示自动”的独立覆盖；面向用户的有符号扬声器增益在音频 engine 中按真实 dB
处理，不再把没有公开刻度的 3-bit 硬件值伪装成音量。

## CRC

CRC-32 使用 reflected `0xedb88320`、初值 `0xffffffff`、final xor，小端保存。
先输入 seed：

| Seed | 用途 |
| --- | --- |
| `0xa2` | 输出 |
| `0xa3` | 蓝牙输入 |
| `0x53` | Feature |

固件参考向量由测试锁定。CRC 正确只能证明封装完整，错误 tag 也能得到合法 CRC。

## 输入与 Feature 转换

蓝牙状态是裸 78 字节 `0x31`，或带 `0xa1` HIDP 前缀。去掉 ID/sequence 后
的 63 字节与有线 `0x01` payload 相同，因此转换是经过校验的 header/framing
变化。

sequence bit 1 表示麦克风音频而不是状态；其 71 字节 Opus body 进入音频侧信道。
状态 payload byte 53 包含耳机、麦克风、mute、USB data/power 路由标志。

Feature `0x05`、`0x09`、`0x20` 在验证蓝牙 CRC 后保留实体手柄内容，只把
蓝牙 CRC 尾替换为有线 USB 的零尾。未知或畸形报告会阻止 Sony 身份门。

## 调度规则

蓝牙只有一个 writer。交互状态保持顺序，不能被后来的未发送变化覆盖；过期音频
可以丢弃。输入不等待输出或 Opus。编码音频使用预分配、有界、满时丢最旧项的
队列；交互控制命令使用另一条有界 FIFO，因此音频突发不会占用控制槽，也不会把
扳机或灯光更新压在后面。蓝牙写入发生在音频帧对出队之后，不持有队列锁。已就
绪的交互状态最多抢占一次音频；两者仍同时就绪时，下一发送槽先归音频，然后才接
受下一条状态，既防止音频饿死，也不合并不同的手柄状态变化。
