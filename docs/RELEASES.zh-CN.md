# 发布与下载

[English](RELEASES.md)

所有已发布构建都在
[GitHub Releases 页面](https://github.com/ccc007ccc/ds5bridge/releases)。不要把
GitHub 自动生成的 “Source code” 压缩包当作 Decky 插件。

## 应该下载哪个文件

| 环境 | Release 附件 |
| --- | --- |
| 安装了 Decky Loader 的 SteamOS | `ds5bridge-decky-VERSION.zip` |
| Debian 或 Ubuntu x86_64 | `ds5bridge_VERSION-1_amd64.deb` |
| Fedora 或其他兼容 RPM 的 x86_64 系统 | `ds5bridge-VERSION-1.x86_64.rpm` |
| Arch Linux x86_64 | `ds5bridge-VERSION-1-x86_64.pkg.tar.zst` |

SteamOS 是主要目标。普通 Linux 包已经通过可复现构建和包契约测试，但没有在
Debian/Ubuntu、Fedora/RPM 或 Arch 宿主上做安装、运行或硬件测试。

## SteamOS 预览版安装

1. 从 Release 附件下载带版本号的 Decky ZIP。
2. 通过 Decky Loader 的本地/手动插件安装流程安装该 ZIP，然后打开
   **DS5 Bridge → 系统**。
3. **安装**只会校验并复制 ZIP 内的用户态组件，不会启动守护进程、重启蓝牙
   或加载内核模块。
4. 当前签名稳定内核索引没有预编译模块，而且已发布的本地构建源码仍是 Stage
   7，而本用户态要求 Stage 8；“系统”页面必须保持桥接激活为阻止状态。
5. 等可接受的 Stage 8 源码或产物发布后，**激活**仍需要单独确认。它会重启
   蓝牙，因此会先断开所有蓝牙设备，然后启动 DS5Bridge。

这些版本是“安装器/安装包 Preview”，不是可工作的桥接发布。它们用于从 GitHub
干净下载后验证 Decky 引导、安装包安装和卸载流程，同时不会假装内核门槛已经
完成。

## 普通 Linux 安装

```sh
sudo apt install ./ds5bridge_VERSION-1_amd64.deb
sudo dnf install ./ds5bridge-VERSION-1.x86_64.rpm
sudo pacman -U ./ds5bridge-VERSION-1-x86_64.pkg.tar.zst
```

安装包只会把服务设为下次开机启用；安装过程中不会启动或重启服务、重启蓝牙，
也不会加载模块。

## 完整性与构建来源

每个 Release 都包含一个 `SHA256SUMS`，覆盖 Decky ZIP、三个 Linux 包和
`packages.json`：

```sh
sha256sum --check SHA256SUMS
```

GitHub 还会为每个附件记录构建来源证明。安装 GitHub CLI 后可以验证：

```sh
gh attestation verify ds5bridge-decky-VERSION.zip \
  --repo ccc007ccc/ds5bridge
```

主仓库会在源码、CI 产物和 Release 附件三个层面拒绝 `.ko`。内核模块只能来自
单独验证的精确内核发布流水线，或用户明确启动的规范本地构建。
