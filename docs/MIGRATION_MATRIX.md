# 迁移矩阵 / Migration Matrix

本文件是把混合了 UI、打包、内核管理器的 legacy `ds5bridge` 完整产品仓库，剪枝为
纯粹 `ds5bridge-runtime` 的权威审计记录。**在完成本矩阵前不得开始大规模删除**
（见 `RUNTIME_REFACTOR_PROMPT.zh-CN.md` 第 5 节）。

- Legacy 完整产品：tag `v0.1.11`，提交 `9386921`（保留，不改写历史）。
- 重构分支：`refactor/runtime`。
- 基线（dev 容器，`main` @ `9386921`，全部通过）：
  - `cargo fmt --check` → 0
  - `cargo test --workspace` → 0
  - `cargo clippy --workspace --all-targets -- -D warnings` → 0

分类图例：

| 决定 | 含义 |
|---|---|
| `KEEP` | 已经是纯 runtime，原样保留 |
| `REFACTOR` | 保留能力，解除 UI / 安装 / 模块生命周期耦合 |
| `MERGE` | 合并进更清晰的 runtime crate |
| `MOVE_TO_KERNEL` | 权威实现应进入 `ds5bridge-kernel` |
| `DOWNSTREAM` | 未来由具体系统产品重写，本仓库不留实现 |
| `DELETE` | 生成物、重复抽象、过期文档或无价值代码 |

---

## 1. 顶层目录 / 文件

| 路径 | 用途 | 真实调用者 | 决定 | 目标位置 | 覆盖测试 |
|---|---|---|---|---|---|
| `crates/` | Rust workspace | 见第 2 节 | REFACTOR | 收敛到 6 crate | 见第 2 节 |
| `ui/` (70 文件) | Decky/desktop/组件/Tauri/Python bootstrap/purge | 产品前端 | DELETE | 无（历史 + `v0.1.11` 已存） | — |
| `packaging/` (13 文件) | systemd/udev/wireplumber/deb-rpm-arch/desktop | 产品安装 | DELETE（先抽事实，见 §5） | 下游产品 | — |
| `config/kernel-contract.json` + `.schema.json` | 内核交付合同（下游消费副本） | 仅 `ds5-kernel-manager`（已确认 grep 无其它引用） | DELETE | 权威在 `ds5bridge-kernel`（§4） | — |
| `keys/` (5 文件) | Minisign 发布公钥 + 测试消息 | 仅 `ds5-kernel-manager` (`include_str!`) | DELETE | 下游/kernel 仓库 | — |
| `scripts/` (6 文件) | 采集/验证/安装脚本 | 见 §6 | 分类 | 保留者移 `tools/` | — |
| `tools/` (6 C 文件) | Windows/UAC 协议对照采集 | 协议回归证据 | 分类（§6） | `tools/` | — |
| `.github/workflows/` | CI + release | GitHub Actions | REFACTOR（§7） | 精简 runtime CI | — |
| `.github/release-notes/*.md` (12) | legacy 产品发布说明 | 旧 release 流程 | DELETE | 历史保留 | — |
| `docs/` (24 文件) | 文档 | 见 §8 | 分类 | 8 文档目标集 | — |
| `README.md` / `README.zh-CN.md` | “Installer Preview” 产品说明 | 用户 | REFACTOR（重写） | runtime README | — |
| `Cargo.toml` / `Cargo.lock` | workspace | cargo | REFACTOR | 更新 members / 排除项 | — |
| `.gitignore` | 忽略规则 | git | REFACTOR | 去掉 ui/decky zip 死行 | — |
| `LICENSE` | MIT | — | KEEP | — | — |

生成物核查（`git ls-files` + `git check-ignore`）：`target/`、`dist/`、`node_modules`、
`__pycache__`、`.zip`、`.ko`、`.so` **均未被 git 跟踪**，`.gitignore` 生效。无需 `git clean`。
唯一被跟踪的生成类文件随 `ui/` 一起消失（`ui/pnpm-lock.yaml`、
`ui/desktop/src-tauri/Cargo.lock`、`ui/desktop/src-tauri/gen/schemas/*`、
`ui/components/src/__snapshots__/*.snap`、`ui/desktop/src-tauri/icons/icon.png`）。

