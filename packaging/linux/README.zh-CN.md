# 普通 Linux 安装包

[English](README.md)

DS5Bridge 把同一个 x86_64 用户态 payload 构建为 Debian、RPM 和 Arch 三种格式。
这些是包契约产物，不代表 Debian、Fedora 或 Arch 已通过端到端硬件资格。CI 只
在不安装到其他发行版的情况下验证结构和生命周期逻辑。

带 tag 的 Preview Release 发布三种包、`packages.json`、统一
`SHA256SUMS` 和 GitHub provenance。它们是直接下载文件，不是已签名软件源；
仓库 metadata 与包管理器 trust 是后续发行门槛。

## 契约

三种格式包含逐字节一致的：

- `ds5bridged`、Tauri 桌面程序和 schema-aware purge helper；
- BlueZ preload hook；
- 固定 systemd、Bluetooth、udev、WirePlumber 集成；
- desktop entry、图标和许可证。

目标是 x86_64，最高 glibc symbol version 为 2.39。构建会拒绝要求更高 ABI 的
ELF。源码仓库和普通包都不含内核模块；模块来自独立精确内核发布或明确启动的
规范本地构建。

首次安装只 reload systemd metadata，并为以后开机 enable 服务；不启动/重启
服务、不重启蓝牙、不加载模块。升级保留管理员禁用服务的选择。最终 remove
只停止/禁用项目服务并 reload systemd。

## 构建与验证

```sh
distrobox enter dev -- cargo build --workspace --locked --release
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && \
   pnpm install --frozen-lockfile && pnpm verify'
distrobox enter dev -- cargo build \
  --manifest-path ui/desktop/src-tauri/Cargo.toml --locked --release
distrobox enter dev -- python3 packaging/linux/build-packages.py \
  --source-date-epoch "$(git show -s --format=%ct HEAD)"
distrobox enter dev -- python3 packaging/linux/verify-packages.py dist/packages
```

验证器解析三种真实格式，拒绝额外文件/目录、错误 owner/mode、链接、特殊文件、
依赖、maintainer 动作、glibc 要求、checksum 或 index 字段，并证明三种 payload
一致且没有 `.ko`。Release 门禁会双构建并要求包逐字节相同。

## 安装与激活

```sh
sudo apt install ./ds5bridge_VERSION-1_amd64.deb
sudo dnf install ./ds5bridge-VERSION-1.x86_64.rpm
sudo pacman -U ./ds5bridge-VERSION-1-x86_64.pkg.tar.zst
```

正常重启是最简单的激活方式。管理员也可明确重启 Bluetooth 与 DS5Bridge，但会
断开全部蓝牙设备。daemon 仍只接受精确已验证内核 bundle。

## Remove 与 Purge

普通 remove 保留 `/var/lib/ds5bridge`：

```sh
sudo apt remove ds5bridge
sudo dnf remove ds5bridge
sudo pacman -R ds5bridge
```

Debian：

```sh
sudo apt purge ds5bridge
```

RPM/Arch：

```sh
sudo ds5bridge-purge --request
sudo dnf remove ds5bridge

sudo ds5bridge-purge --request
sudo pacman -R ds5bridge
```

purge helper 会先验证 retained-state schema、路径、owner、mode 和类型。未知
schema、额外路径、链接或特殊文件 fail-closed。失败时保留 state/marker；重新
安装同版本检查并重试，不要手工递归删除。
