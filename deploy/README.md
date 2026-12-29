# 像素游戏厅 · Pixel Arcade 生产部署指南

本目录汇总了 **像素游戏厅（Pixel Arcade）** 面向公网生产环境的标准部署模板：

- `nginx/pixel-arcade.conf`：HTTPS + HTTP/2、WebSocket 房间长连接、500MB+ 流式无缓冲上传、`Range` 分片透传与多节点一致性哈希扩展模板
- `coturn/turnserver.conf`：基于 HMAC-SHA1 动态短期凭证（`use-auth-secret`）的 WebRTC TURN 中继模板
- `systemd/pixel-arcade.service`：Linux 裸机最小权限沙箱 `systemd` 服务模板
- `healthcheck.sh`：`/api/health` 探活脚本（支持本地容器、发布滚动检查与外部监控调用）

> 文档内所有域名与 IP 均采用 RFC 2606 / RFC 5737 保留示例占位符（如 `arcade.example.com`、`203.0.113.10`、`198.51.100.20`），上线前请替换为实际生产参数。

---

## 1. 单节点 Docker Compose 快速部署

适用于单台云服务器（2C4G 起即可稳定承载百人级并发浏览、即时存档与 WebRTC 联机信令）：

```bash
# 1. 复制环境变量配置并修改数据库密码、管理员密码等敏感项
cp .env.example .env
vim .env

# 2. 构建多阶段镜像并启动 PostgreSQL 17 与 Pixel Arcade 网关
docker compose up -d --build

# 3. 验证服务健康状态
sh ./deploy/healthcheck.sh
```

### 常用运维 CLI（`pixel-arcade-cli`）

镜像内已内置多核并行运维工具 `/app/pixel-arcade-cli`（已加入 `PATH`）：

```bash
# 离线多核只读校验并批量导入 ROM 资产包（包含 manifest.json 的批次目录）
docker compose exec pixel-arcade pixel-arcade-cli verify-batch --batch-dir /data/import/batch-01
docker compose exec pixel-arcade pixel-arcade-cli import-batch --batch-dir /data/import/batch-01 --owner-user-id 1 --publish

# 按批次号原子回滚已导入资产（支持 --dry-run）
docker compose exec pixel-arcade pixel-arcade-cli rollback-batch --batch-id <batch_id>

# 从旧版 SQLite 与本地目录无损迁移至 PostgreSQL 17 + 当前对象存储后端
docker compose exec pixel-arcade pixel-arcade-cli migrate-legacy \
  --sqlite /data/legacy/app.db \
  --assets /data/legacy/library-assets \
  --saves /data/legacy/saves
```

### 配置 Nginx HTTPS 反向代理

1. 将 `deploy/nginx/pixel-arcade.conf` 复制到 `/etc/nginx/conf.d/pixel-arcade.conf`，替换 `arcade.example.com` 及证书路径。
2. 确认配置保留 `proxy_request_buffering off;`（防止大体积 PS1 CHD/PBP 上传占满 Nginx 磁盘缓冲）与 `/api/rooms/` 的 `Upgrade` 头透传。
3. 执行 `nginx -t && systemctl reload nginx`。

### 可选：Linux 裸机 `systemd` 部署

若不使用容器，可将编译产物 `pixel-arcade`、`pixel-arcade-cli`、`web/dist`、`data/cores`、`data/bios` 部署至 `/opt/pixel-arcade`，将 `.env.example` 复制为 `/etc/pixel-arcade/pixel-arcade.env`（设置 `DATABASE_URL=postgres://pixel:pixel@127.0.0.1:5432/pixel_arcade`、`LIBRARY_ASSET_ROOT=/var/lib/pixel-arcade/library-assets`、`SAVES_DIR=/var/lib/pixel-arcade/saves`），然后安装 `deploy/systemd/pixel-arcade.service` 并执行 `systemctl enable --now pixel-arcade`。

---

## 2. Cloudflare R2 / S3 对象存储带宽卸载

当公网并发下载大型街机或 PS1 镜像流量较高时，可将存储后端切换为 S3 兼容对象存储（如 Cloudflare R2 零出口流量费），将源站下载带宽彻底卸载至 CDN 边缘节点：

