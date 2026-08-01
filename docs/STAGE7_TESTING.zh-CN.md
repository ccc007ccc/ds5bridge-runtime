# SteamOS Stage 7 实机资格测试

本清单只适用于明确开启开发者模式的 `v0.1.11` 候选版。Stage 7 不是稳定发布；
开发者模式只把产品最低阶段从 8 调整为 7，不放宽完整内核版本、ABI、headers
身份、SHA-256、ELF、依赖、vermagic 或双构建一致性检查。

## 测试前准备

- SteamOS 接通电源，并保存正在进行的工作；内核候选测试存在冻结或重启风险。
- Decky Loader 已可正常安装本地 ZIP。
- DualSense 已通过蓝牙配对，测试时不要同时连接实体 USB 数据线。
- rootless Podman 可用；插件会自动解析 SteamOS 当前内核对应的 headers。
- 记录当前 `uname -r`、SteamOS build 和测试 ZIP 的 SHA-256。

出现黑屏、整机冻结、kernel Oops、BUG、use-after-free、lockup，或模块停止后仍留下
USB/音频对象时，立即停止后续测试并保留日志，不要连续重试。

## 1. 干净安装与开发者模式

1. 通过 Decky Loader 安装 `ds5bridge-decky-0.1.11.zip`。
2. 打开插件，点击**完成 DS5Bridge 安装**。
3. 确认此时没有重启 Bluetooth、没有断开其他蓝牙设备、没有加载内核模块。
4. 进入**内核模块 → 开发者模式**，阅读警告并确认开启。

预期结果：

- 概览、模块页和诊断持续显示开发者模式；
- “最低产品阶段”为 `Stage 7+`；
- 关闭再打开插件、重启 Decky 后开关仍保持；
- 尚未安装模块时可以再次关闭；存在模块或构建数据时必须先**删除模块**。

## 2. 本地构建并安装

1. 进入**内核模块**页，点击**安装模块**，确认当前页展开来源选择，再点击
   **本地构建并安装**；不应打开脱离页面的弹窗。
2. 点击后立即确认页面出现“正在提交”，随后显示 daemon 返回的任务 ID。
3. 在整个过程中离开模块页、回到概览，再重新进入模块页，确认仍是同一任务 ID。
4. 展开任务详情，记录失败时的最后阶段和日志尾部。

应依次看到真实阶段：

1. 清理旧版与中断的构建残留；
2. 下载本地构建源码计划；
3. 解析当前运行内核与 headers；
4. 检查 `/var/tmp` 临时构建空间；
5. 创建隔离工作区；
6. 下载内核源码；
7. 下载或复用预制 SteamOS builder；
8. 验证内核源码；
9. 准备 rootless Podman；
10. 加载预制 builder；
11. 下载并验证当前内核的 Valve headers；
12. 第一次编译；
13. 第二次编译；
14. 清理临时容器；
15. 比较两次产物；
16. 发布并验证候选缓存；
17. 清理工作区。

预期结果：任务显示阶段、已用时间、阶段历史和最终 manifest；完成后首页不再显示
“安装模块”，而显示“加载模块”。不得出现 `local_build_stage_too_low`、404 或要求
用户手工安装 GCC/Make 的提示。成功或失败后都不应遗留可见的
`/var/tmp/ds5bridge/kernel-builds/.build-*`；若空间不足，应在下载 builder 前直接显示至少
需要 8 GiB 以及实际可用字节数。

## 3. 加载与首次设置

1. 点击**加载模块**。
2. 确认加载过程显示依赖、两个 DS5Bridge 模块、运行健康检查和所有权记录阶段。
3. 加载成功后点击**完成首次设置**。
4. 允许 WirePlumber 刷新及 Bluetooth 重启，然后重新按 PS 键连接 DualSense。

预期结果：

- `ds5bridge_vhci` 与 `ds5bridge_gadget` 都显示已加载且 ABI 匹配；
- Bluetooth 只在“完成首次设置”确认后重启；
- 手柄自然重连后可以开始桥接；
- 没有真实报告时回报率和卡顿显示“暂无数据”，不会显示伪造的 0。

## 4. 输入与反馈

依次检查：

- 按键、摇杆、扳机、触摸板和陀螺仪；
- `250 Hz`、`500 Hz`、`实时`三个 USB 轮询档；
- 普通双马达震动；
- 左右两路 HD 触觉；
- 自适应扳机；
- 桥接停止后手柄是否立即交还普通蓝牙路径。

记录每个轮询档的稳定回报率、P99 到达间隔和卡顿率。切换档位不应导致控制器消失、
按键卡住或音频中断。

## 5. 音频、触觉与耳机

1. 使用插件内自检分别测试提示音、触觉和二者同时输出。
2. 在支持 DualSense 音频的游戏或测试程序中检查扬声器和左右触觉。
3. 检查内置麦克风输入、静音键和延迟。
4. 桥接运行时插入 3.5mm 耳机，检查立体声输出、耳麦麦克风和 UCM 路由。
5. 拔出耳机，确认路由恢复到手柄内置扬声器/麦克风。

需要记录：无声、左右声道交换、爆音、持续噪声、触觉串音、麦克风失真、插拔后设备
不恢复，以及停止模块后仍残留的音频设备。

## 6. 游戏与应用兼容

至少覆盖：

- Steam Input 开启；
- Steam Input 关闭；
- 一个原生 Linux 游戏；
- 一个 Proton 游戏；
- 一个直接访问 DualSense 的社区工具或触觉程序。

每项记录游戏/程序名称、版本、Steam Input 状态、输入、普通震动、HD 触觉、自适应
扳机、扬声器和麦克风结果。游戏应只看到发布出的有线 DualSense，不应同时看到被
接管的蓝牙手柄。

