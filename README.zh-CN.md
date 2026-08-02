# DS5Bridge Runtime

[English](README.md)

DS5Bridge Runtime 是 Linux 用户态数据通路：把一个经过 hook 的蓝牙
DualSense 暴露成一个原生 USB DualSense。本仓库不包含前端、安装器、包管理器、
内核构建器或服务管理器。

```text
BlueZ + ds5bridge-bluez-hook
        +-- 私有、只保留 raw 通道的 UHID 传输
        |
        v
ds5bridge-runtime --runtime-dir R --state-dir S
        |
        +-- hidraw / 蓝牙报告转换
        +-- ConfigFS + FunctionFS 原生 USB 复合设备
        +-- ALSA + Opus 扬声器、触觉和麦克风通路
        +-- R/control.sock 换行 JSON 控制 socket
```

Runtime 是下游产品使用的组件。例如 SteamOS 可以由独立仓库中的 Decky
插件提供界面；Decky 插件不属于本仓库。

## 包含内容

- `ds5bridge-core`：协议、USB 描述符、CRC、telemetry 和诊断。
- `ds5bridge-linux-io`：私有 hidraw 传输、FunctionFS 和临时手柄访问 claim。
- `ds5bridge-audio`：ALSA、Opus 以及固定缓冲音频/触觉处理。
- `ds5bridge-runtime`：supervisor、原生会话和控制服务。
- `ds5bridge-bluez-hook`：注入 BlueZ 的独立 `cdylib`。

Runtime 消费下游已经准备好的内核接口，不负责构建、下载、加载、停止或删除
内核模块，也不安装 udev、WirePlumber、BlueZ 或 systemd 配置。

## 启动

下游监督器必须提供绝对路径、私有目录，并以 root 启动：

```sh
ds5bridge-runtime \
  --runtime-dir /run/my-product/ds5bridge \
  --state-dir /var/lib/my-product/ds5bridge \
  --control-uid 1000
```

`--control-uid` 可选。不提供时控制 socket 仅服务自身可用；Runtime 不会从
logind、`sudo` 或环境变量猜桌面用户。`--no-auto`、`--mic`、`--no-mic`、
`--seconds`、`--quiet` 和 `--diagnostic-log` 是运行/测试选项。详见
[下游接入](docs/DOWNSTREAM_INTEGRATION.zh-CN.md)。

加载 hook 的 BlueZ 进程必须使用同一个绝对目录设置
`DS5BRIDGE_RUNTIME_DIR`。Hook 只读取一次该变量，快速路径 fail-open，麦克风帧
只会发送到该目录。

## 合同

机器可读合同位于 [`contracts/`](contracts/)：

- [`features.v1.json`](contracts/features.v1.json)：真实已实现功能，并明确本仓库
  不负责的部分。
- [`control-api.v1.json`](contracts/control-api.v1.json)：协议 19、方法、事件和
  稳定错误类别。
- [`kernel-requirements.v1.json`](contracts/kernel-requirements.v1.json)：最小内核
  对象和下游前置条件。

## 开发

SteamOS 开发宿主不可变。请在仓库根目录中执行下列命令，所有构建和
测试都在 `dev` distrobox 内进行：

```sh
distrobox enter dev -- bash -lc '
  cargo fmt --all -- --check &&
  cargo test --workspace --all-targets --locked &&
  cargo clippy --workspace --all-targets --locked -- -D warnings &&
  cargo build --workspace --locked --release
'
```

硬件资格测试是显式操作，并使用单独维护的内核仓库。普通构建和测试不会修改
宿主或加载模块。

## 文档

- [架构](docs/ARCHITECTURE.zh-CN.md) / [Architecture](docs/ARCHITECTURE.md)
- [功能](docs/FEATURES.zh-CN.md) / [Features](docs/FEATURES.md)
- [控制 API](docs/CONTROL_API.md)
- [内核接口](docs/KERNEL_INTERFACE.md)
- [下游接入](docs/DOWNSTREAM_INTEGRATION.zh-CN.md) /
  [Downstream integration](docs/DOWNSTREAM_INTEGRATION.md)
- [开发](docs/DEVELOPMENT.zh-CN.md) / [Development](docs/DEVELOPMENT.md)
- [蓝牙协议](docs/PROTOCOL.zh-CN.md)
- [原生 USB 基线](docs/NATIVE_USB_BASELINE.zh-CN.md)
- [迁移审计](docs/MIGRATION_MATRIX.md)

## 许可证

MIT，见 [LICENSE](LICENSE)。