---

## 2. Rust crates：13 → 6

### 2.1 现状依赖图（已验证：单向、无环、5 层 DAG）

```
L4  ds5-control ──────────────► ds5-bridge, ds5-kernel-manager, ds5-diagnostic, ds5-telemetry
L3  ds5-bridge ──────────────► ds5-access, ds5-audio, ds5-gadget-hid, ds5-hidraw,
                                ds5-protocol, ds5-telemetry, ds5-usb, ds5-diagnostic
L2  ds5-audio ───────────────► ds5-transport, ds5-protocol, ds5-diagnostic, ds5-telemetry
L1  ds5-transport ───────────► ds5-hidraw, ds5-protocol, ds5-diagnostic, ds5-telemetry
    ds5-gadget-hid ──────────► ds5-hidraw, ds5-usb
    ds5-uhid-hook (cdylib) ──► ds5-protocol, ds5-usb            （独立 artifact，不在主树）
L0  ds5-protocol, ds5-usb, ds5-hidraw, ds5-access, ds5-telemetry,
    ds5-diagnostic, ds5-kernel-manager   （叶子）
```

已 grep 确认：`protocol/usb/telemetry/diagnostic/hidraw/access` 对 `ds5_control/ds5_bridge/lifecycle`
零引用；`transport/audio` 对 `control/bridge` 零引用。纯逻辑不反向依赖 Linux 生命周期。

### 2.2 目标形态（6 crate）

```
crates/
  ds5bridge-protocol     HID/USB/control wire types + golden vectors（纯，无 I/O）
  ds5bridge-linux-io     BlueZ/hidraw/FunctionFS/内核设备 I/O + 单写者 transport
  ds5bridge-audio        音频/Opus/ring/UAC（实时边界，独立 artifact）
  ds5bridge-core         功能状态、桥接语义、能力、纯逻辑
  ds5bridge-runtime      前台二进制 ds5bridge-runtime、会话编排、进程生命周期
  ds5bridge-bluez-hook   必须单独交付的 LD_PRELOAD cdylib
```

### 2.3 逐 crate 去向

| 现 crate | 行数 | 决定 | 目标 crate | 理由 / 测试去向 |
|---|---|---|---|---|
| `ds5-protocol` | 1436 | MERGE | `ds5bridge-protocol` | HID/CRC wire types；firmware/CRC/协议 golden vectors 归此 |
| `ds5-usb` | 1054 | MERGE | `ds5bridge-protocol` | Sony USB 复合设备描述符契约；descriptor sha256 golden 归此 |
| `ds5-telemetry` | 615 | MERGE | `ds5bridge-protocol` | 纯 L0 原语，被 transport/audio 消费，必须在底层避免环 |
| `ds5-diagnostic` | 554 | MERGE | `ds5bridge-protocol` | 同上，纯可移植 I/O，`#![forbid(unsafe_code)]` |
| `ds5-control/src/message.rs` | 517 | MERGE | `ds5bridge-protocol` | control wire types（自述“协议即类型”）；控制协议兼容性测试归此 |
| `ds5-hidraw` | 269 | MERGE | `ds5bridge-linux-io` | 薄设备封装（唯一 unsafe ioctl 之一） |
| `ds5-gadget-hid` | 1185 | MERGE | `ds5bridge-linux-io` | FunctionFS `ep0`；`lib.rs` 仅 8 行 facade，溶解 |
| `ds5-access` | 1123 | MERGE | `ds5bridge-linux-io` | `/run` 可逆 udev ACL claim controller |
| `ds5-transport` | 1463 | MERGE | `ds5bridge-linux-io` | 单写者热路径；保留“one writer”不变量为独立模块 |
| `ds5-audio` | 3843 | KEEP→重命名 | `ds5bridge-audio` | 实时边界（4 非阻塞 owner）+ 重外部依赖（alsa/opus），指示明确不拆 |
| `ds5-bridge` | 4883 | REFACTOR/拆 | `ds5bridge-core` + `ds5bridge-runtime` | `State/probe_state`→core；session/gadget/supervisor→runtime |
| `ds5-uhid-hook` | 1053 | REFACTOR→重命名 | `ds5bridge-bluez-hook` | 独立 cdylib，活在 bluetoothd 地址空间，fail-open，永不链入 daemon |
| `ds5-control` | 8968 | REFACTOR | `ds5bridge-runtime` | 见 §3；剪掉产品生命周期，保留会话/设置/控制面 |
| `ds5-kernel-manager` | ~16k | DELETE | 无 | 见 §4，整包删除，无需迁移 |

