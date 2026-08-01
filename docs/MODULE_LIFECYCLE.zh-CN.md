# DS5Bridge 模块生命周期重构合同

本文是 SteamOS / Decky 界面、控制协议和 daemon 实现共同遵守的权威合同。它只描述
普通用户能看见的安装、使用、更新和清理路径。底层安全校验可以复杂，但不能把复杂度
泄漏成互相矛盾的按钮、静默无操作或消失的任务。

## 1. 已确认的问题

`v0.1.4` 的现场日志证明，安装来源和开发者模式弹窗持有了一个已经失效的
`useBridge` 控制器。Decky 打开脱离页面渲染树的 `showModal` 后可以卸载原面板，原面板
清理连接；弹窗仍可见，但其中的构建、网络检查和开发者模式动作不会再发送到 daemon。
旧代码又把“没有客户端”静默处理为 `undefined`，最终形成三种误导：

- 本地构建弹窗关闭，但没有任务开始；
- 网络检查没有开始，却显示“检查失败”；
- 开发者模式确认后没有写入，开关仍是关闭状态。

用户态更新后的状态投影也不完整：当 daemon 报告“没有可用候选，但仍有受管内核
数据”时，界面直接回到“安装模块”，没有说明原模块是否仍在、为何不可用以及应该删除
还是重新验证。

这些不是单个按钮缺陷，而是“页面、弹窗、本地 busy 状态和 daemon 各自维护真相”的
架构缺陷。

## 2. 四套生命周期必须分开

| 生命周期 | 拥有者 | 普通动作 | 绝不能隐式执行的动作 |
| --- | --- | --- | --- |
| Decky 插件包 | Decky Loader | 安装、覆盖更新、卸载 | 应用内自我卸载 |
| DS5Bridge 用户态 | Decky bootstrap | 安装/更新 daemon 和固定集成、启动 daemon、完成服务刷新 | 删除内核候选、加载内核模块 |
| 内核模块候选 | daemon | 本地构建、网络下载、加载、停止、删除 | 卸载 Decky 插件、删除普通设置 |
| 桥接会话 | daemon supervisor | 开始桥接、停止桥接 | 安装或删除模块 |

用户态动作在界面中命名为“完成 DS5Bridge 安装”“完成 DS5Bridge 更新”或
“修复 DS5Bridge 安装”。它们表示把当前插件附带的经验证版本发布到稳定运行目录，
不是另一套需要用户独立维护的“后台组件”。描述必须同时明确该动作不会删除、下载、
构建或加载内核模块；内核版本变化始终使用“更新模块”。用户态更新只允许停止桥接和
旧 daemon、原子切换用户态版本并重新启动 daemon。更新后前端必须无条件关闭旧
transport、建立新的连接世代并重新读取完整快照；不能根据旧连接表面上仍是
`connected` 或 `connecting` 就跳过重连。新 daemon 必须从磁盘重新识别模块状态；
识别失败时显示明确的恢复状态，不能伪装成从未安装。

应用内“删除模块”只处理内核模块生命周期：先停止桥接和卸载受管模块，再删除候选、
缓存、下载、本地构建及模块管理状态。Decky 插件、daemon、systemd、Bluetooth、
WirePlumber 和普通设置保留。

Decky Loader 在覆盖更新时也可能调用卸载 hook，因此 hook 只安排延迟清理；如果新插件
实例重新出现，它会取消该任务。只有插件目录没有恢复、确认是真正卸载时，任务才执行
完整宿主清理。协议 16 及更高版本下，它必须等待同一个 `system.remove` 任务成功且
`module_phase == absent`，之后才能移除 daemon 和系统集成。

## 3. 唯一产品状态机

daemon 返回一个规范化的 `module_phase`。前端不得再根据 ownership、candidate、runtime
等多个底层字段自行拼出另一套状态机。

| `module_phase` | 含义 | 页面主动作 |
| --- | --- | --- |
| `absent` | 没有候选、没有运行模块、没有需处理的模块数据 | 本地构建；检查网络下载 |
| `data_present` | 存在受管数据，但当前没有可用候选 | 更新模块；重新验证；删除模块 |
| `prepared` | 已验证候选精确匹配当前内核，尚未加载 | 加载模块；更新模块；删除模块 |
| `loaded` | 两个模块已加载、健康且所有权已记录 | 停止模块；更新模块；删除模块 |
| `recovery_required` | 存在部分、外来、失配或无法证明所有权的运行时 | 查看原因；只显示 daemon 明确允许的恢复动作 |
| `unavailable` | 平台探测或安全前置条件失败 | 重新探测；查看明确原因 |

