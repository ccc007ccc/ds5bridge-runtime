# 重构进度笔记（供 compaction 后恢复）

## 环境
- 工作目录: /home/deck/Code/Steam/ds5bridge-runtime
- 分支: refactor/runtime（已从 main 创建）
- git 身份（本仓库局部）: ccc007ccc <68663238+ccc007ccc@users.noreply.github.com>
- 编译/测试: `distrobox enter dev -- bash -lc '...'`（dev 容器有 cargo+gh，gh 已登录 ccc007ccc）
- 基线（v0.1.11 @9386921）: fmt/test/clippy 全绿
- 目标仓库 ccc007ccc/ds5bridge-runtime **尚不存在**（改名留到最后）
- 相邻 kernel 仓库 /home/deck/Code/Steam/ds5bridge-kernel 已有权威合同（bundle.json/*.schema.json/trusted-keys.json），runtime 无需迁移

## 用户决策（已锁定）
1. 里程碑逐步确认：每个里程碑完成+测试通过后向用户汇报
2. 6 个 crate（抽出 ds5bridge-core）
3. GitHub 改名放最后（验收通过后单独确认）

## 完整计划见 docs/MIGRATION_MATRIX.md（已提交）

## 里程碑进度
- [x] M1 迁移矩阵 — 提交 4a4f8e4
- [x] M2 剪枝控制 API — 提交 06d0bc4（删 lifecycle.rs 5060 行，PROTOCOL_VERSION 17→18，
      control 去掉 kernel-manager 依赖，43 测试通过）
- [x] M3 删除 kernel-manager/UI/packaging — 提交 70c4494（删 53520 行，206→92 文件，
      去 workspace deps minisign-verify/object/ureq/url/zstd，全绿）
- [ ] M4 合并 crates（当前 12→6，进行中）
- [ ] M5 contracts/ + conformance/
- [ ] M6 重写 CI + 文档
- [ ] M7 验证/提交/PR

## M3 具体步骤（当前）
1. **先修 ds5-bridge 测试**：crates/ds5-bridge/src/native/gadget.rs 约 1333 行
   `shipped_rule_matches_only_the_internal_card_id` 用了
   `include_str!("../../../../packaging/udev/61-ds5bridge-internal-audio.rules")`。
   删 packaging/ 前必须改：常量 INTERNAL_AUDIO_RULE 已在 gadget.rs（约27-40行）定义，
   把 include_str! 比较删掉，保留对常量的 ATTR{id}=="DS5BridgeInt" / 不含054c / 不含DualSense 断言。
2. `git rm -r crates/ds5-kernel-manager ui/ packaging/ keys/ config/kernel-contract.json config/kernel-contract.schema.json`
   + 12 个 .github/release-notes/*.md
3. workspace Cargo.toml：members 去掉 "crates/ds5-kernel-manager"；去掉 exclude=["ui/desktop/src-tauri"]
4. `.gitignore` 去掉 ui/decky zip 等死行
5. dev 容器 `cargo build/test/clippy/fmt`，regen Cargo.lock
6. 提交

## M3 保留的协议事实（删 packaging 前已在 MIGRATION_MATRIX.md §5 记录，M6 写入文档）
- DS5BridgeInt 音频卡 + ACP_IGNORE/PULSE_IGNORE（已内联 gadget.rs 常量，会话级/run 写入，非产品安装→KEEP）
- WirePlumber usb-ds5bridge HiFi sink、BlueZ LD_PRELOAD hook、UAC 接口矩阵、CRC seeds、内核对象名 → 都在矩阵 §5

## M4 目标 6 crate（依赖已验证单向无环）— 精炼后的最终映射

**重要修正**：message.rs import 了大量 ds5_bridge 域类型（State/AudioTrim/AudioState/
HidPollMode/MIN_*/MAX_*），若移到最底层 protocol 会造成 L0→bridge 逆向依赖。
故 **message.rs 留在 runtime crate**，不进 protocol。

