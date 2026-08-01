# 安装与卸载

[English](INSTALLATION.md)

## 平台范围

安装 Decky Loader 的 SteamOS 是主要路径，也是唯一做过硬件测试的平台。
Debian/Ubuntu、Fedora/RPM 和 Arch 包只通过了可复现构建、结构与 maintainer
script 测试；没有在这些发行版上安装或运行，不能据此宣称支持。

当前 `v0.1.10` 是 Stage 7 测试候选版，提供默认关闭的开发者模式，
用于在普通安装、本地构建、校验和加载路径中测试产品 Stage 7 候选内核。正式
模式仍只接受 Stage 8 或更高版本。

## SteamOS 与 Decky

1. 从 Release 附件下载 `ds5bridge-decky-VERSION.zip`。
2. 通过 Decky Loader 的本地/手动插件流程安装这个精确 ZIP。
3. 打开 **DS5 Bridge**，首页会显示 **完成 DS5Bridge 安装**。
4. 安装会验证 manifest、hash、owner 和 mode，把一个不可变用户态版本复制
   到 `/var/lib/ds5bridge/versions`，再原子发布项目拥有的 systemd、Bluetooth 和
   WirePlumber 集成；随后只启动 DS5Bridge 管理 daemon，并等待 control
   socket 可用。

“安装”不会重启 Bluetooth 或 WirePlumber，也不会加载模块。如果运行服务
后来停止，**重新启动 DS5Bridge**只启动该服务，不会中断蓝牙。

如果版本记录仍在，但某个固定系统文件或启用链接缺失、已不再匹配，概览会显示
**修复 DS5Bridge 安装**，不会把它伪装成首次安装。修复会在必要时停止旧桥接和 daemon，
重新发布经验证的集成并再次启动 daemon，同时把首次设置恢复为待完成；修复本身仍
不会重启 Bluetooth 或 WirePlumber。

首页随后只显示真实模块状态和进入**内核模块**页的主动作；本地构建、网络检查、
加载、停止和删除都只在该页面按当前状态出现。只有验证通过的模块已经加载后，才
出现**完成首次设置**。这个固定确认动作先重启当前 SteamOS 用户的
`wireplumber.service`，再重启 `bluetooth.service`；桌面音频路由会短暂刷新，所有
蓝牙设备都会断开。DS5Bridge 会记录用户态安装时两个 systemd 服务的实例 ID，只有
二者后来都启动过新实例才认定设置完成；刷新页面或重启 SteamOS 后仍从真实状态恢复，
不依赖前端标记。安装或更新期间还会先把
`/var/lib/ds5bridge/integration-readiness.json` 写成待确认；同一次开机内，在上述
服务刷新得到验证前，daemon 会同时拒绝手动和自动桥接。因此更新后的新 daemon
不会拿仍加载旧 hook 的 Bluetooth 进程提前开始工作。完成后重新连接 DualSense，
daemon 再按加载策略自动桥接。无论手动还是自动桥接，daemon 都会先把已发布的
systemd、Bluetooth 和 WirePlumber 文件与当前不可变版本逐项比较；集成损坏时会
失败关闭，直到完成修复。

参与 Stage 7 资格测试时，先进入**内核模块 → 开发者模式**，阅读风险说明并明确
确认。开启后 daemon 会持久记录该选择，把产品最低阶段从 8 调整为 7；ABI、完整
内核版本、headers 身份、hash、ELF、依赖、vermagic 和双构建一致性检查均不改变。
开发者模式开启时，概览、模块页和诊断都会持续显示。关闭前必须先使用
**删除模块**清除已加载模块、候选缓存和本地构建数据，避免把 Stage 7 运行状态变成
正式模式无法管理的残留。

Decky Loader 因 `plugin.json` 中受审查的 `root` flag 和 API version，以 root
运行本插件 backend。但长期 daemon 仍是独立 systemd 服务：Decky 更新和删除
插件都会终止 backend，并调用同一个 backend 卸载 hook。因此 DS5Bridge 不在 hook
内立即删除，而是安排一个延迟、root 所有的固定清理任务：升级时，新版本启动会取消
任务；宽限期内插件目录没有恢复时，任务才请求受验证 daemon 删除其拥有的模块状态，
再移除固定 systemd、Bluetooth、WirePlumber 集成，并只清理通过 schema 验证的
DS5Bridge 状态。遇到外来或无法证明安全的状态会拒绝并写入 journal，不会强删。
插件界面不提供“卸载插件”按钮，用户只需从 Decky Loader 插件管理页卸载。

## SteamOS 内核模块

首页显示当前模块阶段并进入模块页。点击**安装模块**或**更新模块**后，模块页会在
当前位置展开两个来源，不使用独立弹窗：

- **本地构建并安装**：自动清理受管构建残留，在 `/var/tmp` 确认至少 8 GiB 可用空间，
  再为当前完整 `uname -r` 做两次 rootless Podman 构建；
- **网络下载**：只有索引存在架构与完整内核版本精确匹配时才可选择。

已有模块时，选择来源后由 daemon 的一个连续任务先完成构建或下载与全部校验，发布
新候选后才停止/卸载当前模块；前端不会串联两个任务。准备失败时旧模块与桥接保持可用。

模块页的 **停止模块** 会停止桥接并卸载模块，但保留文件。**删除模块** 会自动停止
和卸载，再 schema-aware 清除模块文件、缓存、下载、本地构建和模块管理状态；它不
删除 Decky 插件，也不删除普通用户设置。插件本体始终由 Decky Loader 卸载；只有
真卸载完成后的延迟任务会做更完整的宿主清理，插件升级不会触发该清理。

