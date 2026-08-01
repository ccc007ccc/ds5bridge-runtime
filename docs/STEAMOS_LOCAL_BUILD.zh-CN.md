# SteamOS 快速本地构建合同

## 目标

当前产品只承诺 SteamOS。普通用户从 Decky 页面点击一次“本地构建”后，DS5Bridge
必须自行完成环境检查、下载、编译、校验、安装候选和临时环境清理；不得要求用户开启
SteamOS 开发者模式、解除只读根目录、安装宿主编译器或手工运行命令。

“本地构建”表示最终 `.ko` 在用户机器上，针对当前完整 `uname -r` 编译。CI 只预制
不包含目标内核模块的通用构建器，不代替用户编译。

## 唯一产品链路

```text
探测 SteamOS、完整 uname -r、精确 Valve headers 包和 rootless Podman
-> 获取不可变源码计划
-> 下载并校验小型源码归档
-> 命中或下载内容寻址的 SteamOS builder OCI 归档
-> rootless Podman load（禁止用户机器 podman build）
-> 用 builder 从 Valve 仓库下载并验证精确 headers 包
-> 两次断网编译
-> 比较产物并校验 ABI、ELF、依赖、vermagic、hash 和 Stage
-> 原子发布新候选；更新时此刻之后才停止旧模块
-> podman system reset 并删除工作区
```

用户机器上明确禁止下面这些旧路径：

- 从 Docker Hub 拉基础镜像；
- `podman build` / Buildah 现场组装工具链；
- 在宿主执行 `pacman -S`、安装 headers、GCC、LLVM、DKMS；
- 为了更新先删除当前可用候选；
- 用关闭页面或前端 Promise 代表任务结束。

## 发布物与缓存所有权

构建器和源码使用两个不可变 Release：

- builder Release：预制 SteamOS OCI archive、描述文件、SHA-256；
- source Release：源码归档、计划、SHA-256。计划精确引用 builder Release、文件、大小、
  SHA-256、镜像名称和 builder context hash。

builder 不包含某个内核的 headers，因此同一个 builder 可服务后续 SteamOS 内核。源码
未修改构建脚本时也可复用同一个 builder。下载缓存按 SHA-256 命名；Podman storage、
headers 解包目录和编译输出始终属于单次任务并在成功或失败后清理。

“删除模块”删除 DS5Bridge 的候选模块、源码/builder/headers 下载缓存、构建收据和中断
残留，不卸载 Decky 插件。Decky 插件本体仍只由 Decky Loader 卸载。

## 可观察任务阶段

daemon 是任务状态的唯一来源，至少公开：

1. 检查 SteamOS 与当前内核；
2. 下载构建计划；
3. 下载源码；
4. 下载或复用构建器；
5. 加载构建器；
6. 下载当前内核 headers；
7. 第一次编译；
8. 第二次编译；
9. 比较与校验；
10. 安装候选；
11. 清理临时环境。

页面离开或刷新后必须从 daemon 快照恢复任务、阶段、已耗时和安全日志。失败必须保留
具体阶段和可操作原因；不能退回一个没有解释的“安装模块”按钮。

## 其他发行版扩展接口

其他发行版当前明确返回 `local_build_steamos_only`，不进入可用能力或 UI 来源选择。
以下接口保留，未来必须分别实现和验收后才可重新开放：

- **平台探测器**：`platform::Provider` 与 `HostPlatform`，负责识别系统、架构、完整内核
  release 和容器能力；
- **headers 提供器**：`HeadersSource` / `ResolvedHeadersInput`，负责给出可验证且精确
  对应运行内核的 headers 输入；
- **builder 提供器**：本地构建计划中按 `provider + architecture` 选择的不可变 builder
  artifact；
- **执行器**：`BuildExecutor`，输入统一源码、builder 和 headers，输出相同 manifest
  合同，不允许发行版分支绕过 ABI、ELF、vermagic、双构建或 Stage 门禁。

重新开放一个发行版前，至少需要真实机器端到端安装、更新保护、失败清理、加载、停止、
删除和 Decky 卸载回归；仅有单元测试或“能编译”不算产品支持。

### 代码位置与接入方式

| 扩展边界 | 当前代码位置 | 未来 provider 需要补什么 |
| --- | --- | --- |
| 平台探测 | `crates/ds5-kernel-manager/src/platform.rs` 的 `Provider`、`HostPlatform`、`HeadersSource` | 增加只读、受信任的发行版事实解析；不能执行安装命令 |
| headers 解析 | `platform.rs` 的 `detect_headers` 与 `local_build.rs` 的 `ResolvedHeadersInput` | 产生与完整 `uname -r` 精确绑定、可二次验证的输入 |
| builder 发布与选择 | `LocalBuildBuilderPlan.provider`、`resolve_target`，以及内核仓库 `release/local-build-plan.schema.json` | 发布独立不可变 builder，并增加 provider 专属的严格字段校验 |
| 通用执行与结果 | `local_build.rs` 的 `BuildRequest`、`BuildExecutor` 与候选发布流程 | 复用下载、双构建、比较、manifest 和候选事务，不复制安全门禁 |
| 产品能力门禁 | `crates/ds5-control/src/lifecycle.rs` 的本地构建 capability 与 `local_build_inputs` | 真实宿主资格通过后才把该 provider 从 `local_build_steamos_only` 放开 |

schema-3 当前故意只接受 SteamOS x86_64 builder；这是一条产品门禁，不是把其他
发行版的数据塞进 SteamOS 字段。未来扩展应新增 provider 专属 descriptor/校验并按
schema 演进，而不是把现有 URL、文件名或信任规则改成任意字符串。
