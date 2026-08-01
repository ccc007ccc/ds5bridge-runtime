# 文档

[English](README.md)

这里是 DS5Bridge 的权威文档。历史设计和旧的逐模块说明保留在 Git 历史中；
当前行为只应在这组文档中描述，避免出现两份互相冲突的“事实来源”。

| 文档 | 用途 |
| --- | --- |
| [产品契约](SPEC.zh-CN.md) | 必需行为、安全属性和完成标准 |
| [架构](ARCHITECTURE.zh-CN.md) | 仓库、进程、数据、信任和所有权边界 |
| [蓝牙协议](PROTOCOL.zh-CN.md) | 私有报告封装、节奏、CRC 和音频传输 |
| [原生 USB 基线](NATIVE_USB_BASELINE.zh-CN.md) | 实测有线 DualSense 身份与描述符 |
| [安装](INSTALLATION.zh-CN.md) | Decky/普通 Linux 安装、启动、卸载和清理 |
| [SteamOS Decky 界面](UI_DESIGN.zh-CN.md) | 页面职责、操作语义、模块生命周期和进度显示 |
| [开发](DEVELOPMENT.zh-CN.md) | 对 SteamOS 安全的构建、测试和诊断流程 |
| [SteamOS 快速本地构建](STEAMOS_LOCAL_BUILD.zh-CN.md) | 一键构建器、headers、缓存与未来发行版扩展合同 |
| [Stage 7 SteamOS 资格测试](STAGE7_TESTING.zh-CN.md) | 实机测试步骤、预期结果、失败停止条件和日志模板 |
| [模块生命周期重构合同](MODULE_LIFECYCLE.zh-CN.md) | 安装、更新、构建、加载、停止、删除与进度显示的唯一状态机 |
| [发布](RELEASES.zh-CN.md) | 下载名称、校验、构建来源和发布范围 |
| [路线图](ROADMAP.zh-CN.md) | 已验证状态和剩余验收门槛 |

内核模块实现、当前内核本地构建计划、精确目标资格和可选 metadata 签名操作位于
独立的
[`ds5bridge-kernel`](https://github.com/ccc007ccc/ds5bridge-kernel)
仓库。
