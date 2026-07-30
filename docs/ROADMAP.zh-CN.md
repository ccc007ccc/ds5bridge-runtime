# 路线图

[English](ROADMAP.md)

本文件只记录单一原生 USB 后端的证据与剩余门槛，不再列出已废弃回退方案。

## 截至 2026-07-30 已验证

- 生产路径只有一个 `NativeSession`：实测 UAC1、FunctionFS HID 与项目虚拟
  HCD/UDC 位于同一个 Sony USB 父设备下。
- 校准、配对和固件 Feature 来自当前实体手柄并到达 `hid-playstation`；只派生
  对外身份。
- HID 输入/输出、自适应扳机、四声道扬声器/触觉、麦克风、Sony UCM 和受控
  teardown 已在 SteamOS 上完成大量验证。
- 生命周期 fail-closed。teardown 失败进入 `blocked`，retry 必须先证明精确
  stale recovery。
- 设置、加载策略、candidate/LKG/quarantine 和 schema-aware purge 都版本化并
  有测试。
- 内核发布使用受保护的 `release-2026-07` 公钥与 append-only schema-2 签名
  索引；稳定索引目前故意为空。
- 已发布签名本地构建源码与固定 rootless Podman plan，但公开源码仍声明产品
  Stage 7，低于用户态 Stage 8 门槛。
- Decky、deb、RPM、Arch Preview 附件带 checksum 和 GitHub provenance，且不
  含内核模块。
- 普通包可复现并共享同一 payload，但没有在 SteamOS 外安装或做硬件测试。
- VHCI `0.10.2` 已从源码修复 UAC teardown 竞态，clean 精确目标双构建一致；
  运行压力资格仍未完成。
- FunctionFS HID data endpoint 已改为可取消 native AIO，audio engine 也会保留
  thread attach 前到达的 producer wake。定向 Rust 测试通过，但仍缺精确 host
  stall 运行资格。

## 门槛 1：合格内核交付

1. 对 VHCI `0.10.2` 做精确目标 active-UAC teardown 压力测试。
2. 确认没有 request UAF/leak、lockup、Oops 或残留 USB/音频对象。
3. 真正完成 Stage 8 产品门槛，不能只改数字。
4. 为同一个合格 revision 发布 clean 签名源码 plan 和/或不可变 candidate。
5. 把精确架构 + 完整内核版本晋升到新的签名稳定索引。

门槛关闭前，公开安装器必须继续阻止激活。

## 门槛 2：干净 SteamOS 安装

从没有开发服务、插件、模块、hook、gadget 和 retained state 的宿主开始：

1. 下载公开 Decky ZIP；
2. 通过 Decky Loader 安装；
3. 确认 Install 只做文档声明的用户态修改；
4. 获取/构建精确合格内核 bundle；
5. 单独确认 Activate 及蓝牙重启；
6. 实际使用后测试 Remove 与 schema-aware Purge；
7. 最终宿主与基线一致，只有必须重启才能清除的 kernel taint 可例外。

## 门槛 3：人工功能验收

- 按键、摇杆、触摸板和陀螺仪延迟。
- 未修改游戏中的普通震动和输出响应。
- 两路触觉与扬声器同时工作。
- 手柄扬声器音量和立体声耳机。
- 内置/耳麦麦克风质量与延迟。
- 耳机插拔和 UCM 路由。
- 多次自然重连，不由宿主强制 connect。

## 门槛 4：应用兼容

拔掉实体 USB 基线后测试：

- Steam Input 开/关；
- 代表性原生 Linux 游戏；
- 代表性 Proton 游戏；
- 直接访问社区工具和触觉软件。

问题应在 DS5Bridge 中修复，或记录真实内核/驱动限制；不能逐个给社区软件打项目
专用身份补丁。

## 门槛 5：工程风险

- 替换 engine 到 transmitter 的 `std::sync::mpsc` inbox，或证明硬上限。
- 在自然枚举中保留 raw UAC `GET_RES` trace。
- 解决或继续保护已记录的 `g_audio_setup()` 失败路径指针疑点。
- 新 SteamOS 内核目标必须先有签名 headers、toolchain、双构建和运行资格。
- Debian/Ubuntu、Fedora/RPM、Arch 在真实宿主完成安装与运行资格前，只能称为
  理论/包级兼容。

## 完成条件

一台干净受支持 SteamOS 能从公开 Release 下载、安装、获得精确已验证内核
bundle、激活、应对内核不匹配或 daemon 失败、更新、Remove 和 Purge，无需手工
修系统；代表性游戏和人工音频/耳机测试足够接近有线 DualSense。
