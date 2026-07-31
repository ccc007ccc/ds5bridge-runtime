# DS5Bridge

[English](README.md)

DS5Bridge 让一只通过蓝牙连接的 DualSense 在 Linux 中表现为一只有线原生
DualSense。游戏使用标准 Sony USB 接口，而不是项目私有的手柄 API：

```text
蓝牙 DualSense
  -> BlueZ + ds5-uhid-hook
  -> ds5bridged
  -> ds5bridge 虚拟 HCD/UDC + ConfigFS
  -> Sony 054c:0ce6 USB 复合设备
       -> hid-playstation
       -> snd-usb-audio + Sony UCM
```

目标功能包括按键、摇杆、触摸板、陀螺仪、电池、灯光、普通震动、自适应扳机、
扬声器/耳机输出、两路音频触觉和麦克风输入，并且不要求逐个修改游戏。

## 当前状态

最新公开版本是**安装器预览版**，不是可工作的桥接正式版。Decky ZIP 和
deb/RPM/Arch 包可以下载并验证安装路径，但激活会继续 fail-closed：

- 已签名的稳定内核索引还没有预编译 bundle；
- 已发布的本地构建源码声明产品 Stage 7；
- 当前用户态要求通过资格验收的 Stage 8 bundle。

SteamOS 是唯一做过手柄硬件验证的平台。Debian、RPM 和 Arch 包通过了可复现
构建与包契约测试，但没有在这些发行版上做安装、运行或硬件测试。

原生描述符、HID、音频和清理路径已经在 SteamOS 上完成了大量验证。剩余产品
门槛包括干净安装与重复重连、代表性的 Steam Input/原生 Linux/Proton 软件、
耳机路由，以及人工音频和麦克风验收。详见[路线图](docs/ROADMAP.zh-CN.md)。

## 下载

请使用 [GitHub Releases 页面](https://github.com/ccc007ccc/ds5bridge/releases)。
SteamOS 用户应下载带版本号的 `ds5bridge-decky-*.zip`，不要下载 GitHub
自动生成的源码压缩包。同一 Release 还包含 deb、RPM、Arch x86_64 包、
`packages.json` 和 `SHA256SUMS`。

安装、卸载和清理行为见[安装说明](docs/INSTALLATION.zh-CN.md)，附件名称和完整性
验证见[发布说明](docs/RELEASES.zh-CN.md)。

## 仓库边界

本仓库负责用户态：

- 蓝牙占用、UHID hook 和报告转换；
- 原生 USB 会话、Opus/音频桥接与生命周期监督；
- `ds5bridged`、控制协议、Decky 和桌面前端；
- 普通 Linux 打包和经过验证的内核 bundle 消费端。

独立的
[`ds5bridge-kernel`](https://github.com/ccc007ccc/ds5bridge-kernel)
仓库负责两个内核模块、固定目标构建器、资格测试和已签名内核发布。Decky ZIP
和普通 Linux 包都不得包含 `.ko`。

## 安全模型

- 模块必须精确匹配完整 `uname -r`、架构、ABI、描述符契约和已验证 manifest。
- 模块只在开机后加载，不进入 initramfs，也不成为启动关键路径。
- Decky 安装只启动管理 daemon，不重启 Bluetooth 或 WirePlumber，也不加载模块；
  普通 Linux 包仍只把服务设为以后开机启用。
- 只有模块加载后才显示“完成首次设置”，并单独确认刷新 WirePlumber 和重启
  Bluetooth；所有蓝牙设备都会断开。
- 运行与清理只处理能精确证明归属的项目对象；有歧义或属于其他程序的
  ConfigFS、UDC、udev 和状态对象一律 fail-closed。
- 清理失败会阻止自动重试，直到精确恢复成功。

## 开发

SteamOS 是运行宿主，不是编译环境。Rust 和 UI 都在 `dev` distrobox 中构建：

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge && \
   cargo fmt --all -- --check && \
   cargo test --workspace --locked && \
   cargo clippy --workspace --locked --all-targets -- -D warnings && \
   cargo build --workspace --locked --release'

distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && \
   pnpm install --frozen-lockfile && pnpm verify && pnpm package'
```

内核只能使用 `ds5bridge-kernel` 中的固定构建器编译；不要为本项目向 SteamOS
宿主安装内核头文件、GCC 或 DKMS。详见[开发说明](docs/DEVELOPMENT.zh-CN.md)。

## 文档

- [文档索引](docs/README.zh-CN.md)
- [产品契约](docs/SPEC.zh-CN.md)
- [架构](docs/ARCHITECTURE.zh-CN.md)
- [蓝牙协议](docs/PROTOCOL.zh-CN.md)
- [实测原生 USB 基线](docs/NATIVE_USB_BASELINE.zh-CN.md)
- [安装与生命周期](docs/INSTALLATION.zh-CN.md)
- [开发与验证](docs/DEVELOPMENT.zh-CN.md)
- [发布](docs/RELEASES.zh-CN.md)
- [路线图](docs/ROADMAP.zh-CN.md)

## 许可证

主仓库代码采用 [MIT License](LICENSE)。
