# Hash Miner — HASH 代币 GPU 挖矿程序

[HASH](https://hash256.org/) 代币的 PoW 高性能 GPU 挖矿程序。
支持 **Metal**（Apple Silicon）、**OpenCL**（跨平台 GPU）和 **CPU** 回退三种后端。

## 特性

- **Metal 后端** — Apple Silicon 原生 GPU，统一内存架构，零拷贝
- **OpenCL 后端** — 跨平台 GPU 支持（NVIDIA、AMD、Intel）
- **CPU 回退** — 无 GPU 环境下自动切换
- **优化 Keccak-256** — 完全展开置换、直接 ulong 操作、难度预过滤
- **零 RPC 挖矿循环** — challenge/difficulty 后台缓存刷新，GPU 永不等待网络
- **Epoch 看门狗** — 5 秒内检测 epoch 变化，立即刷新 challenge
- **GPU 自检** — 启动时验证 kernel 正确性，失败拒绝启动
- **优雅关闭** — Ctrl-C 安全退出并打印会话统计
- **Gas 可配** — 独立设置 priority fee 和 max fee

## 快速开始

### 环境准备

- Rust 工具链 ([rustup](https://rustup.rs))
- macOS + Xcode Command Line Tools（Metal）或 OpenCL 运行时

```bash
# 安装 Xcode CLI 工具（macOS）
xcode-select --install
```

### 配置

```bash
cp .env.example .env
# 编辑 .env 填入私钥
```

最小 `.env` 配置：

```env
PRIVATE_KEY=0x_your_private_key
CONTRACT_ADDRESS=0xAC7b5d06fa1e77D08aea40d46cB7C5923A87A0cc
```

### 编译运行

```bash
cargo run --release
```

## 环境变量

| 变量 | 默认值 | 说明 |
|----------|---------|-------------|
| `PRIVATE_KEY` | *(必填)* | 矿工钱包私钥 |
| `CONTRACT_ADDRESS` | *(必填)* | HASH 代币合约地址 |
| `ETH_RPC_URL` | `https://eth.llamarpc.com` | 以太坊 RPC 节点 |
| **GPU 调优** | | |
| `WORK_SIZE` | `65536` | GPU 并行线程数（越大吞吐越高） |
| `STRIDE` | `1024` | 每线程每次 dispatch 扫描的 nonce 数 |
| **Gas 设置** | | |
| `AUTO_SUBMIT` | `true` | 找到 nonce 后自动提交交易 |
| `MAX_PRIORITY_FEE_GWEI` | `2.0` | Priority fee（Gwei） |
| `MAX_FEE_GWEI` | `100` | 最高接受的 gas 单价上限（Gwei） |
| `GAS_LIMIT_OVERRIDE` | *(自动)* | 可选，手动指定 gas limit |
| **网络** | | |
| `PROXY_URL` | *(无)* | HTTP/SOCKS5 代理地址 |
| **高级** | | |
| `CACHE_REFRESH_SECS` | `15` | Challenge 缓存刷新间隔（秒） |

## 架构

```
主循环（无 RPC 阻塞）
  ├─ 通过 watch channel 读取缓存的 challenge/difficulty
  ├─ 派发 GPU kernel（典型 6700 万 hash/批次）
  └─ 命中：用最新链上状态重验证 → 提交交易

后台任务
  ├─ 缓存刷新：每 CACHE_REFRESH_SECS 秒刷新 challenge + difficulty
  ├─ Epoch 看门狗：每 5 秒查 block number，变化时立即刷新
  └─ Ctrl-C 处理：设置关闭标志，安全退出
```

## GPU Kernel 优化

Metal 和 OpenCL kernel 相比朴素 Keccak 实现做了多项优化：

- **直接 ulong 状态操作** — 零 uchar 字节打包开销
- **Theta 步完全展开** — 无 C[5]/D[5] 数组索引和取模
- **Rho/Pi 命名临时变量** — 无 B[25] 寄存器数组
- **难度预过滤** — `h0 > d0` 时立即退出，过滤 99.99%+ 的 hash
- **Stride 循环** — 每个 work-item 扫描多个 nonce，减少 dispatch 开销

## 合约参数

| 参数 | 值 |
|-----------|-------|
| 合约地址 | `0xAC7b5d06fa1e77D08aea40d46cB7C5923A87A0cc` |
| 挖矿总量 | 18,900,000 HASH |
| 初始奖励 | 100 HASH / 次 |
| 减半周期 | 每 100,000 次挖矿 |
| 难度调整 | 每 2,016 次挖矿 |
| 每区块挖矿上限 | 10 次 |
| Challenge epoch | 100 区块（约 20 分钟） |

## 常见问题

**Metal shader 编译错误**
→ 确保 macOS ≥ 13.0 且 Xcode Command Line Tools 已安装。

**找不到 OpenCL 设备**
→ Apple Silicon 已废弃 OpenCL，请使用 Metal 后端。

**交易被 revert**
→ 可能原因：区块挖矿达上限（10 次/区块）、epoch 变化导致 nonce 过期、或被其他矿工抢先。尝试提高 `MAX_PRIORITY_FEE_GWEI`。

**本地验证失败（stale nonce）**
→ 正常现象，epoch 变更时自动跳过过期 nonce，无需干预。

## License

MIT
