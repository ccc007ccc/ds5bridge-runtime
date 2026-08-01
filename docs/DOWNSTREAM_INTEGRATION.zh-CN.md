# 下游接入

[English](DOWNSTREAM_INTEGRATION.md)

本仓库提供 runtime 组件，不提供可直接安装的应用。系统生命周期由下游产品负责，
下游可以是 SteamOS Decky 插件、服务包装器或其他监督器。

## 必须的顺序

1. 为目标系统安装并验证精确匹配的内核模块和持久系统策略；先核对正在运行的
   内核，再加载模块。
2. 把 `libds5bridge_bluez_hook.so` 放到下游拥有的稳定路径。
3. 让 BlueZ 进程加载 hook，并设置与 runtime 相同的绝对路径
   `DS5BRIDGE_RUNTIME_DIR`。
4. 使用产品自己的生命周期机制重启/重载 BlueZ。Hook 不能追溯注入已经运行的
   进程。
5. 创建 root 所有的私有 runtime 目录和持久 state 目录，前台启动 runtime：

   ```sh
   ds5bridge-runtime \
     --runtime-dir /run/my-product/ds5bridge \
     --state-dir /var/lib/my-product/ds5bridge \
     --control-uid 1000
   ```

6. UI/CLI 连接 `control.sock`，检查协议版本 18，直接渲染 `status`/`telemetry`，
   不要再维护第二套状态机。

手柄断开后 runtime 会自动重试，除非被显式停止或因所有权安全清理失败进入
`blocked`。监督器应发送 `SIGTERM`，等待干净退出后再卸载模块。

## BlueZ Hook

Hook 是独立的 `cdylib`，不会链接进 runtime。BlueZ 进程环境必须包含：

```text
LD_PRELOAD=/stable/path/libds5bridge_bluez_hook.so
DS5BRIDGE_RUNTIME_DIR=/run/my-product/ds5bridge
```

Hook 只改写 Sony DualSense 的 `UHID_CREATE2` 和相关报告，其他写操作全部
fail-open，并按蓝牙地址创建私有麦克风 datagram。`DS5_HOOK_DEBUG=1` 只用于诊断，
正常发布不要打开。

## 权限与策略

Runtime 因为拥有 ConfigFS、FunctionFS、hidraw ACL claim 和 UDC gate，必须以 root
运行；它不会猜测非 root 客户端。UI 需要访问时显式传入 `--control-uid`，socket
仍保持 `0600`。

下游必须安装内部音频卡的持久策略：

```text
SUBSYSTEM=="sound", KERNEL=="card[0-9]*", ATTR{id}=="DS5BridgeInt", \
  ENV{ACP_IGNORE}="1", ENV{PULSE_IGNORE}="1"
```

还必须提供 WirePlumber 规则：保留需要的主机路由，同时隐藏便利路由的内部 USB
祖先。这些文件属于产品策略，刻意不放在本仓库。

Runtime 只在手柄活动期间创建按地址限定的临时 udev claim，并在有序 teardown
时删除；它不能替代下游持久策略。

## 更新与卸载

下游 UI 更新不需要改变 runtime 数据通路。若 runtime 二进制或 hook 变化，监督器
应当：

1. 停止 runtime，等待 socket 和其所有 ConfigFS 对象消失；
2. 原子替换二进制/hook；
3. 如果 BlueZ 进程镜像变化，重新注入 hook；
4. 启动新 runtime 并检查 `status`。

卸载同样由下游负责：停止 runtime，只删除能证明归属的模块和持久文件，不触碰
其他蓝牙/音频配置。Runtime 没有自卸载命令。

## 平台范围

第一目标是 SteamOS。由于宿主不可变，产品应把工具链、headers 和模块产物放在
自己的管理层；runtime 本身保持发行版无关。其他 Linux 产品可以复用相同合同，
自行提供模块和服务集成。
