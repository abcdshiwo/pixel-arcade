# 像素游戏厅 · Pixel Arcade

**Self-Hosted Retro Gaming Arcade Powered by Rust, PostgreSQL 17, Vue 3 & WebRTC**

[![Version](https://img.shields.io/badge/version-v1.0.0-ff375f?style=flat-square)](https://github.com/abcdshiwo/pixel-arcade)
[![Rust](https://img.shields.io/badge/Rust-2024_Edition_(Axum_%2B_Tokio)-dea584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![PostgreSQL](https://img.shields.io/badge/PostgreSQL-17_(MVCC_%2B_pg__trgm)-336791?style=flat-square&logo=postgresql)](https://www.postgresql.org/)
[![Vue 3](https://img.shields.io/badge/Frontend-Vue_3_%2B_Vite_6_%2B_WASM-42b883?style=flat-square&logo=vuedotjs)](https://vuejs.org/)
[![Netplay](https://img.shields.io/badge/Netplay-WebRTC_DataChannel_%2B_Coturn-5856d6?style=flat-square)](https://webrtc.org/)
[![Own Code: MIT](https://img.shields.io/badge/Own_Code-MIT-007aff?style=flat-square)](./LICENSE)
[![Cores: Mixed / 8 Non-Commercial](https://img.shields.io/badge/18_WASM_Cores-8_Non--Commercial-d97706?style=flat-square)](./THIRD_PARTY_NOTICES.md)

> **许可重要提示**：根目录 [`LICENSE`](./LICENSE)（**MIT License**）**仅覆盖像素游戏厅本项目自有代码**。仓库 `data/cores/` 内置的 **18 款第三方 WebAssembly 模拟器核心**各自遵循上游开源/非商业协议，其中 **8 款明确禁止商用**（`fbneo`、`fbalpha2012`、`fbalpha2012_cps1`、`fbalpha2012_cps2` **同时禁止募捐**），**9 款为 GPL-2.0/GPL-3.0**，**1 款为 MPL-2.0**。完整清单、限制与官方原文见 [`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md) 与 [`THIRD_PARTY_LICENSES/`](./THIRD_PARTY_LICENSES/)。

**像素游戏厅（Pixel Arcade v1.0）** 是一款面向自托管与小规模联机打造的怀旧游戏厅平台，采用 **Rust (`axum` + `tokio` + `sqlx`) + PostgreSQL 17 + Vue 3** 架构，内置 **14 个平台与 18 款本地化 WebAssembly 模拟器核心**，支持流式去重上传、本地 `Range` / S3 (R2) 双模对象存储、乐观并发云存档、WebRTC 点对点联机大厅、客厅手柄二维导航与多核并行运维 CLI。

---

## 核心特性

### 1. Rust 后端与 PostgreSQL 17
- **异步事务并发写入**：基于 `axum 0.8` + `tokio` + `sqlx` 与 PostgreSQL 17 MVCC，已移除全局写入互斥锁，改用行锁与按资产 SHA-256 的事务级咨询锁（`pg_advisory_xact_lock`）。
- **分页与中英双语检索**：公开库、我的游戏、回收站、收藏、后台游戏/用户/房间接口均支持分页（`limit` 上限 100）；后端内嵌 656 条街机中英文目录并结合 `pg_trgm` 索引与字面通配符转义（`%`、`_`、`\`）。
- **安全会话与限流防护**：
  - 数据库仅存储会话令牌的 **SHA-256** 摘要；Argon2id 哈希运行在有并发上限的 `spawn_blocking` 池。
  - **令牌桶限流**（可按需设 `0` 关闭）：认证/房间密码校验（`RATE_LIMIT_AUTH_PER_MIN`，按 IP）、游戏上传（`RATE_LIMIT_UPLOAD_PER_MIN`）、存档写入（`RATE_LIMIT_SAVE_PER_MIN`）、核心与 BIOS 下载（`RATE_LIMIT_DOWNLOAD_PER_MIN`，按 IP）。限流桶设有容量上限防止内存膨胀。
  - **代理头与来源校验**：二进制默认 `TRUST_PROXY_HEADERS=false`；开启后按 `X-Forwarded-For` 从右往左第 `TRUSTED_PROXY_HOPS` 个合法 IP 提取客户端地址。写请求与 WebSocket 升级均校验 `Origin` 头（须匹配 `Host`、`PUBLIC_ORIGIN` 或 `ALLOWED_ORIGINS`）。
  - **健康与就绪探针**：`/api/health` 检查进程存活；`/api/ready` 执行带 2 秒超时的数据库连接检查，失败返回 `503`。
  - **优雅停机与统一 GC**：监听 `SIGINT`/`SIGTERM` 排空请求并刷盘脏会话；所有 CAS 资产文件删除统一走 `pa_storage::gc`（后台每小时运行一次，亦提供 `pixel-arcade-cli gc`）。
  - **压缩与缓存**：内置 gzip/brotli 压缩（支持 WASM 与 JSON，跳过 `Range`/`206` 与图片），`/assets/*` 下发长期强缓存，`index.html` 下发 `no-cache` 与 `ETag`，缺失静态资源直接返回 `404`。

### 2. 双模对象存储（`local` + `s3` / Cloudflare R2）
- **恒定 `64 KiB` 流式去重上传**：边接收边计算 SHA-256 并校验扩展名、ZIP 结构/解压比、单文件上限与用户剩余配额；重名支持 `onConflict=ask|overwrite|rename`（`ask` 返回 `409 rom_exists`）。
- **安全下载隔离**：ROM 下载强制 `application/octet-stream`、`X-Content-Type-Options: nosniff` 与 RFC 5987 `Content-Disposition: attachment`；即使配置 `S3_PUBLIC_BASE_URL`，**ROM 文件始终签发 SigV4 短期预签名链接**，仅核心、BIOS 与公开封面允许 `307` 重定向至公开 CDN。
- **本地 `Range (206)` 与条件缓存**：支持 `200`、`206`、`416` 与 `ETag / 304`。

### 3. 14 大平台 · 18 款内置模拟器核心 & 云/本地存档
- **18 款离线 WASM 模拟器核心**：无外部 CDN 依赖；完整许可证与非商用限制见 [`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md)。
- **乐观并发云存档**：`save_states` 支持 `revision` 与墓碑 `deletedAt` 防多端静默覆盖，每次写入使用不可变对象键（先写新文件 → 提交事务 → 再删旧文件），并支持存档 + 缩略图 multipart 原子上传及独立存档配额上限（`MAX_USER_SAVE_QUOTA_BYTES`，默认 512 MiB）。
- **移动端与手柄体验**：支持 1P–4P 独占手柄槽位、2D 空间焦点导航、自适应触控虚拟手柄与连发开关。

### 4. 单实例联机大厅、票据鉴权与动态 OG 分享图
- **票据鉴权**：`POST /api/rooms/{code}/join` 验证密码并签发 12 小时 HMAC 票据；WebSocket 地址为 `/api/rooms/{code}/ws?clientId=...&ticket=...`，不再通过 URL 传递密码。
- **连接与消息防护**：每条 WS 消息上限 `64 KiB`、发送速率限制、每房间最多 8 人、每 IP 最多 20 条连接、20 秒 Ping / 45 秒超时断开；信令按房主/客人角色校验方向并使用字段白名单；房主离线超过 10 分钟自动关房，服务启动时清理数据库中遗留的开放房间。
- **隐私与分享卡**：私密或密码房的分享图与 HTML 预览仅显示「好友邀你一起玩」，绝不泄露标题、封面与房主。动态 1200×630 与 600×600 OG 海报支持简中/繁中/日文/韩文/符号与矢量 emoji（容器已预装 Noto CJK / Noto Core / Symbola 字体）。
- **Coturn TURN 支持**：动态 HMAC-SHA1 短期凭证（TTL `300..=7200` 秒，默认 3600），游客仅在持有效票据且未超限（10 次/分）时签发。
- **单实例边界**：`RoomHub`、HMAC 票据密钥、内存缓存与限流器均为 **单进程状态**，当前不支持多实例负载均衡部署。

---

## 支持平台与内置核心矩阵

| 阵营 | 平台 ID | 平台名称 | 默认核心 | 全部内置可选核心 (WASM) | 支持扩展名 | 备注 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **街机** | `arcade` | 街机 (Arcade) | `fbneo` | `fbneo`, `mame2003_plus`, `fbalpha2012`, `fbalpha2012_cps1`, `fbalpha2012_cps2` | `.zip` | 内置 656 款双语目录；以上 5 核心均禁止商用 |
| **任天堂** | `nes` | NES | `fceumm` | `fceumm`, `nestopia`, `quicknes` | `.nes`, `.unif`, `.unf`, `.zip` | 美/欧版分区 |
| **任天堂** | `famicom` | 红白机 (FC) | `fceumm` | `fceumm`, `nestopia`, `quicknes` | `.nes`, `.unif`, `.unf`, `.zip` | 日版分区 |
| **任天堂** | `fds` | 磁碟机 (FDS) | `fceumm` | `fceumm`, `nestopia` | `.fds`, `.zip` | 运行时挂载 `data/bios/fds` |
| **任天堂** | `sfc` / `snes` | SFC / SNES | `snes9x` | `snes9x` | `.smc`, `.sfc`, `.zip` | `snes9x` 仅限个人非商用 |
| **任天堂** | `gb` / `gbc` | GB / GBC | `mgba` | `mgba`, `gambatte`, `gearboy`, `tgbdual` | `.gb`, `.gbc`, `.cgb`, `.sgb`, `.zip` | 支持电池记忆存档同步 |
| **任天堂** | `gba` | GBA | `mgba` | `mgba`, `vba_next` | `.gba`, `.zip` | 双核心可选 |
| **世嘉** | `megadrive` / `genesis` | MD / Genesis | `genesis_plus_gx` | `genesis_plus_gx`, `picodrive` | `.md`, `.gen`, `.smd`, `.bin`, `.zip` | 以上 2 核心均禁止商用 |
| **世嘉** | `sms` | Master System | `genesis_plus_gx` | `genesis_plus_gx`, `picodrive`, `gearsystem` | `.sms`, `.zip` | — |
| **世嘉** | `gamegear` | Game Gear | `genesis_plus_gx` | `genesis_plus_gx`, `gearsystem` | `.gg`, `.zip` | — |
| **索尼** | `psx` | PlayStation (PS1) | `pcsx_rearmed` | `pcsx_rearmed` | `.chd`, `.cue`, `.bin`, `.iso`, `.pbp`, `.m3u` | 运行时挂载 `data/bios/psx` |

---

## 目录结构

```text
pixel-arcade/
├── Cargo.toml                  # Rust 2024 Workspace 根配置
├── migrations/                 # PostgreSQL 17 编号迁移脚本（0001 起，向前兼容）
├── crates/
│   ├── pa-core/                # 领域模型、14 平台×18 核心注册表、街机双语目录、TURN HMAC
│   ├── pa-netplay/             # 单进程分片 RoomHub、票据签发、信令方向校验与限流
│   ├── pa-storage/             # PostgreSQL 17 仓储层、Local/S3 BlobStore、CAS GC、核心自举
│   ├── pa-server/              # pixel-arcade 主网关（Axum、安全头/Origin/压缩、OG 渲染）
│   └── pa-cli/                 # pixel-arcade-cli（批导入/回滚/迁移/gc）
├── web/                        # Vue 3 + Vite 6 前端工程
├── contracts/                  # 哈希锁定的街机导入契约与核心溯源清单
├── data/
│   ├── cores/                  # 内置 18 款第三方 WASM 模拟器核心（许可证见下方声明）
│   └── bios/                   # 运行时只读挂载目录（不进 Git，不打入 Docker 镜像）
├── deploy/                     # Nginx、Coturn、systemd、healthcheck.sh 与运维手册
├── THIRD_PARTY_NOTICES.md      # 18 款核心署名、来源、提交号与商用限制清单
└── THIRD_PARTY_LICENSES/       # 18 份官方许可证原文
```

---

## 快速开始

### 方式一：Docker Compose 部署（推荐，配合 Nginx HTTPS 反代）

```bash
# 1. 克隆仓库并进入目录
git clone https://github.com/abcdshiwo/pixel-arcade.git
cd pixel-arcade

# 2. 复制配置模板并编辑必填项
cp .env.example .env
# 必填修改：
#   POSTGRES_PASSWORD=<强密码，避免 @ : / ? # % 等 URL 保留字符>
#   ADMIN_PASSWORD=<首次建库管理员强密码，>=10 位且非弱口令>
#   PUBLIC_ORIGIN=https://arcade.example.com  （本地直连测试填 http://127.0.0.1:3000 且 TRUST_PROXY_HEADERS=false）
vim .env

# 3. 构建并后台启动（默认仅绑定宿主机 127.0.0.1:3000）
docker compose up -d --build

# 4. 检查数据库与服务就绪状态（返回 HTTP 200 且 {"ok":true,"database":"ok"}）
sh ./deploy/healthcheck.sh
```

> **重要**：不提供默认弱口令 `admin123`。首次建库若 `ADMIN_PASSWORD` 为空、少于 10 位、全同字符或为常见弱口令，服务会直接拒绝启动并给出中文提示。管理员创建成功后，修改 `.env` 中的 `ADMIN_PASSWORD` 不会覆盖数据库密码。

配置 Nginx 反代、Coturn、备份恢复、升级回滚与日志轮转的完整可照做步骤见 [`deploy/README.md`](./deploy/README.md)。

### 方式二：从源码编译运行

前置要求：**Rust 1.85+**（2024 Edition）、**PostgreSQL 17+**（需启用 `pg_trgm` 扩展权限）、**Node.js 20+**（用于构建前端）。

```bash
# 1. 构建前端静态资源（输出至 web/dist）
cd web && npm ci && npm run build && cd ..

# 2. 准备环境变量（裸机直连无反代时保持 TRUST_PROXY_HEADERS=false）
export DATABASE_URL="postgres://pixel:<强密码>@127.0.0.1:5432/pixel_arcade"
export LIBRARY_ASSET_ROOT="data/library-assets"
export SAVES_DIR="data/saves"
export ADMIN_USERNAME="admin"
export ADMIN_PASSWORD="<10位以上强密码>"
export PUBLIC_ORIGIN="http://127.0.0.1:3000"
export TRUST_PROXY_HEADERS="false"

# 3. 编译并启动
cargo run --release --bin pixel-arcade
```

---

## 环境变量完整参考

所有布尔/数字/Origin 环境变量均采用**严格校验**，填写非法值会在启动时直接报错退出，不再静默回退。

| 变量名 | 默认值（二进制 / Compose） | 必填 | 说明 |
| :--- | :--- | :---: | :--- |
| `HOST` | `0.0.0.0` | 否 | 监听网卡地址（Compose 宿主机映射固定为 `127.0.0.1:${HTTP_BIND_PORT:-3000}`） |
| `PORT` | `3000` | 否 | 监听端口 |
| `HTTP_BIND_PORT` | `3000`（仅 Compose） | 否 | 宿主机 `127.0.0.1` 映射端口 |
| `RUST_LOG` | `info,pa_server=info,pa_storage=info` | 否 | 日志过滤表达式（非 TTY 自动关闭 ANSI 颜色） |
| `REQUEST_TIMEOUT_SECS` | `30` | 否 | 常规 API 请求超时秒数（WebSocket / 上传 / 存档豁免） |
| `POSTGRES_USER` / `POSTGRES_PASSWORD` / `POSTGRES_DB` | `pixel` / **无默认** / `pixel_arcade`（Compose） | Compose 必填 | 数据库账号/密码/库名单一来源；Compose 自动拼装 `DATABASE_URL` |
| `DATABASE_URL` | `postgres://postgres@127.0.0.1:5432/pixel_arcade` | **是**（CLI/源码） | PostgreSQL 17 连接串；Compose 下未显式设置时由 `POSTGRES_*` 自动生成 |
| `DB_MAX_CONNECTIONS` | `32` | 否 | 数据库连接池上限（须 `> 0`；运行时主连接池默认设 30s `statement_timeout`） |
| `STORAGE_BACKEND` | `local` | 否 | `local`（本地零拷贝 `Range` 流）或 `s3`（S3 / Cloudflare R2） |
| `LIBRARY_ASSET_ROOT` | `data/library-assets`（容器 `/data/library-assets`） | 否 | `local` 模式 CAS 资产根目录 |
| `SAVES_DIR` | `data/saves`（容器 `/data/saves`） | 否 | `local` 模式存档根目录 |
| `S3_STAGING_DIR` | 系统临时目录（Compose `/data/s3-staging`） | 否 | `s3` 模式上传暂存目录，避免写满 `/tmp` tmpfs |
| `S3_ENDPOINT` / `S3_REGION` / `S3_BUCKET` / `S3_ACCESS_KEY` / `S3_SECRET_KEY` | 空 / `auto` / 空 / 空 / 空 | `s3` 必填 | S3 兼容存储端点与凭证 |
| `S3_PUBLIC_BASE_URL` | *(空)* | 否 | 公开 CDN 域名（**仅**对核心、BIOS、公开封面生效；ROM 始终走 SigV4 预签名） |
| `S3_PRESIGN_TTL_SECONDS` | `3600` | 否 | SigV4 预签名链接有效期（秒，兼容别名 `S3_PRESIGN_TTL_SECS`） |
| `S3_FORCE_PATH_STYLE` | `true` | 否 | Path-Style 桶寻址（R2/MinIO 设为 `true`） |
| `ADMIN_USERNAME` | `admin` | 否 | 首次建库管理员用户名 |
| `ADMIN_PASSWORD` | **无默认** | 首次建库必填 | 须 `>=10` 位、非全同字符且非弱口令；已建库后可留空 |
| `REGISTRATION_ENABLED` | `true` | 否 | 是否开放注册（仅在数据库 `settings` 无该键时作初始默认值） |
| `PUBLIC_ORIGIN` | *(空)* | 公网强烈建议 | 如 `https://arcade.example.com`（兼容别名 `PUBLIC_BASE_URL`）；绝不使用 `X-Forwarded-Host` |
| `ALLOWED_ORIGINS` | *(空)* | 否 | 额外允许写请求/WS 升级的 Origin 列表（逗号分隔） |
| `COOKIE_SECURE` | `auto` | 否 | `auto` / `true` / `false`（`auto` 按 `X-Forwarded-Proto` 右往左第 `TRUSTED_PROXY_HOPS` 个判断） |
| `TRUST_PROXY_HEADERS` | `false`（Compose `true`） | 否 | 是否信任反向代理头 |
| `TRUSTED_PROXY_HOPS` | `1` | 否 | 从右往左取 `X-Forwarded-For` / `X-Forwarded-Proto` 的代理跳数（须 `> 0`） |
| `RATE_LIMIT_AUTH_PER_MIN` | `30` | 否 | 每分钟每 IP 认证与房间密码校验上限（`0` 关闭） |
| `RATE_LIMIT_UPLOAD_PER_MIN` | `60` | 否 | 每分钟每用户上传上限（`0` 关闭） |
| `RATE_LIMIT_SAVE_PER_MIN` | `120` | 否 | 每分钟存档写入上限（`0` 关闭） |
| `RATE_LIMIT_DOWNLOAD_PER_MIN` | `120` | 否 | 每分钟每 IP 核心与 BIOS 下载上限（`0` 关闭） |
| `MAX_UPLOAD_BYTES` | `536870912`（512 MiB） | 否 | 单文件上传上限（Nginx `client_max_body_size` 须略大于此值） |
| `MAX_STATE_BYTES` | `16777216`（16 MiB） | 否 | 单存档/SRAM 文件上限 |
| `MAX_USER_SAVE_QUOTA_BYTES` | `536870912`（512 MiB） | 否 | 每用户累计云存档配额（`0` 不限，管理员豁免） |
| `DEFAULT_USER_QUOTA_BYTES` | `2147483648`（2 GiB） | 否 | 普通用户默认 ROM/封面配额（`0` 不限，管理员豁免；仅作初始默认值） |
| `ARCADE_EXPERIMENTAL_UNVERIFIED` | `false` | 否 | 允许实验性运行未验收批次构建（`true/false/1/0/yes/no/on/off`） |
| `OG_FONT_PATH` | *(空)* | 否 | 自定义 OG 分享图字体路径（逗号或分号分隔） |
| `TURN_URLS` / `TURN_SHARED_SECRET` | *(空)* | 否 | 须同时配置或同时留空；详见 [`deploy/README.md`](./deploy/README.md) |
| `TURN_CREDENTIAL_TTL_SECONDS` | `3600` | 否 | 动态 TURN 凭证有效期（秒，范围 `300..=7200`） |
| `WEB_DIST_DIR` / `CORES_DIR` / `BIOS_DIR` | `web/dist` / `data/cores` / `data/bios` | 否 | 运行时目录路径（容器内已固定指向 `/app/...`） |

---

## `pixel-arcade-cli` 运维命令速查

容器编排中宿主机 `./data/storage` 挂载至容器 `/data`，因此以下 `/data/...` 路径对应宿主机 `./data/storage/...`：

```bash
# 预处理原始街机源目录（镜像内已包含 /app/contracts）
docker compose exec pixel-arcade pixel-arcade-cli prepare-batch \
  --source-root /data/raw-arcade \
  --cold-source /data/raw-arcade.7z \
  --contracts-dir /app/contracts/arcade-import \
  --output-dir /data/import/batch-01

# 校验与批量导入（支持 --dry-run）
docker compose exec pixel-arcade pixel-arcade-cli verify-batch --batch-dir /data/import/batch-01
docker compose exec pixel-arcade pixel-arcade-cli import-batch --batch-dir /data/import/batch-01 --owner-user-id 1 --publish

# 按批次号回滚（只解除 DB 引用，孤儿文件交由 gc 回收）
docker compose exec pixel-arcade pixel-arcade-cli rollback-batch --batch-id batch-01

# 手动运行 CAS 孤儿资产与 .tmp/ 垃圾回收（--dry-run 仅统计不删除）
docker compose exec pixel-arcade pixel-arcade-cli gc --min-age-secs 3600 --dry-run

# 从旧版 SQLite 归档库迁移（请先停止 pixel-arcade）
docker compose stop pixel-arcade
docker compose run --rm pixel-arcade pixel-arcade-cli migrate-legacy \
  --sqlite /data/archive/app.db \
  --assets /data/archive/library-assets \
  --saves /data/archive/saves
docker compose start pixel-arcade
```

---

## 测试与 CI 验证

```bash
# Rust 格式、静态检查与全工作区测试（需 PostgreSQL 17 测试库）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 前端单元与组件测试
cd web && npm test

# 前端浏览器测试与全栈 E2E（需已安装 Playwright Chromium 与 release 二进制）
cd web && npm run test:browser
cd web && PG_TEST_PORT=5432 node --test test/e2e/*.spec.mjs
```

---

## 开源协议与版权免责声明

### 开源许可证
- **本项目自有代码**：基于 **[MIT License](./LICENSE)** 开源发布（Copyright (c) 2026 [abcdshiwo](https://github.com/abcdshiwo/pixel-arcade)）。
- **内置 18 款第三方 WASM 模拟器核心（`data/cores/`）**：**不适用 MIT 协议**，各自遵循其上游许可证（包含 **8 款禁止商用核心**，其中 4 款同时禁止募捐；9 款 GPL-2.0/GPL-3.0；1 款 MPL-2.0）。完整署名、上游地址、提交号状态与官方许可证原文见 **[`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md)** 与 **[`THIRD_PARTY_LICENSES/`](./THIRD_PARTY_LICENSES/)**。

### ROM 与 BIOS 固件免责声明
1. 本仓库与 Docker 构建镜像**不包含**任何受版权保护的商业游戏 ROM 镜像或专有主机 BIOS 固件。
2. `data/bios/` 仅作为运行时只读挂载目录（默认关闭）；若部署者自行放入固件文件，服务会在启动时将其导入并经 `/api/bios/*` 提供读取（关闭「允许游客游玩」时需登录才可访问，开启时游客可读取）。请务必在放置前确认拥有合法授权。
3. 使用者应仅运行本人合法持有的正版备份或开源/自制（Homebrew）公有领域作品。
