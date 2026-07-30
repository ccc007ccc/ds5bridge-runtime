# 内核发布验证公钥

[English](README.md)

本目录只包含公开 Minisign key 和无害的签名测试向量。相同公钥嵌入
`config/kernel-contract.json`，用于验证受保护 `ds5bridge-kernel` 发布
流水线生成的 metadata。

生产私钥和口令绝不能进入本仓库、Decky 包、普通 Linux 包或未受保护的 GitHub
Actions 环境。轮换与泄露处理见内核仓库的
[`docs/RELEASES.zh-CN.md`](https://github.com/ccc007ccc/ds5bridge-kernel/blob/main/docs/RELEASES.zh-CN.md)。