## 普通 Linux 包

选择对应 x86_64 包：

```sh
sudo apt install ./ds5bridge_VERSION-1_amd64.deb
sudo dnf install ./ds5bridge-VERSION-1.x86_64.rpm
sudo pacman -U ./ds5bridge-VERSION-1-x86_64.pkg.tar.zst
```

三种格式包含同一用户态 payload，最高需要 glibc 2.39。安装脚本只 reload systemd
并把 `ds5bridge.service` 设为以后开机启用；不启动服务、不重启蓝牙、不加载
模块。升级会保留管理员手动禁用服务的决定。

正常重启是最简单的启动方式。管理员也可明确重启 Bluetooth 与 DS5Bridge，但
必须接受全部蓝牙设备断开。用户态安装包永远不能绕过精确内核 bundle 验证。

## 内核获取

daemon 按完整 `uname -r` 与架构检查稳定索引。项目 metadata 签名默认关闭，并
保留为可选严格合同；SHA-256 绑定、manifest schema、产品 Stage、模块 ABI、
依赖、ELF 元数据和完整 vermagic 始终强制验证，未通过的产物不能进入缓存或加载。

本地构建计划只绑定 DS5Bridge 源码和每种 CPU 架构的一套受审查 builder，不再
列举内核版本。每次点击都会从当前机器动态生成目标：

- SteamOS 从运行内核的 `pkgbase`、已安装包版本和仓库后缀推导精确 Valve
  headers，在临时 rootless 容器中下载，不修改宿主；
- 其他 Linux 使用 `/lib/modules/$(uname -r)/build` 指向的标准已安装构建树。
  缺失时会在下载源码前停止，并提示用户通过发行版包管理器安装匹配 headers。
  只读挂载前还会遍历实际参与构建的树：文件和目录必须由系统所有、不可被组或
  其他用户写入，并且 rootless 构建用户可读；符号链接不得逃出只读挂载范围。

Debian/Ubuntu 通常使用 `sudo apt install linux-headers-$(uname -r)`，Fedora
通常使用 `sudo dnf install kernel-devel-$(uname -r)`；Arch 用户安装与自己精确
内核包对应的 headers 包。GCC、Clang/LLVM、Make、binutils、pahole 和 kmod 都
由临时容器准备。编译阶段禁网并执行两次，两份输出必须逐字节一致且通过同一
consumer contract。

系统 daemon 可能早于图形桌面会话启动。如果那一刻还没有可用的 rootless 构建
账户，它会等待第一个实际登录的非 root 桌面用户并自动开放本地构建；登录后不需要
手动重启服务，而且本次 daemon 进程一旦选定身份就不会再切换。daemon 降权启动
Podman 时固定使用 `cgroupfs`，不依赖该用户的 systemd/DBus 会话，也不要求用户
启用 linger。

Secure Boot 的内核模块签名与可选 Minisign metadata 认证是两层问题。本地 `.ko`
默认不签名；强制签名的宿主需要已 enrollment 的本地/发行版 key 和正确签名的
模块。DS5Bridge 不关闭 Secure Boot、lockdown 或 signature enforcement。
在项目具备完整的私钥提供、enrollment 与签名验证流程前，界面不会提供一个虚假的
“签名模块”开关；单独布尔值不能让模块变成宿主信任的产物。当前公开内核源码仍
声明产品 Stage 7。正式模式会在**验证内核源码**阶段立即拒绝，不会再准备 Podman
镜像或执行两次编译；用户明确开启开发者模式后，同一源码可继续进入正常的两次构建、
缓存验证和加载路径。开发者模式只改变产品最低阶段，不会把 Stage 7 写成 Stage 8。

## 普通 Linux 包 Remove

本节仅适用于 deb/rpm/Arch 包管理器，不是 Decky 插件内的按钮。只有 daemon socket、项目模块、原生 USB
拓扑和运行时音频规则都不存在时才允许 Remove。它会停止/禁用项目服务、删除已
验证集成，并重启蓝牙让 hook 从 service 环境中消失。

Remove 保留 `/var/lib/ds5bridge` 下的不可变版本、设置、内核缓存、生命周期
记录和本地构建 receipt。

```sh
sudo apt remove ds5bridge
sudo dnf remove ds5bridge
sudo pacman -R ds5bridge
```

## Purge

Purge 是 schema-aware 的逐项删除，不是递归删目录。它先验证所有允许路径、
schema、owner、mode 和文件类型；未知 schema、额外文件、链接和特殊文件都会
fail-closed。

Debian：

```sh
sudo apt purge ds5bridge
```

RPM/Arch 在最终 remove 前先请求 purge：

```sh
sudo ds5bridge-purge --request
sudo dnf remove ds5bridge

sudo ds5bridge-purge --request
sudo pacman -R ds5bridge
```

最终 purge 失败时会保留状态和 marker 供检查。请重新安装同版本后重试，不要
手工删除 `/var/lib/ds5bridge`。

## 排错边界

- 不强制加载其他内核版本的模块。
- 不把项目模块放进 initramfs 或 `modules-load.d`。
- 不用删除宽泛 ConfigFS/`/run` 路径来处理 ownership 错误。
- 外部模块卸载后 kernel taint 仍会保留到重启；这不代表模块仍加载。
- 可以对其他发行版做逻辑诊断，但只有 SteamOS 硬件结果能描述为实测。