长任务不创建新的产品状态。任务运行时保留上一个稳定 `module_phase`，同时通过唯一
`job` 描述正在发生的变化。例如：

```text
absent + job(build_local, running)  -> prepared + job(succeeded)
prepared + job(load, running)      -> loaded + job(succeeded)
loaded + job(unload, running)      -> prepared + job(succeeded)
任意受管状态 + job(remove, running) -> absent + job(succeeded)
```

失败时保留真实稳定状态并保存 `job(failed)`。界面必须同时显示“现在仍是什么状态”和
“刚才哪一步失败”，不能因为任务失败直接退回默认按钮。

## 4. 命令与任务合同

生命周期命令分为两类：

1. 即时设置：开发者模式、加载策略。请求必须等待 daemon 确认并返回最新快照。
2. 长任务：检查网络、本地构建、下载、模块更新、加载、停止、删除。daemon 接受后立即返回任务
   凭据，实际任务独立运行。

长任务接受响应：

```json
{
  "job_id": 42,
  "accepted": true,
  "snapshot_revision": 108
}
```

随后所有页面只消费 daemon 推送/查询得到的同一个快照：

```json
{
  "revision": 109,
  "module_phase": "absent",
  "developer_mode": true,
  "job": {
    "id": 42,
    "kind": "build_local",
    "state": "running",
    "stage": "preparing_container",
    "started_at_ms": 0,
    "updated_at_ms": 0,
    "completed_steps": 5,
    "total_steps": 13,
    "history": []
  }
}
```

规则：

- 同一时间最多一个内核生命周期长任务；第二个命令返回明确的 `lifecycle_busy` 和当前
  `job_id`。
- 命令一旦被接受，即使 Decky 页面关闭或连接断开，任务也继续执行。
- 页面重新打开后先读完整快照，立即恢复当前任务、已用时间和历史。
- 前端不得用 Promise 是否完成来代表任务是否运行，也不得维护第二个 lifecycle busy。
- 前端不得吞掉“客户端不存在/连接断开”；动作必须返回结构化失败并在原位置显示。
- 每个 daemon 进程内的快照带单调递增 revision；同一连接世代内，旧响应或旧事件不能
  覆盖较新的状态。daemon 更新重启后，前端必须为新连接建立新的 revision 基线。

### 4.1 本地构建执行链与身份边界

本地构建不是在 root 身份下直接运行编译器，也不会给 SteamOS 宿主安装 GCC、Make
或 headers。它固定为下面一条链路：

```text
读取平台、开发者模式和授权桌面用户
-> 清理可验证的 v0.1.7 旧构建与上次中断残留
-> 获取并校验 schema-3 源码计划
-> 为完整 uname -r 解析精确 Valve headers 身份
-> 在 `/var/tmp` 检查至少 8 GiB 可用空间
-> root 创建带 receipt 的私有工作区
-> root 下载、校验并只读化源码
-> 下载或复用按 SHA-256 缓存的预制 SteamOS builder OCI
-> root 创建固定结构的 deck 所有 OCI storage
-> 临时只开放工作区父目录的穿越权限
-> deck 通过 setpriv 运行 rootless Podman load，并显式使用 cgroupfs（不依赖用户 systemd 会话）
-> builder 联网下载、验签并解包当前内核的精确 Valve headers
-> deck 在断网容器中编译两次
-> deck 用固定 cgroupfs/root/runroot/tmpdir 执行 `podman system reset --force`
-> deck 用 `find -xdev` 清理普通残留，root 验证空目录后只移除顶层
-> root 恢复私有目录权限并比较两份产物
-> root 校验 manifest、ABI、ELF、依赖和完整 vermagic
-> root 发布内容寻址候选缓存并删除工作区
```

当前产品门禁只允许 `Provider::SteamOs` 进入这条执行链。Arch、Debian、Fedora 和
Generic 仍由平台探测器分类，但本地构建能力返回 `local_build_steamos_only`。
未来发行版必须接入 `platform::Provider`、`HeadersSource` / `ResolvedHeadersInput`
和本地构建计划的 `provider + architecture` builder 选择；统一 `BuildExecutor`
及 ABI、ELF、vermagic、双构建和 Stage 校验不允许按发行版分叉。

权限合同必须保持简单且可恢复：