**待定拍板**：`ds5bridge-core` 是否值得从 `lifecycle.rs`/`bridge/lib.rs` 抽出。若不抽，`core`
并入 `runtime` → 5 crate（仍在 4–7 范围）。建议抽出，让能力/状态模型脱离 Linux I/O。

不变量（须编码）：`ds5bridge-protocol`、`ds5bridge-audio` 永不获得指向 `runtime`/`linux-io`
的边；`core` 可依赖 linux-io + audio，但不得依赖 `runtime`（二进制/server）。

---

## 3. ds5-control 剪枝（REFACTOR，不整删）

控制协议是**字符串方法派发**（`Request{id, method, params}`），方法清单在
`server.rs::handle()` 的 `match` 里，不是 enum 变体。

### 3.1 保留的 runtime 核心方法

`status`、`input.poll`、`audio.set`、`audio.buffer`、`audio.pace`、`audio.trim`、
`audio.test`、`controller.tuning`、`controller.idle_disconnect`、`subscribe`、
`unsubscribe`、`bridge.start`（改为直接 `supervisor.start()`）、`bridge.stop`、
`settings.reset`（仅 `input` / `audio` scope）。

### 3.2 删除的产品生命周期方法（server.rs:955–1102）

`system.refresh_platform`、`system.refresh`、`system.load_policy`、
`system.developer_mode`、`system.load`、`system.install`、`system.build_local`、
`system.update`、`system.unload`、`system.remove`、`test.lifecycle_progress`，
以及 `settings.reset` 的 `system` scope。

### 3.3 文件级处置

| 文件 | 行数 | 决定 | 说明 |
|---|---|---|---|
| `src/lifecycle.rs` | 5060 | DELETE（整文件） | 几乎 100% 产品级安装/模块/更新/清理；真正会话生命周期在 `ds5-bridge::Supervisor` 与 bin 主循环。唯一保留语义 `supervisor.start()` 上移至 `bridge.start` |
| `src/message.rs` | 517 | REFACTOR→MERGE protocol | 删 `LifecycleStatus` 引用（:14）与 `Status.system` 字段（:127）；bump `PROTOCOL_VERSION`（:21，当前 17） |
| `src/server.rs` | 2133 | REFACTOR | 删 system.* 臂、lifecycle/CandidateSource 导入（:31,:37）、`handle/status_of/serve/push_loop` 的 `lifecycle` 形参 |
| `src/settings.rs` | 467 | KEEP | 干净：仅运行时设备/音频/输入调校，0600 原子写；无模块缓存/下载/收据/Decky 状态 |
| `src/bin/ds5bridged.rs` | 770 | REFACTOR | 删 `KernelAutoLoader`（:52-125）、内核自动加载（:405-459）、集成门（:461,:466-500）、`DS5BRIDGE_LIFECYCLE_PATH`；自动挂载改为直接 `supervisor.start()`。前台进程本身合规（无 daemonize/fork/systemctl/modprobe） |
| `src/lib.rs` | 21 | REFACTOR | 去 `pub mod lifecycle;`；facade 随合并消失 |
| `Cargo.toml` | — | REFACTOR | 移除 `ds5-kernel-manager` 依赖 |

二进制入口路径注入（已合规）：`--socket PATH`（默认 `/run/ds5bridge/control.sock`）、
`--diagnostic-log PATH`、`--seconds/--mic/--quiet`。无硬编码 Decky/发行版路径。

---

## 4. ds5-kernel-manager（DELETE，无需迁移）

自查结论（两次子任务因 API 错误中断，改由主流程 grep 直接确认）：