1. 在 `.env` 中切换为 `s3` 模式：
   ```dotenv
   STORAGE_BACKEND=s3
   S3_ENDPOINT=https://s3.example.com
   S3_REGION=auto
   S3_BUCKET=pixel-arcade-assets
   S3_ACCESS_KEY=your_access_key_id
   S3_SECRET_KEY=your_secret_access_key
   # 绑定公开桶自定义域名后，下载请求直接 307 重定向至边缘 CDN；留空则自动签发 SigV4 短期预签名链接
   S3_PUBLIC_BASE_URL=https://cdn.example.com
   S3_PRESIGN_TTL_SECONDS=3600
   S3_FORCE_PATH_STYLE=true
   ```
2. 若配置了 `S3_PUBLIC_BASE_URL`，需在 Cloudflare R2 / S3 桶的 CORS 规则中放行 `https://arcade.example.com` 的 `GET` 与 `HEAD` 请求，并允许 `Range`、`If-None-Match` 请求头及 `Content-Length`、`Content-Range`、`Accept-Ranges`、`ETag` 响应头，以便浏览器前端加载器执行分片流读取与缓存校验。
3. 执行 `docker compose up -d` 平滑重启生效。上传仍经由源站做流式 SHA-256 去重与用户配额原子扣减，下载则自动直连对象存储边缘节点。

---

## 3. Coturn WebRTC NAT 穿透配置

Pixel Arcade 联机对战通过 WebRTC DataChannel 点对点传输帧同步/手柄输入；针对对称型 NAT 或跨运营商受限网络，建议部署 Coturn 中继服务：

1. 安装 `coturn` 并将 `deploy/coturn/turnserver.conf` 复制至 `/etc/turnserver.conf`。
2. 生成高强度共享密钥并同时写入 `turnserver.conf` 与 `.env`：
   ```bash
   openssl rand -hex 32
   ```
   - `turnserver.conf`：`static-auth-secret=<生成的64位十六进制密钥>`，`external-ip=203.0.113.10`（云主机位于 NAT 网关后时填写 `203.0.113.10/198.51.100.20`）。
   - `.env`（注意：`TURN_URLS` 仅填写 `turn:` / `turns:` 地址，且须与 `TURN_SHARED_SECRET` 同时配置）：
     ```dotenv
     TURN_URLS=turn:arcade.example.com:3478?transport=udp,turn:arcade.example.com:3478?transport=tcp
     TURN_SHARED_SECRET=<同一64位十六进制密钥>
     TURN_CREDENTIAL_TTL_SECONDS=3600
     ```
3. 在服务器防火墙/安全组放行：
   - `3478/udp` 与 `3478/tcp`（STUN/TURN 信令，启用 TLS 时额外放行 `5349/tcp` 与 `5349/udp`）
   - `49152-65535/udp`（WebRTC 媒体与数据通道中继端口段）
4. 启动服务：`systemctl enable --now coturn`。服务端将在玩家进入房间时自动下发带过期时间戳的 HMAC-SHA1 短期凭证，无需维护静态 TURN 账号库。

---

## 4. 多节点水平扩展方案

当单机连接数或 CPU 达到瓶颈时，可按以下架构无缝横向扩容多个 `pixel-arcade` 网关节点（例如 `198.51.100.21:3000`、`198.51.100.22:3000`、`198.51.100.23:3000`）：

1. **共享状态层**：
   - 所有网关实例连接同一高可用 **PostgreSQL 17** 实例（或通过 PgBouncer Transaction/Session 连接池接入），会话、配额账本与存档通过数据库事务保证强一致。
   - 所有网关实例统一配置 `STORAGE_BACKEND=s3` 指向同一 Cloudflare R2 / S3 存储桶，实现无状态资产读写。
2. **房间信令一致性哈希路由**：
   - 由于 `RoomHub` 在单实例内存 `DashMap` 中维护毫秒级低延迟 WebSocket 信令广播，在 `deploy/nginx/pixel-arcade.conf` 中取消 `upstream pixel_arcade_rooms` 注释，使用：
     ```nginx
     upstream pixel_arcade_rooms {
         hash $uri consistent;
         server 198.51.100.21:3000 max_fails=3 fail_timeout=10s;
         server 198.51.100.22:3000 max_fails=3 fail_timeout=10s;
         server 198.51.100.23:3000 max_fails=3 fail_timeout=10s;
         keepalive 64;
     }
     ```
   - 将 `location /api/rooms/` 的 `proxy_pass` 指向 `http://pixel_arcade_rooms;`。相同房间路径（如 `/api/rooms/ABCD12/ws`）将通过 Ketama 一致性哈希稳定落到同一网关节点；单节点故障摘除时仅受影响分片房间自动迁移重连，其余房间零抖动。