最终 6 crate（目录名与 [lib]/[package] name）：
- **ds5bridge-protocol** ← 合并 ds5-protocol + ds5-usb + ds5-telemetry + ds5-diagnostic
  - 模块: protocol(crc,lib) / usb / telemetry / diagnostic
  - bin: ds5-diag-collector（diagnostic 的）→ 放这里或 runtime，暂留此
  - golden vectors: firmware_vectors.rs、crc、usb descriptor sha256 → tests/
- **ds5bridge-linux-io** ← 合并 ds5-hidraw + ds5-transport + ds5-access + ds5-gadget-hid
  - 模块: hidraw / transport / access / gadget(functionfs)
  - bin: ds5-functionfs-fixture
  - 依赖 ds5bridge-protocol
- **ds5bridge-audio** ← ds5-audio 改名（模块 alsa_backend/codec/engine/gain/ring/uac_state）
  - 依赖 protocol + linux-io（原依赖 transport/protocol/diagnostic/telemetry）
- **ds5bridge-core** ← ds5-bridge 的纯逻辑部分：lib.rs 的 State/probe_state/Error/能力常量
  - 依赖 protocol + linux-io + audio（access/gadget/hidraw/usb 现都在 linux-io/protocol）
  - ⚠️ 难点：ds5-bridge/lib.rs 把纯 State 与 native session 编排混在一起。
    保守做法：core 只放能被纯测的 State/probe_state/常量；session/gadget/supervisor→runtime
- **ds5bridge-runtime** ← ds5-control（bin ds5bridged, server, message, settings）
  + ds5-bridge 的 native/session/gadget/microphone/supervisor + 两个 native bin
  - message.rs 留这里
  - 依赖 core + audio + linux-io + protocol
- **ds5bridge-bluez-hook** ← ds5-uhid-hook 改名（cdylib, [lib] name ds5bridge_bluez_hook）
  - 依赖 protocol

### 保守替代（若 core 抽取过于纠缠）
M4 可先做**5 crate 稳态**：protocol / linux-io / audio / runtime(=core+control+bridge) /
bluez-hook，全绿提交；再单独尝试从 runtime 抽 core，抽不干净就保持 5（仍在 4-7）。

### 执行顺序（每步保持 green 再进下一步）
1. 【低危】ds5-audio → 目录/包名 ds5bridge-audio（先只改名，晚点再改依赖指向）
   —— 但依赖它的 ds5-bridge/Cargo.toml 与 use ds5_audio 要同步。crate rename 会波及
   所有 importer 的 Cargo.toml path+包名 与 .rs 里 use。建议**最后统一改名**，
   先做**物理合并**（合并源码到新目录），再统一改 use 前缀。
2. 实操更稳的顺序：先合并**叶子层 protocol 四合一**，改所有 importer 的
   `ds5_usb::/ds5_telemetry::/ds5_diagnostic::` → `ds5bridge_protocol::`（或加 re-export 过渡）
3. 再合并 linux-io 四合一
4. audio 改名+改依赖
5. bridge 拆 core/runtime + control 并入 runtime
6. uhid-hook→bluez-hook 改名

### 关键约束
- protocol/audio 不得依赖 runtime/linux-io 之上（protocol 纯 L0；audio 可依赖 protocol+linux-io）
- 合并时用 `pub mod` 保留原模块路径，减少 importer 改动；或在新 crate lib.rs re-export
- 每个 crate 的 tests（#[cfg(test)]）与 tests/ 目录随源码走
- cdylib bluez-hook 的 [lib] name 改 ds5bridge_bluez_hook；产物 libds5bridge_bluez_hook.so
  （目标交付名 libds5bridge-bluez-hook.so，可后续在 CI 处理连字符）
- 改名/合并后必须 dev 容器全绿: cargo fmt --check / clippy -D warnings / test --workspace