1. **无外部消费者**：`grep` 确认除 kernel-manager 自身外，无任何代码引用
   `kernel-contract.json` / `EMBEDDED_CONTRACT` / `Contract` 类型。
2. **ABI 概念仅 `lifecycle.rs` 使用**（`accepted_abis` / `descriptor_contract_revision`
   / `vermagic`），而 lifecycle.rs 整体删除。真实数据通路（`ds5-usb`/`ds5-bridge`/
   `ds5-gadget-hid`）不消费 kernel-contract。
3. **权威定义已在 kernel 仓库**：`ds5bridge-kernel` 的 `kernel/bundle.json`、
   `kernel/bundle.schema.json`、`release/manifest.schema.json` 已含
   `descriptor_contract_revision` / `accepted_abis` / `load_order` /
   `required_kernel_dependencies`。**runtime → kernel 无新增迁移项。**

kernel-manager 各源文件均为产品生命周期实现（下载 headers、Podman/local build、
artifact fetch、Minisign 签名、模块 cache/staging/install/load/stop/remove 事务、
Stage qualification、manifest 发布），全部 DELETE。`bin/ds5-kernel-probe.rs` 为
安装/构建侧工具，DELETE。

删除连带修改：workspace `Cargo.toml` members 去除该 crate；`ds5-control/Cargo.toml`
去除依赖（随 §3 完成）；CI `--workspace` 自动覆盖，无需逐 crate 改。

runtime 侧只在 `docs/KERNEL_INTERFACE.md` + `contracts/kernel-requirements.v1.json`
声明它**消费**的最小内核接口（设备节点、ABI 版本、能力），不复制可独立演化的合同。

---

## 5. 删除前必须抽取的协议事实

以下事实当前仅存于 packaging/scripts/docs，删除前写入 runtime 合同/文档
（`CONTROL_API` / `KERNEL_INTERFACE` / `DOWNSTREAM_INTEGRATION` / `features.v1.json`）。

VID/PID `054c:0ce6`、245B USB / 289B HID 描述符及其 sha256 **已硬编码在
`ds5-usb`**，安全。以下为有风险项：

- **内部音频卡身份**：gadget 侧 ALSA 卡固定 id `DS5BridgeInt`，须以 `ACP_IGNORE=1`
  / `PULSE_IGNORE=1` 对 Pulse/PipeWire 隐藏。**注**：此规则已内联为
  `ds5-bridge/src/native/gadget.rs` 常量 `INTERNAL_AUDIO_RULE`，运行时写入 `/run/udev/rules.d/`
  （tmpfs、会话级、teardown 删除），与 `packaging/udev/*.rules` 内容一致但**不是产品安装**
  → 数据通路 KEEP；仅需把测试里 `include_str!("../../../../packaging/udev/…")`
  （gadget.rs:1336，测试代码）改为 crate 内 fixture。
- **WirePlumber USB-Container 规则**：`alsa_output.*usb-ds5bridge-v.*` 的 `HiFi` sink 设
  `device.bus=ds5bridge-route`、`sysfs.path=""`，剥离 USB 祖先使 Windows 见单一 4ch 渲染端点；
  `SpeakerHaptic`/`HeadphonesHaptic` 保留 USB 祖先。出处 `packaging/wireplumber/90-*.conf` → `DOWNSTREAM_INTEGRATION`。
- **BlueZ hook 机制**：`bluetooth.service` 的 systemd drop-in 注入
  `LD_PRELOAD=…/libds5bridge-bluez-hook.so`。出处 `packaging/systemd/bluetooth.service.d/*` → `DOWNSTREAM_INTEGRATION`。
- **UAC / 音频接口矩阵**：4 接口（Control 1.0 / 播放 ep 0x01 OUT S16_LE 48k 4ch /
  采集 ep 0x82 IN 2ch / HID ep 0x84 IN + 0x03 OUT）；FU2 播放增益 `-25600..0`(1/256 dB)、
  FU5 采集增益 `0..12288`；播放声道 `FL,FR,RL,RR`（RL/RR=触觉）。出处
  `docs/NATIVE_USB_BASELINE.md`（保留为 KERNEL_INTERFACE 依据）。