| 路径 | 平时 | rootless Podman 运行时 | 所有者 |
| --- | --- | --- | --- |
| `/var/lib/ds5bridge` | `0755` | 不变；只保存模块状态和内容寻址缓存 | root |
| `/var/tmp/ds5bridge`、`kernel-builds`、当前 `.build-*` | `0700` | `0711`，只能穿越，不能列目录或写入 | root |
| `.build-*/source` | root 校验后只读 | `0555` 目录 / `0444` 文件 | root |
| `.build-*/oci-user` 及固定五个子目录 | 不存在或 `0700` | `0700` | 授权桌面用户 |

临时权限不能用裸 `chmod` 串联。Rust 构建器、Rust 中断清理和 Decky Python 卸载清理
都必须执行等价守卫：用 `O_NOFOLLOW | O_DIRECTORY` 打开并固定
`/var/tmp/ds5bridge`、`kernel-builds` 和 workspace 的 inode，验证固定布局、所有者和
不可写模式，再改为 `0711`；命令成功、
命令失败、清理失败和对象析构都通过已固定描述符恢复。daemon 崩溃可能留下安全的
`0711`，下一次受验证操作必须接受并规范回 `0700`；链接、inode 替换、错误所有者或
组/其他用户可写目录一律拒绝。

`oci-user` 初始化也必须是事务：父级仍为 `0700` 且不可达时，先创建空顶层并立即交给
receipt 记录的桌面 uid，再逐个创建和交付固定子目录；任一所有权切换失败只逐项移除
已知空目录。进程若在顶层 `chown` 前被强杀，清理器只接受“root 所有、`0700`、完全
为空”的初始化壳；顶层一旦归桌面 uid，内部就按 opaque storage 由该 uid 清空。由于
进程也可能在五个固定子目录全部交付前被强杀，清理器会先在仍为 `0700` 的受管祖先下
补齐或接管仅有的固定空目录，并拒绝链接、特殊文件、非空 root 目录和错误所有者；随后
才把祖先开放为 `0711`。由于
workspace 不向桌面 uid 开放写权限，最后的 `oci-user` 顶层只能由 root 在重新核对
inode、owner、mode 和空目录后执行一次非递归 `rmdir`。root 永远不递归解释 Podman
私有内容。正常构建收尾、模块删除和 Decky 卸载都必须先以 receipt 中的 uid/gid 和
固定私有 `HOME`、`XDG_RUNTIME_DIR`、`TMPDIR` 调用 Podman 自身的 `system reset
--force`，让 user namespace 回收 subordinate-UID overlay；随后才以同一 uid 执行
`find -xdev -mindepth 1 -delete` 清理普通残留。

失败后的产品语义如下：

- 计划、目标、Podman、headers 或空间预检失败：安装任务不创建大体积存储，更新任务
  不得停止或删除旧模块；
- 已创建工作区但尚未发布候选时失败：保留失败阶段和安全日志，并立即尝试清理容器与
  工作区；无法当场清理的受管残留由下一次构建、删除模块或 Decky 卸载处理；
- 构建失败同时 OCI 清理也失败：主构建错误与附加清理错误都进入任务诊断；
- daemon/SteamOS 中断：重启后显示真实 `data_present`，允许重新构建或“删除模块”，
  不能伪装成一次仍在运行的任务；
- 候选只有通过双构建一致性及完整 consumer contract 后，状态才能变为 `prepared`。

## 5. Decky 页面合同

模块页是整个模块生命周期的唯一操作页面。概览只显示当前阶段和进入模块页的下一步，
不复制另一套判断逻辑。

模块页从上到下固定为：

1. 当前状态：用户态版本、完整内核版本、模块阶段、开发者模式。
2. 当前任务：只要 `job.state != idle` 就始终显示；运行中显示阶段、用时、进度和日志；
   完成后显示结果；失败后显示原因和可执行恢复动作。
3. 开发者资格门禁；正式 Stage 8 后仍保留为高级设置，但不会成为安装前置条件。
4. 当前阶段允许的动作。
5. 高级选项：加载策略和诊断入口。

生命周期动作不再放进 `showModal`。无模块时点击“安装模块”、已有受管模块时点击“更新
模块”，都会在当前页面展开同一个来源选择区，页面本身和连接控制器不能被卸载：

- **本地构建并安装/更新**：点击后立即在原位置显示“正在提交”，daemon 接受后切换为任务卡。
- **检查网络下载**：检查本身是可见任务；“当前内核没有预编译包”是成功结果，不是失败。
  只有精确包存在时才出现“下载并安装/更新”。

