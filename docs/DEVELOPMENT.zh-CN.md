# 开发与验证

[English](DEVELOPMENT.md)

## 环境规则

SteamOS 开发宿主不可变。不要为了本项目向宿主安装编译器、内核头文件、
打包工具或分析工具。在仓库根目录执行下列命令，构建与测试均在 `dev`
distrobox 中进行：

```sh
distrobox enter dev -- bash -lc '
  cargo fmt --all -- --check &&
  cargo test --workspace --all-targets --locked &&
  cargo clippy --workspace --all-targets --locked -- -D warnings &&
  cargo build --workspace --locked --release
'
```

源码检查和 Git 操作可以在宿主执行，因为它们不会修改不可变操作系统。编译、依赖
安装和分析工具始终留在 `dev` 内。普通测试不会配对/断开手柄、加载模块、重启
BlueZ、挂载 FunctionFS、睡眠、重启或关机。硬件资格测试仍是需要用户明确授权的
独立操作。

## Workspace 规则

依赖方向保持精简；下列箭头表示“依赖于”：

```text
ds5bridge-linux-io   -> ds5bridge-core
ds5bridge-audio      -> ds5bridge-core + ds5bridge-linux-io
ds5bridge-runtime    -> ds5bridge-core + ds5bridge-linux-io + ds5bridge-audio
ds5bridge-bluez-hook -> ds5bridge-core
```

协议/描述符纯逻辑放 `core`；Linux syscall 与 unsafe 边界放 `linux-io`；codec 和
固定缓冲放 `audio`；会话/进程编排放 `runtime`。Hook 始终是独立 `cdylib`，不得
链接 runtime 或 audio crate。

除非有实测边界，不引入 async runtime、provider 框架、安装器抽象或新 crate。
保持单一手柄 writer、有界固定容量队列和稳态无音频缓冲分配。

## 合同

公开行为变化必须在同一提交中同步机器合同与文档：

- `contracts/features.v1.json`
- `contracts/control-api.v1.json`
- `contracts/kernel-requirements.v1.json`

合同测试属于 `cargo test`；生产 runtime 不读取这些 JSON。

## 诊断

仓库保留只读采集和显式资格工具：

| 工具 | 用途 |
| --- | --- |
| `scripts/capture-dualsense-baseline.sh` | 采集 USB/HID/音频基线 |
| `scripts/dump-hid-features.pl` | 按 HID 描述符读取 Feature 报告 |
| `scripts/qualify-native-bluetooth.sh` | 使用相邻内核仓库做显式端到端硬件资格测试 |
| `ds5-diag-collector` | 有界采集内核诊断 ring |
| `ds5-native-host-check` | 主机侧原生 HID 枚举和报告检查 |
| `ds5-native-qualify` | 一次有界原生会话或残留恢复 |

`tools/` 下的 Windows 工具用于协议证据，不是 runtime 依赖。采集内容可能包含
手柄标识和校准数据，应以私有权限保存在 Git 之外。

## 变更清单

1. 保留脏工作树中的无关修改。
2. 模块交付、服务管理和 UI 不得回流本仓库。
3. 解析、所有权和回滚变化要补聚焦测试。
4. 在 `dev` 中运行完整 workspace 门禁。
5. 校验所有合同 JSON 和文档链接。
6. 只有用户明确授权才运行硬件资格测试。
7. 行为、合同、CI 和测试一致后停止，不追逐没有证据的微优化。