- **BT 输出帧 / CRC**：报告 `0x31/0x32/0x36/0x39`；CRC-32 seed output `0xA2`、
  BT input `0xA3`、Feature `0x53`，poly `0xedb88320`；默认节流 21333µs。出处
  `docs/PROTOCOL.md`（保留）。
- **内核对象名**：UDC `ds5bridge-vhci-udc.0`、HCD `ds5bridge-vhci-hcd.0`、
  gadget `/sys/kernel/config/usb_gadget/ds5bridge_native`、FunctionFS
  `/run/ds5bridge/functionfs/ds5hid`、control socket `/run/ds5bridge/control.sock`。
  出处 scripts → `KERNEL_INTERFACE`。
- **发行版依赖**（`glibc>=2.39`、x86_64、bluez/alsa/opus/wireplumber…）：出处
  `packaging/linux/providers.json` → `DOWNSTREAM_INTEGRATION`（供下游打包者参考）。

---

## 6. scripts / tools

| 路径 | 决定 | 说明 |
|---|---|---|
| `scripts/capture-dualsense-baseline.sh` | KEEP → `tools/` | 只读基线采集（USB/HID 描述符 + sha256、Feature、ALSA/UCM）；产出了 `ds5-usb` golden hash |
| `scripts/dump-hid-features.pl` | KEEP → `tools/` | 解析 HID 报告描述符读 Feature，供上者调用 |
| `scripts/qualify-native-bluetooth.sh` | KEEP → `tools/` | 端到端原生会话资格验证（依赖 kernel 仓库产物，标注 hardware） |
| `scripts/run-host-diagnostic.sh` | KEEP → `tools/` | 有界内核/设备证据采集 |
| `scripts/reproduce-kernel-freeze.sh` | KEEP → `tools/` | 音频/HID 压力矩阵（端点/声道/速率契约的可执行形式） |
| `scripts/verify-release-tag.py` | DELETE | 旧发布版本一致性门（绑定 ui/tauri 清单） |
| `tools/read-dualsense-uac1.c` | KEEP | 只读 UAC1 控制读取，唯一原始 UAC 范围采集 |
| `tools/win-hid-inspect.c`, `win-audio-interface-inspect.c` | KEEP | Windows HID/音频端点对照，Container 隐藏需求证据 |
| `tools/win-dualsense-{audio,output,plugin}-inspect.c` | KEEP（可选） | Windows DLL 协议对照证据；若严格 Linux-only 可 DELETE |

脚本不得写系统 / 安装服务 / 假扮下游管理器（保留者均为只读采集/验证）。

---

## 7. CI / release workflow

### `.github/workflows/ci.yml`

| Job / step | 决定 |
|---|---|
| `rust`：checkout、apt(libasound2/libclang/libopus)、toolchain | KEEP |
| `rust`：仓库边界 + 契约 JSON 校验（`.ko`/kernel 路径须为空、`jq` 契约、`bash -n`） | KEEP（改为校验新 contracts/） |
| `rust`：`cargo fmt --check` + `cargo test --workspace --locked` | KEEP |
| `rust`：`cargo clippy -D warnings` + `cargo build --release` | KEEP |
| `rust`：上传 userspace payload | DELETE 或重定向 |
| `ui` 整个 job | DELETE |
| `decky` 整个 job | DELETE |
| `ordinary-packages` 整个 job | DELETE |

### `.github/workflows/release.yml`

整体基本 DELETE（产品发布流水线：Decky ZIP + deb/rpm/arch + prerelease）。
仅把内核边界断言并入 ci.yml。新 runtime release 只发布 runtime 二进制、
hook artifact、contracts、源码与 SHA-256（后续实现，不在本次 tag）。

---

## 8. docs 处置

目标集：`README(.zh-CN)`、`ARCHITECTURE(.zh-CN)`、`FEATURES(.zh-CN)`、
`CONTROL_API`、`KERNEL_INTERFACE`、`DOWNSTREAM_INTEGRATION(.zh-CN)`、`DEVELOPMENT`、
`MIGRATION_MATRIX`。