## 7. 重连、停止与 teardown 压力

本阶段用于关闭 Stage 8 最重要的内核安全缺口。保持扬声器或触觉有持续输出时：

1. 自然关闭手柄，再按 PS 键重连，重复 10 次；
2. 使用**停止模块**，等待模块完全卸载；
3. 再次**加载模块**并恢复桥接，重复 10 轮；
4. 其中至少 3 轮在耳机已插入、麦克风活动时停止。

每轮预期：桥接停止、USB/音频设备消失、两个模块卸载、再次加载成功，不出现长时间
卡顿、内核日志错误或无法恢复的 `blocked`。任何 Oops/UAF/lockup 都算失败，不得
用“后来还能启动”判定通过。

## 8. 重启恢复

分别测试加载策略：

- **开机后**：重启 SteamOS 后恢复已验证模块和服务状态；
- **连接手柄时**：没有手柄时不加载，手柄出现后只尝试一次；
- **手动**：重启后保持未加载，等待用户操作。

开发者模式、候选 manifest 和加载策略应从持久状态恢复，不依赖页面一直打开。正在
执行的构建任务只保证在 Decky 页面关闭/重开时继续；daemon 或 SteamOS 重启会中断
该进程，重启后必须显示真实候选/残留状态并允许安全重试，不能伪装成任务仍在运行。
重启后仍需检查 `/sys/fs/pstore` 是否出现新的崩溃记录。

## 9. 删除模块与换版本

1. 先验证**停止模块**只卸载运行模块，保留候选文件，之后可以再次加载。
2. 点击**更新模块**，确认先在当前页出现本地构建/网络下载来源选择；未选择来源时
   旧模块必须保持不变。
3. 选择**本地构建并更新**，确认只出现一个任务 ID，并依次看到清理旧构建残留、空间
   检查、源码准备、两次构建和发布新候选；只有这些成功后才停止并卸载旧模块。不得先
   回到无进度的“安装模块”，构建失败时旧模块必须仍可使用。
4. 另行点击**删除模块**；它应自动停止桥接、卸载模块并删除下载、缓存、本地构建产物和
   模块管理状态。
5. 确认 Decky 插件、daemon、systemd、Bluetooth/WirePlumber 集成及普通设置仍在。
6. 此时开发者模式可以关闭，也可以重新开启后改用新源码再次本地构建。

预期结果：首页回到“安装模块”；旧 manifest 不再被选中；不存在必须手工删除目录才
能换版本或重新构建的步骤。

## 10. Decky 升级与真卸载

先验证更新不会误清理：

1. 保持 DS5Bridge 已安装、开发者模式开启且模块候选仍在；
2. 通过 Decky Loader 的本地安装流程再次安装测试 ZIP（Loader 会先卸载旧实例）；
3. 等待至少 20 秒，再重新打开插件并检查 daemon、模块候选、开发者模式和普通设置。

预期：新插件启动会取消旧版本安排的延迟清理，用户态服务和模块数据都保留，不会
重新回到“完成 DS5Bridge 安装”。

最后从 Decky Loader 插件管理页真正卸载 DS5 Bridge，不需要先点应用内“删除模块”。
等待至少 20 秒；真卸载清理会停止桥接、删除受管模块状态、移除 systemd、Bluetooth
和 WirePlumber 集成，并清理通过 schema 验证的 DS5Bridge 状态。此过程可能刷新
Bluetooth/WirePlumber，其他蓝牙设备会短暂断开。

真卸载后的预期结果：

```sh
test ! -e /var/lib/ds5bridge
test ! -e /etc/systemd/system/ds5bridge.service
test ! -e /etc/systemd/system/bluetooth.service.d/50-ds5bridge-hook.conf
test ! -e /etc/xdg/wireplumber/wireplumber.conf.d/90-ds5bridge-usb-audio.conf
test ! -e /sys/module/ds5bridge_vhci
test ! -e /sys/module/ds5bridge_gadget
```

以上命令都应返回成功。如果清理因外来文件或无法证明所有权而拒绝，保存
`journalctl -b -t ds5bridge-decky-uninstall --no-pager`，不要手工递归删除。

## 11. 日志与结果提交

插件诊断页至少保存：协议版本、开发者模式、最低阶段、完整内核版本、provider、
headers/Podman 准备状态、模块 ABI/版本、候选 manifest、任务 ID/阶段/错误详情。

出现问题时同时保存：

```sh
uname -r
cat /etc/os-release
sudo journalctl -b -u ds5bridge.service --no-pager
sudo journalctl -b -k --no-pager | grep -Ei 'ds5bridge|vhci|gadget|uac|oops|bug:|use-after-free|lockup'
sudo find /sys/fs/pstore -maxdepth 1 -type f -print
```

提交结果时使用：

```text
ZIP SHA-256:
SteamOS build:
uname -r:
DualSense firmware:
本地构建：通过 / 失败（最后阶段）
加载与首次设置：通过 / 失败
输入与三个轮询档：
扬声器 / 触觉 / 麦克风 / 耳机插拔：
Steam Input 开 / 关：
原生游戏 / Proton 游戏 / 直接访问工具：
10 次自然重连：
10 次 active-audio 停止与重新加载：
重启恢复：
删除模块并重新构建：
Decky 覆盖安装后状态保留：
Decky 真卸载后宿主清理：
kernel journal / pstore 异常：
可复现步骤与诊断详情：
```

只有上述实机证据通过并修复发现的问题后，项目才会把同一源码 revision 的产品
metadata 晋升到 Stage 8；测试者不需要也不应该手工改 Stage 数字。
