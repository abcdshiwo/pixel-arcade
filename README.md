# 像素游戏厅 · Pixel Arcade

**High-Concurrency Self-Hosted & Public Multi-Platform Retro Gaming Arcade Powered by Rust, PostgreSQL 17, Vue 3 & WebRTC**

[![Version](https://img.shields.io/badge/version-v1.0.0-ff375f?style=flat-square)](https://github.com/abcdshiwo/pixel-arcade)
[![Rust](https://img.shields.io/badge/Rust-2024_Edition_(Axum_%2B_Tokio)-dea584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![PostgreSQL](https://img.shields.io/badge/PostgreSQL-17_(MVCC_%2B_pg__trgm)-336791?style=flat-square&logo=postgresql)](https://www.postgresql.org/)
[![Vue 3](https://img.shields.io/badge/Frontend-Vue_3_%2B_Vite_6_%2B_WASM-42b883?style=flat-square&logo=vuedotjs)](https://vuejs.org/)
[![Netplay](https://img.shields.io/badge/Netplay-WebRTC_DataChannel_%2B_Coturn-5856d6?style=flat-square)](https://webrtc.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-007aff?style=flat-square)](./LICENSE)

**像素游戏厅（Pixel Arcade v1.0）** 是一款面向高并发公网开放部署与私有化自托管打造的现代全栈怀旧游戏厅平台，由 **[abcdshiwo](https://github.com/abcdshiwo/pixel-arcade)** 独立维护并以 **MIT License** 开源。

平台采用 **Rust (`axum` + `tokio` + `sqlx`) + 原生 PostgreSQL 17 + Vue 3** 纯正架构，内置 **14 大经典主机/街机平台与 18 款本地化 WebAssembly 核心**，集零拷贝流式对象存储（本地 `Range` 分片 + S3 / Cloudflare R2 `307` 边缘卸载）、5+2 多槽位云存档同步、无锁分片 WebRTC 低延迟联机大厅、客厅手柄二维空间导航与全 Rust 多核并行运维 CLI 于一体，单台轻量云主机即可从容承载高并发浏览、百兆光盘流式分发与多人实时联机。

---

## 核心特性 (Core Highlights)

### 1. 高并发 Rust 后端与原生 PostgreSQL 17 引擎
- **全异步无锁写入架构**：基于 `axum 0.8` + `tokio` + `sqlx` 构建，全面依托 **PostgreSQL 17 MVCC** 实现多用户高并发即时存档（`ON CONFLICT` 原子覆盖）、构建发布与状态变更，彻底告别单写锁瓶颈。
- **毫秒级中英双语模糊检索**：原生启用 PostgreSQL `pg_trgm` GIN 三元组索引，对游戏标题、标准集名与别名实现毫秒级中英双语搜索匹配。
- **`moka` 内存会话缓存 + 5 分钟 Write-Behind 批处理**：高频请求直接命中进程内 `moka` 并发缓存，后台每 5 分钟自动聚合批量刷新 `sessions.last_activity_at`，消除热点会话写放大。
- **工业级认证与防爆破治理**：`spawn_blocking` 独立计算池运行 **Argon2id** 密码哈希；内置客户端 IP 与用户双维度 **令牌桶限流器**（超限自动返回 `429 Too Many Requests` 与 `Retry-After`）；支持事务级精确扣减与回收的 **用户存储配额账本**（管理员自动豁免，支持全局默认配额与单用户精细化配额）。

### 2. 双模零拷贝流式对象存储 (`Local Range` + `S3 / Cloudflare R2`)
- **恒定 `64 KiB` 内存流式去重上传**：大体积 ROM 上传全程以恒定 `64 KiB` 缓冲区边接收、边计算 SHA-256 内容寻址指纹、边校验单文件上限与用户剩余配额；一旦超限立即熔断网络流并清理临时文件，严防内存暴涨与磁盘写满。
- **原生 HTTP `Range (206)` 断点续传与缓存校验**：本地存储模式零拷贝直出分段字节流，完整支持 `200 OK`、`206 Partial Content`、`416 Range Not Satisfiable` 与 `ETag / 304 Not Modified`。
- **零源站带宽 R2 / CDN `307` 边缘卸载**：切换至 `s3` 存储模式并绑定公开 CDN 域名（如 Cloudflare R2）后，百兆级 PS1 `.chd` / `.pbp` / `.iso` 光盘镜像与 WASM 核心请求直接通过 `307 Temporary Redirect` 卸载至全球边缘节点；未绑定公开域名时自动签发 AWS Signature V4 短期预签名直连 URL。

### 3. 14 大平台 · 18 款内置 WASM 核心 & 5+2 多槽位云/本地存档
- **100% 离线自包含模拟器核心**：仓库内置 **18 款经过指纹锁定的 Emscripten WASM 核心**，零外部第三方公共 CDN 依赖，内网、局域网与公网环境均可开箱即玩。
- **656 款经典街机中英双语目录 & CRT 滤镜**：内置 656 条街机标准集名中英双语字典与硬件家族识别，一键开启复古街机显像管 **CRT 扫描线滤镜**。
- **5+2 多槽位混合存档与热键重载**：
  - **5 个手动即时存档槽位**：实时附带游戏画面 PNG 缩略图，支持本地 `.state` 存档文件自由导入与导出。
  - **2 个自动化守护机制**：1 个退出自动保存槽位 + **30 秒增量电池记忆（SRAM）云端静默同步**。
  - **键位实时热重载**：游戏运行中修改键盘或手柄映射立即生效，无需重启模拟器核心。

### 4. 零门槛联机大厅、双端 OG/二维码分享卡片 & 无锁分片 `RoomHub`
- **零门槛双打闭环**：首页内置实时联机大厅横幅（直观展示 `缺 2P · 来一起玩` 空位胶囊与填码直达框）、**`POST /api/rooms/quick-match` 一键快速匹配空位公开房**、**单机运行中一键转开房邀好友**（免填表保留进度原地升级为房主），以及 **`/join/:code` 免填码点链/扫码 0 步骤秒进房**。
- **双端社交分享卡片与原生 SEO**：
  - **服务端动态 OG 海报与 SEO**：Rust 毫秒级注入 `/`, `/rooms`, `/play/:id`, `/join/:code` 的 OpenGraph / Twitter Card Meta 标签，纯 Rust 动态合成带游戏封面与扫码二维码的 **`1200×630` 高清 PNG 预览卡片（`/api/og/*.png`）**，并原生输出 `/robots.txt` 与 `/sitemap.xml`。
  - **站内二维码联机邀请卡**：内置离线二维码与 HTML5 Canvas 高清卡片生成弹窗，支持一键复制「来当 2P 一起玩」开黑口令或保存带码分享图发至微信/QQ 群扫码秒进。
- **分片无锁信令核心**：房间状态托管于 `DashMap` 并发分片哈希表，每个客户端连接配备有界异步背压发送队列，杜绝慢连接拖垮全局广播。
- **完备房间生命周期与席位治理**：
  - 支持 **公开房间**、**私密房间（邀请码直达）** 与 **密码保护房间**。
  - 支持同账号多标签页 / 多终端基于独立 `clientId` 同房共存。
  - 支持 **房主暂离等候室（Host-Away Waiting Room）**、**2P 专席原子交接**（自动入座、主动让座、房主指派）与多人实时 **旁观模式（Spectator Mode）**。
- **低延迟点对点传输与 NAT 穿透**：内置 WebRTC DataChannel 实时 **Ping RTT 延迟指示器** 与快捷短语互动聊天；服务端原生支持 **Coturn HMAC-SHA1 动态短期 TURN 凭证** 自动签发，轻松打通跨运营商与对称型 NAT 网络。

### 5. 本地 1P–4P 同屏多人 & 客厅手柄二维空间导航
- **独占手柄槽位与双人预设**：物理手柄支持 1P–4P 独占槽位绑定与热插拔识别，内置一键 **「1P 键盘 + 2P 手柄」** 同屏双打快捷预设。
- **全局 2D 空间手柄 UI 导航**：基于几何邻近度算法的二维空间焦点引擎，接上蓝牙/有线手柄即可全程免键鼠完成大厅挑游戏、切平台、存取档与联机建房。
- **移动端 H5 电竞级触控**：自适应触屏 **8 向虚拟摇杆**、支持单指滑触多键触发的 **MOBA 动作按键布局** 以及独立 **连发（Turbo）** 开关。

### 6. 全 Rust 多核并行运维 CLI (`pixel-arcade-cli`)
- **多核满载确定性批处理**：基于 `rayon` 工作窃取线程池与硬件 SIMD 加速 `crc32fast` / `sha2`，无需任何外部脚本运行时即可高速完成大规模 ROM 资产包校验、确定性归档入库（`import-batch`）与按批次号原子回滚（`rollback-batch`）。
- **离线 SQLite 归档库一键迁移**：内置 `migrate-legacy` 子命令，一条指令即可将既有 SQLite 归档库、本地资产包与历史存档流式迁入 PostgreSQL 17 与目标对象存储（本地或 S3/R2），并自动完成序列校准与用户配额账本核算。

---

## 支持平台与内置核心矩阵 (Supported Platforms & Cores Matrix)

Pixel Arcade 原生支持 **14 个平台标识** 与 **18 款内置 WASM 核心**（按优先级排列，首项为平台默认核心）：

| 阵营 | 平台 ID | 平台名称 | 默认核心 | 全部内置可选核心 (WASM) | 支持扩展名 | 固件 / 备注 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **街机** | `arcade` | 街机 (Arcade) | `fbneo` | `fbneo`, `mame2003_plus`, `fbalpha2012`, `fbalpha2012_cps1`, `fbalpha2012_cps2` | `.zip` | 内置 656 款双语目录；支持 `data/bios/arcade` |
| **任天堂** | `nes` | Nintendo Entertainment System | `fceumm` | `fceumm`, `nestopia`, `quicknes` | `.nes`, `.unif`, `.unf`, `.zip` | 美/欧版 NES 独立分区展示 |
| **任天堂** | `famicom` | 任天堂红白机 (Famicom) | `fceumm` | `fceumm`, `nestopia`, `quicknes` | `.nes`, `.unif`, `.unf`, `.zip` | 日版 FC 独立分区展示 |
| **任天堂** | `fds` | 任天堂磁碟机 (FDS) | `fceumm` | `fceumm`, `nestopia` | `.fds`, `.zip` | 从 `data/bios/fds` 加载磁碟机 BIOS |
| **任天堂** | `sfc` | Super Famicom (SFC) | `snes9x` | `snes9x` | `.smc`, `.sfc`, `.zip` | 原生 A/B/X/Y/L/R 六键布局 |
| **任天堂** | `snes` | Super Nintendo (SNES) | `snes9x` | `snes9x` | `.smc`, `.sfc`, `.zip` | 美/欧版超任分区展示 |
| **任天堂** | `gb` | Game Boy | `mgba` | `mgba`, `gambatte`, `gearboy`, `tgbdual` | `.gb`, `.zip` | 支持电池记忆 SRAM 自动同步 |
| **任天堂** | `gbc` | Game Boy Color | `mgba` | `mgba`, `gambatte`, `gearboy`, `tgbdual` | `.gb`, `.gbc`, `.cgb`, `.sgb`, `.zip` | 全彩掌机与双打核心兼容 |
| **任天堂** | `gba` | Game Boy Advance | `mgba` | `mgba`, `vba_next` | `.gba`, `.zip` | 高精度 `mgba` 与轻量 `vba_next` 双核心 |
| **世嘉** | `megadrive` | Mega Drive (MD) | `genesis_plus_gx` | `genesis_plus_gx`, `picodrive` | `.md`, `.gen`, `.smd`, `.bin`, `.zip` | 自动映射世嘉原生 A/B/C/X/Y/Z 六键标签 |
| **世嘉** | `genesis` | Sega Genesis | `genesis_plus_gx` | `genesis_plus_gx`, `picodrive` | `.md`, `.gen`, `.smd`, `.bin`, `.zip` | 北美版 Genesis 独立分区展示 |
| **世嘉** | `sms` | Master System (SMS) | `genesis_plus_gx` | `genesis_plus_gx`, `picodrive`, `gearsystem` | `.sms`, `.zip` | 原生 1 / 2 双动作键映射 |
| **世嘉** | `gamegear` | Game Gear (GG) | `genesis_plus_gx` | `genesis_plus_gx`, `gearsystem` | `.gg`, `.zip` | 世嘉彩屏掌机完整兼容 |
| **索尼** | `psx` | PlayStation (PS1) | `pcsx_rearmed` | `pcsx_rearmed` | `.chd`, `.cue`, `.bin`, `.iso`, `.pbp`, `.m3u` | 支持 `data/bios/psx`、`Range` 流与 R2 `307` 卸载 |

---

## 系统架构 (System Architecture)

```text
+---------------------------------------------------------------------------------------------------+
|                           Browser / Mobile H5 / Couch Gamepad Clients                             |
|                                                                                                   |
|  +-----------------------------+   +------------------------------+   +------------------------+  |
|  | Vue 3 + Vite 6 SPA          |   | Nostalgist + 18 Built-in     |   | WebRTC DataChannel     |  |
|  | - Bilingual Trigram Search  |   | Emscripten WASM Cores        |   | - P2P Frame / Input    |  |
|  | - 2D Spatial Gamepad UI Nav |   | - 5 Manual + Auto + 30s SRAM |   | - Live Ping RTT Meter  |  |
|  | - 1P-4P & H5 MOBA Virtual   |   | - CRT Filter & Hot Keymap    |   | - Quick Chat & 2P Seat |  |
|  +--------------+--------------+   +--------------+---------------+   +-----------+------------+  |
+-----------------|---------------------------------|-------------------------------|---------------+
                  | HTTPS REST / Cookie             | HTTP Range (206) / 307        | WSS Signaling
                  |                                 | ETag (304)                    | + Coturn TURN
                  v                                 v                               v
+---------------------------------------------------------------------------------------------------+
|                        Pixel Arcade Rust Gateway (Axum 0.8 + Tokio Runtime)                       |
|                                                                                                   |
|  +--------------------------+  +---------------------------+  +--------------------------------+  |
|  | Auth & Traffic Guard     |  | Asset & Save Engine       |  | Sharded RoomHub (pa-netplay)   |  |
|  | - Argon2id Password Pool |  | - 64 KiB Streaming SHA256 |  | - Lock-Free DashMap Shards     |  |
|  | - Moka SessionCache      |  | - Content-Addressed Dedup |  | - Bounded Async WS Channels    |  |
|  |   (5m Write-Behind Sync) |  | - Per-User Quota Enforcer |  | - Multi-Tab clientId & 2P Seat |  |
|  | - Token-Bucket Limiter   |  | - Canonical Fingerprints  |  | - Coturn HMAC-SHA1 Credentials |  |
|  +------------+-------------+  +-------------+-------------+  +--------------------------------+  |
+---------------|------------------------------|----------------------------------------------------+
                | sqlx Async Pool              | BlobStore Trait
                v                              v
+-----------------------------------+   +-----------------------------------------------------------+
|         PostgreSQL 17             |   |         Dual-Mode Zero-Copy Object Storage                |
| - MVCC Lock-Free Concurrent Write |   | - [local] LocalFs Range (206) Zero-Copy File Stream       |
| - pg_trgm GIN Bilingual Search    |   | - [s3]    S3 / Cloudflare R2 SigV4 & CDN 307 Offloading   |
| - ON CONFLICT Atomic Cloud Saves  |   +-----------------------------^-----------------------------+
| - Transactional User Quota Ledger |                                 |
+-----------------^-----------------+                                 |
                  |                                                   |
                  +-------------------------+-------------------------+
                                            |
                     +----------------------+----------------------+
                     |       pixel-arcade-cli (pa-cli)             |
                     | - rayon Multi-Core + SIMD crc32fast / sha2  |
                     | - import-batch / rollback-batch             |
                     | - migrate-legacy (SQLite -> PG17 + Storage) |
                     +---------------------------------------------+
```

### Cargo 工作区与目录拓扑

```text
pixel-arcade/
├── Cargo.toml                  # Rust 2024 Workspace 根配置
├── migrations/                 # PostgreSQL 17 规范化表结构与 pg_trgm GIN 索引迁移
├── crates/
│   ├── pa-core/                # 领域模型、14 平台×18 核心注册表、规范化指纹、配额策略、Coturn HMAC
│   ├── pa-netplay/             # DashMap 无锁分片 RoomHub、2P 专席原子状态机与有界信令通道
│   ├── pa-storage/             # PostgreSQL 17 仓储层、Local/S3 双模流式 BlobStore、内置核心并行自举
│   ├── pa-server/              # pixel-arcade 主网关（Axum HTTP + WebSocket、Moka 会话缓存、令牌桶限流）
│   └── pa-cli/                 # pixel-arcade-cli 多核并行批量导入/回滚与 SQLite 归档迁移工具
├── web/                        # Vue 3 + Vite 6 前端工程（Nostalgist 桥接、空间手柄导航、WebRTC 联机面板）
├── data/
│   ├── cores/                  # 内置 18 款 WASM 模拟器核心 (.js + .wasm)
│   └── bios/                   # 模拟器基础固件挂载目录 (arcade / fds / psx)
└── deploy/                     # 生产级 Nginx 无缓冲流式反代、Coturn TURN、systemd 与健康检查模板
```

---

## 快速开始 (Quick Start)

### 方式一：Docker Compose 一键部署（推荐生产与自托管使用）

内置多阶段 `Dockerfile` 与 `docker-compose.yml`（编排 `postgres:17-alpine` 与最小权限非 root `pixel-arcade` 运行时镜像），首次启动自动完成数据库迁移、内置 18 款 WASM 核心指纹入库与初始管理员自举：

```bash
# 1. 克隆仓库并进入项目目录
git clone https://github.com/abcdshiwo/pixel-arcade.git
cd pixel-arcade

# 2. 复制环境变量模板（生产环境请务必修改 POSTGRES_PASSWORD、ADMIN_PASSWORD 等敏感项）
cp .env.example .env

# 3. 构建并后台启动 PostgreSQL 17 与 Pixel Arcade 服务
docker compose up -d --build

# 4. 验证健康探针（返回 {"ok":true} 即表示就绪）
curl -fsS http://127.0.0.1:3000/api/health
```

启动完成后浏览器访问 `http://localhost:3000`，默认初始管理员账号为 `admin` / `admin123`（可通过 `.env` 自定义，首次登录后建议立即修改密码）。

### 方式二：从源码编译运行 (From Source)

#### 环境前置要求
- **Rust**：`1.85+`（支持 Rust 2024 Edition）
- **PostgreSQL**：`17+`（当前数据库用户需具备启用 `pg_trgm` 扩展权限，迁移脚本会自动执行 `CREATE EXTENSION IF NOT EXISTS pg_trgm`）
- **前端构建工具**：`Node.js 20+` 与 `npm`（仅用于打包 `web/` 前端静态资源）

```bash
# 1. 构建前端生产静态包（输出至 web/dist）
cd web
npm ci
npm run build
cd ..

# 2. 准备本地环境变量配置
cp .env.example .env
# 将 .env 中的 DATABASE_URL 指向本地 PostgreSQL 17 实例，并调整本地存储目录：
# DATABASE_URL=postgres://pixel:pixel@127.0.0.1:5432/pixel_arcade
# LIBRARY_ASSET_ROOT=data/library-assets
# SAVES_DIR=data/saves

# 3. 编译并启动高性能 Release 服务端网关
cargo run --release --bin pixel-arcade
```

> **前端热更新联调提示**：本地开发 UI 时，可在保持后端 `pixel-arcade` 运行在 `3000` 端口的同时，另开终端执行 `cd web && npm run dev` 启动 Vite 开发服务器。

---

## 环境变量完整参考 (Environment Variables Reference)

Pixel Arcade 通过环境变量或工作目录下的 `.env` 文件加载配置。核心配置项完整列表如下：

| 变量名 | 默认值 / 示例 | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `HOST` | `0.0.0.0` | 否 | HTTP / WebSocket 网关监听网卡地址 |
| `PORT` | `3000` | 否 | HTTP / WebSocket 网关监听端口 |
| `DATABASE_URL` | `postgres://postgres@127.0.0.1:5432/pixel_arcade` | **是** | PostgreSQL 17 数据库连接串（Docker Compose 模板默认 `postgres://pixel:pixel@postgres:5432/pixel_arcade`；`pixel-arcade-cli` 必填） |
| `DB_MAX_CONNECTIONS` | `32` | 否 | PostgreSQL 异步连接池最大连接数（必须 `> 0`） |
| `STORAGE_BACKEND` | `local` | 否 | 对象存储驱动模式：`local`（本地零拷贝 `Range` 流）或 `s3`（S3 兼容存储 / Cloudflare R2） |
| `LIBRARY_ASSET_ROOT` | `data/library-assets`（容器 `/data/library-assets`） | 否 | `STORAGE_BACKEND=local` 时 ROM、核心、固件与封面的内容寻址根目录 |
| `SAVES_DIR` | `data/saves`（容器 `/data/saves`） | 否 | `STORAGE_BACKEND=local` 时即时存档（`.state`）、缩略图与 SRAM 的存储目录 |
| `S3_ENDPOINT` | `https://s3.example.com` | 条件 | `STORAGE_BACKEND=s3` 时必填：S3 / Cloudflare R2 API 端点 URL |
| `S3_REGION` | `auto` | 条件 | `STORAGE_BACKEND=s3` 时使用的区域标识（Cloudflare R2 填 `auto` 即可） |
| `S3_BUCKET` | `pixel-arcade-assets` | 条件 | `STORAGE_BACKEND=s3` 时必填：目标对象存储桶名称 |
| `S3_ACCESS_KEY` | *(空)* | 条件 | `STORAGE_BACKEND=s3` 时必填：S3 访问密钥 ID（Access Key ID） |
| `S3_SECRET_KEY` | *(空)* | 条件 | `STORAGE_BACKEND=s3` 时必填：S3 私有访问密钥（Secret Access Key） |
| `S3_PUBLIC_BASE_URL` | `https://cdn.example.com` | 否 | S3 公开桶 / CDN 自定义域名；配置后下载请求通过 `307` 直连边缘节点实现零源站带宽卸载，留空则自动签发 AWS SigV4 短期预签名链接 |
| `S3_PRESIGN_TTL_SECONDS` | `3600` | 否 | S3 AWS SigV4 预签名下载链接有效期（秒） |
| `S3_FORCE_PATH_STYLE` | `true` | 否 | 是否启用 S3 Path-Style 路径寻址（`true` 兼容 R2 / MinIO；`false` 切换虚拟主机风格） |
| `ADMIN_USERNAME` | `admin` | 否 | 系统首次启动时幂等自举的初始管理员用户名 |
| `ADMIN_PASSWORD` | `admin123` | 否 | 初始管理员密码（**公网生产部署前请务必替换为高强度密码**） |
| `REGISTRATION_ENABLED` | `1` | 否 | 是否开放公众自助注册：`1`（或 `true`）开启，`0`（或 `false`）关闭 |
| `DEFAULT_USER_QUOTA_BYTES` | `0`（生产模板 `1073741824`） | 否 | 普通注册用户默认累计存储配额上限（二进制默认 `0` 表示不限制；`.env.example` / Compose 预设 `1 GiB`，管理员始终豁免配额） |
| `MAX_UPLOAD_BYTES` | `536870912` | 否 | 单次流式上传文件最大字节数（默认 `512 MiB`，支持大型 PS1 `.chd` / `.pbp` 镜像） |
| `MAX_STATE_BYTES` | `16777216` | 否 | 单个即时存档状态或电池记忆文件最大字节数（默认 `16 MiB`） |
| `RATE_LIMIT_AUTH_PER_MIN` | `30` | 否 | 每分钟每客户端 IP 允许的敏感认证写请求上限（登录、注册、改密、房间密码校验） |
| `RATE_LIMIT_UPLOAD_PER_MIN` | `60` | 否 | 每分钟每用户允许的上传写请求上限 |
| `COOKIE_SECURE` | `auto` | 否 | 会话 Cookie `Secure` 策略：`auto`（自动识别 `X-Forwarded-Proto: https`）、`true`（强制仅 HTTPS）、`false`（允许本地 HTTP） |
| `TRUST_PROXY_HEADERS` | `true` | 否 | 是否信任反向代理透传的 `X-Forwarded-For` / `X-Forwarded-Proto` / `X-Real-IP` 请求头 |
| `TURN_URLS` | `turn:arcade.example.com:3478?transport=udp,turn:arcade.example.com:3478?transport=tcp` | 否 | WebRTC TURN/TURNS 服务器地址列表（仅接受 `turn:` / `turns:`，英文逗号分隔；须与 `TURN_SHARED_SECRET` 同时配置或同时留空） |
| `TURN_SHARED_SECRET` | *(空)* | 否 | 与 Coturn `static-auth-secret` 一致的 HMAC-SHA1 共享密钥；与 `TURN_URLS` 同时留空时仅使用前端内置公共 STUN |
| `TURN_CREDENTIAL_TTL_SECONDS` | `3600` | 否 | 动态签发的 WebRTC TURN 临时凭证有效期（秒，有效范围 `300..86400`） |

> **补充运行时目录与辅助变量**：`WEB_DIST_DIR`（默认 `web/dist`，容器内 `/app/web/dist`）、`CORES_DIR`（默认 `data/cores`，容器内 `/app/data/cores`）、`BIOS_DIR`（默认 `data/bios`，容器内 `/app/data/bios`）、`ARCADE_EXPERIMENTAL_UNVERIFIED`（设为 `1` 时允许实验性运行未验收批次构建，默认关闭）及 `RUST_LOG`（日志过滤器，默认 `info,pa_server=info,pa_storage=info`），详见 [`.env.example`](./.env.example)。

---

## `pixel-arcade-cli` 多核运维工具使用指南

`pixel-arcade-cli` 与主服务共享同一套 `DATABASE_URL`（或 `--database-url` 参数）及 `STORAGE_BACKEND`（支持直写本地内容寻址存储或直接上传至 S3 / Cloudflare R2）。Docker 镜像已将其内置于 `/app/pixel-arcade-cli`（位于 `PATH` 中）。

### 1. 多核预处理、只读校验与确定性批量导入 (`prepare-batch` / `verify-batch` / `import-batch`)

利用 `rayon` 多核并行线程池与 SIMD `crc32fast` / `sha2` 对原始街机包目录进行零 Python/Pillow 依赖的确定性重打包与 WebP 封面转码（`prepare-batch`）、完整性校验（`verify-batch`）以及去重入库（`import-batch`，支持 `--publish` 立即公开及 `--dry-run` 事务演练）：

```bash
# 0) 多核并行预处理原始街机源目录，生成确定性 manifest.json、ZIP 归档与无损 WebP 封面
pixel-arcade-cli prepare-batch \
  --source-root /data/raw-arcade \
  --cold-source /data/raw-arcade.7z \
  --contracts-dir ./contracts/arcade-import \
  --output-dir /data/import/batch-01

# 1) 只读校验批次目录（可选通过 --contracts-dir 校验冻结 SHA256SUMS.txt 账本）
docker compose exec pixel-arcade pixel-arcade-cli verify-batch \
  --batch-dir /data/import/batch-01

# 2) Docker Compose 环境执行批量导入（指定归属管理员用户 ID，并立即公开）
docker compose exec pixel-arcade pixel-arcade-cli import-batch \
  --batch-dir /data/import/batch-01 \
  --owner-user-id 1 \
  --publish

# 宿主机源码编译环境执行
cargo run --release --bin pixel-arcade-cli -- import-batch \
  --batch-dir ./data/import/batch-01 \
  --owner-user-id 1 \
  --publish
```

### 2. 按批次号原子回滚导入资产 (`rollback-batch`)

当某批导入游戏需要撤回或重制清单时，可按批次号一键安全回滚关联构建与孤立资产记录（支持 `--dry-run` 预演）：

```bash
# Docker Compose 环境执行
docker compose exec pixel-arcade pixel-arcade-cli rollback-batch \
  --batch-id batch-01

# 宿主机源码编译环境执行
cargo run --release --bin pixel-arcade-cli -- rollback-batch \
  --batch-id batch-01
```

### 3. 离线 SQLite 归档库一键无损迁移 (`migrate-legacy`)

将既有 SQLite 数据库文件连同本地资产目录、用户即时存档与 SRAM 数据按外键拓扑顺序流式迁入 **PostgreSQL 17** 与当前配置的对象存储后端（`local` 或 `s3`，支持 `--dry-run` 预演），自动重置全部自增序列并精确重算每位用户的 `used_bytes` 配额账本：

```bash
# Docker Compose 环境执行（假设归档目录已挂载至容器 /data/archive）
docker compose exec pixel-arcade pixel-arcade-cli migrate-legacy \
  --sqlite /data/archive/app.db \
  --assets /data/archive/library-assets \
  --saves /data/archive/saves

# 宿主机源码编译环境执行
cargo run --release --bin pixel-arcade-cli -- migrate-legacy \
  --sqlite ./archive/app.db \
  --assets ./archive/library-assets \
  --saves ./archive/saves
```

---

## 生产网关、NAT 穿透与水平扩展

[`deploy/`](./deploy/README.md) 目录提供了面向公网高可用上线的全套配置模板：

- **Nginx 流式无缓冲反向代理**（[`deploy/nginx/pixel-arcade.conf`](./deploy/nginx/pixel-arcade.conf)）：内置 HTTP/2、`proxy_request_buffering off;`（保障 500MB+ PS1 镜像零磁盘缓冲直传 Rust 网关）、`Range` 头透传、WebSocket `/api/rooms/` 长连接升级，以及面向多实例横向扩容的 **Ketama 一致性哈希房间分片路由（`hash $uri consistent;`）**。
- **Coturn 动态凭证中继配置**（[`deploy/coturn/turnserver.conf`](./deploy/coturn/turnserver.conf)）：配合 `TURN_SHARED_SECRET` 开启动态 `use-auth-secret` 鉴权，免维护静态 TURN 账号列表。
- **Linux 裸机最小权限服务与探活脚本**：[`deploy/systemd/pixel-arcade.service`](./deploy/systemd/pixel-arcade.service) 与 [`deploy/healthcheck.sh`](./deploy/healthcheck.sh)。

---

## 测试与验证 (Testing)

```bash
# 1. 运行全套 Rust 工作区单元测试与 PostgreSQL 17 / S3 / WebSocket 集成测试
cargo test --workspace

# 2. 运行前端单元测试与 Vitest 组件测试套件
cd web && npm test
```

---

## 开源协议与版权免责声明 (License & Copyright Disclaimer)

### 开源许可证
本项目源代码基于 **[MIT License](./LICENSE)** 开源发布：

- **Copyright (c) 2026 [abcdshiwo](https://github.com/abcdshiwo/pixel-arcade)**

仓库内置的 WebAssembly 模拟器核心均编译自各自上游开源模拟器项目（遵循对应 Libretro 核心及上游开源许可证条款）。

### ROM 与固件版权免责声明
1. **零商业受保护内容分发**：**像素游戏厅（Pixel Arcade）** 仅提供多平台怀旧模拟器前端界面、云端存档管理、WebRTC 点对点联机信令与自托管资产管理技术软件。**本代码仓库不包含、不内置、亦不提供任何受版权保护的商业游戏 ROM 镜像或专有主机 BIOS 固件下载**。
2. **合法合规使用义务**：部署者与最终用户在使用本平台上传、存储或运行任何游戏文件与系统固件前，须自行确保仅使用 **本人合法持有的正版实体卡带 / 光盘个人备份**，或已明确获得授权的 **开源 / 自制（Homebrew）公有领域作品**。
3. **免责条款**：严禁利用本软件从事任何侵犯第三方知识产权或商业盗版分发行为；因用户违规上传、传播受版权保护内容所引发的一切法律责任均由行为人自行承担，与本项目作者及贡献者无关。