| 现文档 | 决定 | 去向 |
|---|---|---|
| `docs/README.md/.zh-CN` | REWRITE | 新 8 文档索引 |
| `docs/ARCHITECTURE.md/.zh-CN` | REWRITE | 去 Decky/desktop/installer 叙事，保留仓库/内核边界、native 会话、数据通路 |
| `docs/PROTOCOL.md/.zh-CN` | KEEP→折入 | BT 帧/CRC/调度，权威，折入 KERNEL_INTERFACE 或保留 |
| `docs/NATIVE_USB_BASELINE.md/.zh-CN` | KEEP→KERNEL_INTERFACE | 实测 USB/HID/UAC 事实，权威 |
| `docs/SPEC.md/.zh-CN` | REWRITE→拆 | 契约蒸馏进 CONTROL_API + KERNEL_INTERFACE + FEATURES |
| `docs/DEVELOPMENT.md/.zh-CN` | REWRITE | 去 pnpm/Decky/Tauri，保留 Rust 工作区门 + `tools/` 诊断表 |
| `docs/INSTALLATION.md/.zh-CN` | DELETE | Decky/deb/rpm/arch 安装生命周期 |
| `docs/UI_DESIGN.md/.zh-CN` | DELETE | 纯前端 |
| `docs/STEAMOS_LOCAL_BUILD.md/.zh-CN` | DELETE | SteamOS 本地构建；扩展点折入 DOWNSTREAM |
| `docs/RELEASES.md/.zh-CN` | DELETE | 产品下载/校验 |
| `docs/ROADMAP.md/.zh-CN` | DELETE | 产品验收门 |
| `docs/MODULE_LIFECYCLE.zh-CN.md` | DELETE | Decky 模块生命周期 UI |
| `docs/STAGE7_TESTING.zh-CN.md` | DELETE | Stage-7 硬件测试清单 |

新增（从代码 + 保留文档合成）：`FEATURES`（由 `contracts/features.v1.json` 生成或测试强制同步）、
`CONTROL_API`（`server.rs`/`message.rs` 方法集，权威在此而非 UI）、
`KERNEL_INTERFACE`（`kernel-requirements.v1.json` + NATIVE_USB_BASELINE + 内核对象名）、
`DOWNSTREAM_INTEGRATION`（packaging 节点路径 + hook 机制 + providers 依赖）。

---

## 9. 功能合同（新增 contracts/）

```
contracts/
  features.v1.json          功能语义唯一权威来源
  control-api.v1.json       版本化控制协议 schema + 稳定错误码
  kernel-requirements.v1.json  runtime 消费的最小内核 ABI/能力声明
  schemas/                  上述 JSON schema
conformance/                一致性测试（校验 features ↔ settings ↔ 文档同步）
```

功能须从现有实现/测试审计（非 UI 文案）。至少核对：`bridge.enabled`、
`audio.microphone.enabled/source`、`audio.speaker.attenuation_{left,right}`、
`feedback.haptics.attenuation_{left,right}`、`feedback.rumble.attenuation`、
`feedback.trigger.attenuation`、`input.poll_mode`、`controller.idle_disconnect`，
以及连接状态/回报率/丢包/延迟/音频 underrun 等 diagnostics。无法证明已实现者标
`experimental`/`planned`，控制 API 不得谎报可用。

---

## 10. 里程碑提交顺序

1. `docs: 添加迁移矩阵与目标架构`（本文件）
2. `refactor: 抽离 runtime-only control API`（剪 ds5-control 生命周期方法）
3. `refactor: 删除 kernel manager`（整包 + 依赖 + config/keys）
4. `refactor: 删除 UI 与打包`（`ui/` + `packaging/` + 旧 release notes/脚本，先抽事实）
5. `refactor: 合并重命名 crates`（13 → 6）
6. `feat: 建立功能合同与一致性测试`（contracts/ + conformance/）
7. `ci+docs: 重写 CI 与文档`

每个里程碑前跑对应测试；重大删除后跑全 workspace。使用 `git rm`，不搬入 `legacy/`。
不改写 `v0.1.11` 或任何已发布 tag，不 force-push。GitHub 仓库重命名为验收通过后的**独立确认步骤**（先确认 `ds5bridge-runtime` 不存在——当前已确认不存在）。
