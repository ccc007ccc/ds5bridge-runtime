# 安装与卸载

[English](INSTALLATION.md)

## 平台范围

安装 Decky Loader 的 SteamOS 是主要路径，也是唯一做过硬件测试的平台。
Debian/Ubuntu、Fedora/RPM 和 Arch 包只通过了可复现构建、结构与 maintainer
script 测试；没有在这些发行版上安装或运行，不能据此宣称支持。

当前公开 `v0.1.2` 是安装器预览版。可以测试安装，但在产品 Stage 8 内核
bundle 发布前，桥接激活会按设计保持阻止。

## SteamOS 与 Decky

1. 从 Release 附件下载 `ds5bridge-decky-VERSION.zip`。
2. 通过 Decky Loader 的本地/手动插件流程安装这个精确 ZIP。
3. 打开 **DS5 Bridge → 系统**。
4. **安装**会验证 manifest、hash、owner 和 mode，把一个不可变用户态版本复制
   到 `/var/lib/ds5bridge/versions`，再原子发布项目拥有的 systemd、Bluetooth、
   udev 和 WirePlumber 集成。

“安装”不会启动 daemon、重启蓝牙或加载模块。

**激活**是单独确认动作。它会再次验证安装版本、重启
`bluetooth.service`、启动 DS5Bridge，并等待 control socket。重启蓝牙会断开
所有蓝牙设备。当签名内核索引/本地构建源码不满足内嵌契约时，激活不可用。

Decky Loader 因 `plugin.json` 中受审查的 `root` flag 和 API version，以 root
运行本插件 backend。但长期 daemon 仍是独立 systemd 服务：Decky 更新和删除
插件都会终止 backend，不能因此暗中删除系统集成。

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

正常重启是最简单的激活方式。管理员也可明确重启 Bluetooth 与 DS5Bridge，但
必须接受全部蓝牙设备断开。用户态安装包永远不能绕过精确内核 bundle 验证。

## 内核获取

daemon 先从缓存/签名稳定索引按完整 `uname -r` 与架构选择产物，加载前验证
签名、manifest schema、target lock、模块 ABI、依赖、hash、ELF 和 vermagic。

没有稳定产物时，只有已签名源码计划包含精确目标，UI 才能提供规范本地构建。
构建使用 rootless Podman、固定 builder 和两次禁网编译；两份输出必须一致，并
通过同一 consumer contract。

Secure Boot 的内核模块签名与 Minisign 发布认证是两层问题。强制签名的宿主需要
已 enrollment 的本地/发行版 key 和正确签名的 `.ko`。DS5Bridge 不关闭
Secure Boot、lockdown 或 signature enforcement。

## Remove

优先使用 DS5Bridge maintenance UI。只有 daemon socket、项目模块、原生 USB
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
