# 开发与验证

[English](DEVELOPMENT.md)

## 环境规则

SteamOS 是运行宿主。不要为了 DS5Bridge 向宿主安装通用编译工具链、内核头文件
或 DKMS。

- Rust、UI、Tauri 和安装包在 `distrobox enter dev` 中构建。
- 内核模块只使用 `ds5bridge-kernel` 的固定容器。
- 宿主命令只用于只读检查，或经过明确授权的运行测试。

普通测试不会 suspend、hibernate、reboot、关闭蓝牙、配对手柄或强制重连。

## Rust workspace

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge && \
   cargo fmt --all -- --check && \
   cargo test --workspace --all-targets --locked && \
   cargo clippy --workspace --all-targets --locked -- -D warnings && \
   cargo build --workspace --locked --release'
```

workspace 使用 Rust 1.85 并拒绝 Clippy warning。协议解析/序列化尽量保持纯函数；
I/O ownership 放在 access、transport、native session 或 lifecycle 层。

## UI 与 Decky

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && \
   pnpm install --frozen-lockfile && \
   pnpm verify && \
   pnpm package'
```

`pnpm verify` 构建、类型检查并测试所有适用 package。TypeScript 开启 unused
local/parameter 门禁。Decky packager 验证 API version、root flag、固定 payload
manifest、mode 和 hash，并递归拒绝链接与 `.ko`。

桌面与 Decky 必须共享 `@ds5bridge/core` 和 `@ds5bridge/components`，不得
在某个 shell 内再实现第二套协议或设置模型。

Decky Loader 按文件位置导入插件根目录的 `main.py`，Python module path 只增加
`DECKY_PLUGIN_DIR/py_modules`。因此 backend helper 必须位于该目录下的
`ds5bridge_backend` package；即使根目录导入在开发 shell 中可用，对 Loader
仍是错误。Python 测试与 staged-payload verifier 会在禁止写 bytecode 的情况下
复现这一 Loader 边界，ZIP 审计也拒绝 Python cache。

浏览器焦点不等于 Steam 手柄焦点。桌面保留共享 HTML panel；Decky 单独拥有只负责
呈现的纵向页面栈，使用 CommonUI 的 `Field`、`ToggleField`、`DropdownItem` 和
`SliderField`，两边仍共享同一个 `Bridge` hook 与 core type。生命周期确认必须留在
当前页面，不能把连接控制器交给脱离渲染树的 Modal。
概览不得拦截 B，每个子页通过 `Focusable.onCancelButton` 返回父页。Decky 不得出现
横排的独立焦点目标：应改用下拉、滑杆或纵向全宽 action。测试必须覆盖启动、B
导航，以及有符号滑杆的左右边界。

## Tauri 与普通包

```sh
distrobox enter dev -- cargo build \
  --manifest-path /home/deck/Code/Steam/ds5bridge/ui/desktop/src-tauri/Cargo.toml \
  --locked --release

distrobox enter dev -- python3 packaging/linux/build-packages.py \
  --source-date-epoch "$(git show -s --format=%ct HEAD)"
distrobox enter dev -- python3 packaging/linux/verify-packages.py dist/packages
distrobox enter dev -- python3 -m unittest \
  packaging/linux/tests/test_package_contract.py
```

Release 要在两个独立目录各构建一次 deb/RPM/Arch，并比较全部包和
`packages.json`。验证器解析真实包格式、maintainer script、依赖、owner、mode、
glibc symbol 上限和 payload hash。

## 内核集成

主仓库只包含消费端契约。在相邻内核仓库执行：

```sh
./scripts/kernel/build-local.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64
```

固定 builder 准备完成后，编译容器禁网。普通构建不加载模块。加载或 native
composite 资格测试必须完整匹配目标 `uname -r`、获得明确授权，并确认宿主可
安全失去临时虚拟设备。

## 安全诊断

| 工具 | 用途 |
| --- | --- |
| `scripts/capture-dualsense-baseline.sh` | 只读 USB/蓝牙描述符与 Feature 基线 |
| `scripts/run-host-diagnostic.sh` | 有界收集宿主状态和日志 |
| `scripts/qualify-native-bluetooth.sh` | 明确授权的 live native-session 资格测试 |
| `scripts/reproduce-kernel-freeze.sh` | 受控故障复现，不是普通测试 |
| `scripts/verify-release-tag.py` | tag/version/release 输入契约 |
| `packaging/linux/verify-packages.py` | 真实包结构与 payload 验证 |

`tools/` 下的 Windows inspection helper 用于对比原生描述符、HID、音频和插件，
不是 Linux 运行依赖。

原始抓包和诊断可能包含手柄标识、校准、路径和日志，应在 Git 外以私有权限保存。
禁止提交发布私钥、密码、`.ko`、包构建树或实体设备身份。

## 变更清单

1. 改生命周期前先读产品和 ownership 契约。
2. 保留 dirty worktree 中的用户改动。
3. 为解析、状态迁移和失败回滚补定向测试。
4. 在 distrobox 跑 Rust/UI 门禁。
5. 构建输入变化时跑包或内核双构建。
6. 检查文档链接和两种语言。
7. 硬件声明不得超过证据；SteamOS 结果不能证明其他发行版。
