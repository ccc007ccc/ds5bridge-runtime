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
- [ ] M3 删除 kernel-manager/UI/packaging（进行中）
- [ ] M4 合并 crates 13→6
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

## M4 目标 6 crate（依赖已验证单向无环）
- ds5bridge-protocol ← protocol+usb+telemetry+diagnostic+control/message.rs
- ds5bridge-linux-io ← hidraw+gadget-hid+access+transport
- ds5bridge-audio ← audio 改名
- ds5bridge-core ← bridge 的 State/probe_state/能力模型
- ds5bridge-runtime ← control（bin ds5bridged）+bridge 的 session/gadget/supervisor
- ds5bridge-bluez-hook ← uhid-hook 改名（cdylib）