模块更新不是前端串联的“删除请求 + 构建请求”。来源确认后必须由 daemon 接受一个连续
任务，并在同一个任务 ID 下执行：

```text
预检并获取所选来源 -> 本地构建或网络下载 -> 校验并发布新候选
-> 停止桥接 -> 卸载当前受管模块 -> 完成候选切换
```

网络更新必须先完整下载并验证当前内核的精确 release；本地更新必须先完成两次构建、
空间检查和全部产物验证。任何准备失败都保持旧模块与当前桥接不变。只有新候选已安全
进入内容寻址缓存后，任务才短暂停止桥接并卸载旧模块；任务必须保留失败阶段和原因，
不能悄悄退回一个“安装模块”按钮。旧的 last-known-good 缓存可以保留到新候选通过加载
健康检查，它不是临时构建残留。

风险确认使用页面内确认区，不能把连接控制器传到独立 modal。确认后按钮保持“正在
保存”，直到 daemon 返回的新快照明确显示开发者模式已开启；失败则保留关闭状态并显示
错误。

任何动作都必须满足：

- 点击后 100 ms 内出现“正在提交”反馈；
- daemon 接受后显示任务 ID 或设置保存结果；
- 不能先销毁操作界面再提交命令；
- 不能因为页面导航隐藏任务；
- 不能把“无精确下载”写成“检查失败”；
- 不能把 `undefined` 或失联当作成功、取消或无事发生。

## 6. 开发者模式

开发者模式是 daemon 持久设置，不是 UI 临时开关：

- 默认关闭，最低产品阶段为 Stage 8；
- 开启后最低产品阶段为 Stage 7；
- 只放宽产品 Stage，其他安全与兼容校验全部不变；
- 开启/关闭必须由 daemon 返回的新 revision 确认；
- 如果现有 Stage 7 数据在正式模式下不可用，`module_phase` 应为 `data_present`，并明确
  提示“开启开发者模式后可重新验证”，而不是显示成全新安装。

## 7. 必须通过的用户路径

### 干净安装

```text
Decky 安装插件 -> 安装用户态 -> 开启开发者模式 -> 本地构建
-> 页面持续显示进度 -> prepared -> 加载 -> loaded -> 完成设置 -> 开始桥接
```

### 用户态更新

```text
loaded/prepared -> 更新用户态 -> daemon 重启并重读同一模块数据
-> 保持 loaded/prepared（或给出 data_present 的明确原因）-> 不出现无解释的“安装模块”
```

### 换版本或重新构建

```text
loaded/prepared/data_present -> 更新模块 -> 选择本地构建或网络下载
-> 一个 daemon 任务先准备并验证新候选，再停止旧模块并切换 -> prepared
```

用户也可以单独选择“删除模块”，回到 `absent` 后再手动安装另一个版本。这个动作只删除
DS5Bridge 下载或本地构建出的内核模块、缓存和构建残留，不删除 Decky 插件、daemon、
系统集成或普通设置。

### 普通停止

```text
loaded -> 停止模块 -> prepared -> 再次加载无需重新下载或构建
```

### 插件卸载

```text
Decky Loader 卸载 -> 延迟确认没有替换插件 -> 停止桥接/模块
-> 删除模块数据和固定宿主集成 -> 删除普通受管状态
```

## 8. 回归验收

以下任一项失败都不得发布测试 ZIP：

1. Decky 页面关闭/重开期间，已接受的模拟长任务继续，重开后恢复同一 job ID。
2. 本地构建动作确实产生 daemon 请求；测试不能只手工调用 mocked modal callback。
3. 网络索引返回 `no_exact` 时显示“无匹配包”，任务状态为成功。
4. 开发者模式在 daemon 回包前保持 pending，回包后为开启；断线时明确失败。
5. 旧 revision 在新 revision 之后到达时被丢弃。
6. `data_present` 不得显示成 `absent`，更新用户态不得调用模块删除。
7. Stop 保留候选；Delete 删除候选但保留插件与用户态；Decky 真卸载才完整清理。
8. 完成 DS5Bridge 更新后，即使旧连接仍显示 `connected`/`connecting`，也必须关闭旧
   transport 并建立新连接；新快照的服务版本必须等于已安装版本。提交后立即显示动作
   与已耗时，成功结果不得静默消失，失败必须保留原因并直接重试原动作。
9. `prepared`、`loaded`、`data_present` 点击“更新模块”必须先出现页内来源选择；没有
   选择来源不得调用删除。更新只产生一个 job ID，任务历史必须同时包含清理和获取阶段。
