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
   **DS5 Bridge**；首页只显示当前有效的下一步。
3. **安装 DS5Bridge** 会校验并复制 ZIP 内的用户态组件，然后只启动管理 daemon；
   不重启 Bluetooth 或 WirePlumber，也不加载内核模块。
4. 正式模式仍要求 Stage 8。参与资格测试时，在**内核模块**页明确开启开发者模式；
   daemon 只把产品最低阶段调整为 7，所有内核、ABI、hash、ELF、依赖、vermagic
   和双构建校验继续强制。
5. **内核模块**页直接提供“为当前内核本地构建”与“精确网络下载”。当前稳定索引
   没有匹配的预编译模块；Stage 7 测试者使用本地构建。
6. 构建验证完成后，首页显示**加载模块**。加载完成后，
   **完成首次设置**会刷新当前 SteamOS 用户的 WirePlumber 策略并重启 Bluetooth，
   所有蓝牙设备都会断开；随后重新连接 DualSense。
7. 用户态、模块和两个服务集成都真实就绪后才显示桥接控制；这些始终是独立动作。

`v0.1.11` 是 SteamOS Stage 7 一键本地构建候选版，不是稳定桥接发布。用户机器不再
现场运行 `podman build` 或从 Docker Hub 组装工具链；插件下载并按 SHA-256 复用
预制 SteamOS builder，`podman load` 后获取当前完整内核的精确 Valve headers，
再断网双构建、比较并原子安装候选。任务新增 builder 下载/复用、加载和 headers
下载阶段；离开页面后仍从 daemon 恢复。其他发行版接口保留但能力关闭。开发者模式与
全部内核、ABI、hash、ELF、依赖、vermagic、双构建和 Stage 检查均未放宽。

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
单独完成精确内核资格的发布流水线，或用户明确启动的当前内核本地构建。
主仓库发布流水线还会检查内置合同引用的稳定索引、精确本地构建 plan 与源码 tag
是否都能从 GitHub 获取。必须先发布这些不可变内核附件；缺失的源码 release 不能
变成用户界面里一个可点击但必然失败的入口。项目 metadata 签名默认关闭且可选；
checksum、精确目标身份、ABI、ELF、vermagic 和产品 Stage 始终强制。
