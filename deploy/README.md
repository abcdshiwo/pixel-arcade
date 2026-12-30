# 像素游戏厅 · Pixel Arcade 生产部署与运维指南

本目录汇总了 **像素游戏厅（Pixel Arcade）** 面向公网生产环境的标准部署模板与运维操作手册：

- `nginx/pixel-arcade.conf`：HTTPS + HTTP/2、防伪造代理头、脱敏访问日志（去除 `/api/rooms/*` 查询参数含 `ticket`）、WebSocket 长连接、500 MiB+ 流式无缓冲上传与 `Range` 透传模板
- `coturn/turnserver.conf`：基于 HMAC-SHA1 动态短期凭证（`use-auth-secret`）、含内网/云元数据拦截与配额限制的 WebRTC TURN 中继模板
- `systemd/pixel-arcade.service`：Linux 裸机最小权限沙箱 `systemd` 服务模板
- `healthcheck.sh`：`/api/ready` 就绪探活脚本（严格校验 HTTP 200 且 JSON 含 `"ok":true`）

> 文档内所有域名与 IP 均采用 RFC 2606 / RFC 5737 保留示例占位符（如 `arcade.example.com`、`203.0.113.10`、`198.51.100.20`），上线前请替换为实际生产参数。

---

## 0. 架构边界说明（单实例）

Pixel Arcade 当前版本定位为 **单实例部署**：

- 联机房间的 `RoomHub`、房间关闭通知通道、WebSocket HMAC `ticket` 签名密钥均位于 **单进程内存**。
- 登录会话缓存（`session_cache`）、站点设置缓存（`settings_cache`）、管理后台统计缓存与限流器均为 **进程内状态**。
- 因此，**不要**在多个 `pixel-arcade` 进程前挂载负载均衡。单台 2C4G 云主机即可通过异步 Rust + PostgreSQL 17 MVCC 稳定承载百人级并发浏览、即时存档与联机信令；若需更高带宽吞吐，请优先将存储后端切换为 Cloudflare R2 / S3（详见第 2 节）。
- 服务重启时会清空内存房间态并自动关闭数据库中遗留的开放房间（避免僵尸房滞留）。

---

## 1. 单实例 Docker Compose 从零部署

```bash
# 1. 复制环境变量配置模板
cp .env.example .env

# 2. 生成强密码并编辑 .env（必填：POSTGRES_PASSWORD、ADMIN_PASSWORD>=10位且非弱口令、PUBLIC_ORIGIN）
#    提示：POSTGRES_PASSWORD 避免使用 @ : / ? # % 等 URL 保留字符；Compose 会自动拼接 DATABASE_URL。
openssl rand -base64 24
vim .env

# 3. （可选）如需使用自备且拥有合法授权的 BIOS 固件，先放入 ./data/bios/{arcade,fds,psx}/
#    然后取消 docker-compose.yml 中 ./data/bios:/app/data/bios:ro 注释（BIOS 不会打入镜像层）。

# 4. 构建多阶段镜像并启动 PostgreSQL 17 与 Pixel Arcade 网关（仅绑定宿主机 127.0.0.1:3000）
docker compose up -d --build

# 5. 验证数据库就绪与服务健康
sh ./deploy/healthcheck.sh
```

> **默认配置差异提示**：`pixel-arcade` 二进制与 `Dockerfile` 默认 `TRUST_PROXY_HEADERS=false`；`docker-compose.yml` 假定前置有 Nginx 反代且宿主机仅绑 `127.0.0.1`，因此显式设置为 `TRUST_PROXY_HEADERS=true`（`TRUSTED_PROXY_HOPS=1`）。若在纯局域网直连测试无反向代理，请在 `.env` 中改为 `TRUST_PROXY_HEADERS=false`。

### 配置 Nginx HTTPS 反向代理

1. 将 `deploy/nginx/pixel-arcade.conf` 复制到 `/etc/nginx/conf.d/pixel-arcade.conf`，替换 `arcade.example.com` 及 TLS 证书路径。
2. 模板已做到：
   - 每个 `location` 块显式重复 `Host`、`X-Real-IP`、`X-Forwarded-For $remote_addr`、`X-Forwarded-Proto $scheme`、`X-Forwarded-Host ""`（避免 Nginx 继承失效及伪造 IP / 域名投毒）。
   - 使用 `log_format pixel_arcade` 自动去除 `/api/rooms/*` 的查询参数，防止 WebSocket `ticket` 落入访问日志。
   - 保留 `proxy_request_buffering off;` 与 `client_max_body_size 600m;` 支持 512 MiB+ ROM 流式上传。
   - 对 `/api/rooms/` 配置 `proxy_read_timeout 3600s` 与 `proxy_send_timeout 3600s`。
3. 校验并重载：
   ```bash
   nginx -t && systemctl reload nginx
   ```

> **若 Nginx 前面还经过 Cloudflare / 外部 CDN**：请配置 Nginx `set_real_ip_from` 还原真实来源 IP，或将 `X-Forwarded-For` 改为 `$proxy_add_x_forwarded_for` 并将 `.env` 中的 `TRUSTED_PROXY_HOPS` 调为真实代理层数（如 `2`）。

### 常用运维 CLI（`pixel-arcade-cli`）

镜像内已内置 `/app/pixel-arcade-cli`（位于 `PATH`）与 `/app/contracts`。注意：`docker-compose.yml` 将宿主机 `./data/storage` 挂载到容器 `/data`，因此把待导入/迁移文件放到宿主机 `./data/storage/import/...` 或 `./data/storage/archive/...`，在容器内对应路径为 `/data/import/...` 或 `/data/archive/...`：

```bash
# 0) 多核预处理原始街机目录（生成确定性批次目录）
docker compose exec pixel-arcade pixel-arcade-cli prepare-batch \
  --source-root /data/raw-arcade \
  --cold-source /data/raw-arcade.7z \
  --contracts-dir /app/contracts/arcade-import \
  --output-dir /data/import/batch-01

# 1) 只读校验并批量导入 ROM 资产包（支持 --dry-run）
docker compose exec pixel-arcade pixel-arcade-cli verify-batch \
  --batch-dir /data/import/batch-01 \
  --contracts-dir /app/contracts/arcade-import
docker compose exec pixel-arcade pixel-arcade-cli import-batch \
  --batch-dir /data/import/batch-01 \
  --owner-user-id 1 \
  --publish

# 2) 按批次号回滚（仅解除数据库引用，未引用 CAS 文件由 gc 回收；支持 --dry-run）
docker compose exec pixel-arcade pixel-arcade-cli rollback-batch --batch-id <batch_id>

# 3) 手动执行孤儿 CAS 资产与 .tmp/ 残留垃圾回收（默认宽限期 3600 秒；服务端后台亦每小时自动运行）
docker compose exec pixel-arcade pixel-arcade-cli gc --dry-run
docker compose exec pixel-arcade pixel-arcade-cli gc --min-age-secs 3600

# 4) 从旧版 SQLite 与本地目录迁移至 PostgreSQL 17 + 当前对象存储（执行前请先停服）
docker compose stop pixel-arcade
docker compose run --rm pixel-arcade pixel-arcade-cli migrate-legacy \
  --sqlite /data/archive/app.db \
  --assets /data/archive/library-assets \
  --saves /data/archive/saves \
  --dry-run
docker compose run --rm pixel-arcade pixel-arcade-cli migrate-legacy \
  --sqlite /data/archive/app.db \
  --assets /data/archive/library-assets \
  --saves /data/archive/saves
docker compose start pixel-arcade
```

---

## 2. Linux 裸机 `systemd` 部署（可选）

```bash
# 1. 创建专用低权限系统用户与持久化目录
sudo useradd --system --home-dir /opt/pixel-arcade --shell /usr/sbin/nologin pixel
sudo mkdir -p /opt/pixel-arcade /etc/pixel-arcade \
  /var/lib/pixel-arcade/library-assets \
  /var/lib/pixel-arcade/saves \
  /var/lib/pixel-arcade/s3-staging
sudo chown -R pixel:pixel /opt/pixel-arcade /var/lib/pixel-arcade

# 2. 部署编译产物与前端静态文件（注意：data/bios 如需使用请自行确认授权后放置）
sudo mkdir -p /opt/pixel-arcade/data
sudo cp target/release/pixel-arcade target/release/pixel-arcade-cli /opt/pixel-arcade/
sudo cp -r web/dist /opt/pixel-arcade/web-dist
sudo cp -r data/cores data/bios /opt/pixel-arcade/data/
sudo chown -R pixel:pixel /opt/pixel-arcade

# 3. 安装环境变量文件并严格限制权限
sudo cp .env.example /etc/pixel-arcade/pixel-arcade.env
sudo chown root:pixel /etc/pixel-arcade/pixel-arcade.env
sudo chmod 640 /etc/pixel-arcade/pixel-arcade.env
# 编辑 /etc/pixel-arcade/pixel-arcade.env，重点设置：
#   DATABASE_URL=postgres://pixel:<密码>@127.0.0.1:5432/pixel_arcade
#   WEB_DIST_DIR=/opt/pixel-arcade/web-dist
#   CORES_DIR=/opt/pixel-arcade/data/cores
#   BIOS_DIR=/opt/pixel-arcade/data/bios
#   LIBRARY_ASSET_ROOT=/var/lib/pixel-arcade/library-assets
#   SAVES_DIR=/var/lib/pixel-arcade/saves
#   S3_STAGING_DIR=/var/lib/pixel-arcade/s3-staging
#   ADMIN_PASSWORD=<10位以上强密码>
#   PUBLIC_ORIGIN=https://arcade.example.com
#   TRUST_PROXY_HEADERS=true  （经本机 Nginx 反代时开启）

# 4. 安装并启动 systemd 服务
sudo cp deploy/systemd/pixel-arcade.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now pixel-arcade
sudo systemctl status pixel-arcade
sh ./deploy/healthcheck.sh
```

> 若系统需要 OG 分享图正确渲染中日韩与矢量符号，请确保宿主机已安装 `fonts-noto-cjk`、`fonts-noto-core`、`fonts-symbola`、`fonts-dejavu-core`（或通过 `OG_FONT_PATH` 指定字体文件）。

---

## 3. Cloudflare R2 / S3 对象存储带宽卸载

```dotenv
STORAGE_BACKEND=s3
S3_STAGING_DIR=/data/s3-staging
S3_ENDPOINT=https://s3.example.com
S3_REGION=auto
S3_BUCKET=pixel-arcade-assets
S3_ACCESS_KEY=your_access_key_id
S3_SECRET_KEY=your_secret_access_key
# 仅核心、BIOS 与公开封面会通过 307 重定向直连公开 CDN；
# ROM 下载恒为 SigV4 预签名链接并附带 attachment + nosniff，不会暴露至公开 CDN。
S3_PUBLIC_BASE_URL=https://cdn.example.com
S3_PRESIGN_TTL_SECONDS=3600
S3_FORCE_PATH_STYLE=true
```

在桶的 CORS 规则中放行 `https://arcade.example.com` 的 `GET` / `HEAD` 请求，允许 `Range`、`If-None-Match` 请求头，并暴露 `Content-Length`、`Content-Range`、`Accept-Ranges`、`ETag` 响应头。修改 `.env` 后执行 `docker compose up -d` 生效。

---

## 4. Coturn WebRTC NAT 穿透配置

1. 安装 `coturn` 并将 `deploy/coturn/turnserver.conf` 复制至 `/etc/turnserver.conf`。
2. 生成 32 字节十六进制共享密钥并同时写入 `turnserver.conf` 与 `.env`：
   ```bash
   openssl rand -hex 32
   ```
   - `turnserver.conf`：填写 `static-auth-secret`、`realm=arcade.example.com` 与 `external-ip=203.0.113.10`（位于 NAT 后填 `203.0.113.10/198.51.100.20`）。
   - `.env`：
     ```dotenv
     TURN_URLS=turn:arcade.example.com:3478?transport=udp,turn:arcade.example.com:3478?transport=tcp
     TURN_SHARED_SECRET=<同一64位十六进制密钥>
     TURN_CREDENTIAL_TTL_SECONDS=3600
     ```
     注：后端将 TTL 强制钳位在 `300..=7200` 秒；未登录游客仅在持有有效入房票据且每分钟未超限（10 次/分）时才可领取 TURN 凭证。
3. 模板已默认禁用回环、多播、RFC1918 私网、CGNAT、IPv6 私网/链路本地与云元数据（`169.254.0.0/16`），配置了 `user-quota=12` / `total-quota=300` / `max-bps=4194304`，并移除了与 `use-auth-secret` 冲突的 `lt-cred-mech`。
4. 如需启用 TURNS（`5349/tcp`）：在 `turnserver.conf` 中注释 `no-tls`/`no-dtls`，取消 `tls-listening-port=5349`、`cert=`、`pkey=` 与 `cipher-list=` 注释，并在 `.env` 的 `TURN_URLS` 中追加 `turns:arcade.example.com:5349?transport=tcp`。
5. 防火墙放行 `3478/udp`、`3478/tcp`、`49152-65535/udp`（启用 TURNS 时再放行 `5349/tcp`），执行 `systemctl enable --now coturn`。

---

## 5. 备份与恢复（可照做步骤）

### 5.1 一致性备份（PostgreSQL + 本地资产与存档）

```bash
BACKUP_DIR="/var/backups/pixel-arcade/$(date +%Y%m%d-%H%M%S)"
mkdir -p "${BACKUP_DIR}"

# 1. 导出 PostgreSQL 自定义格式备份（支持并行恢复与校验）
docker compose exec -T postgres sh -c 'pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" -Fc' \
  > "${BACKUP_DIR}/pixel_arcade.dump"

# 2. 若使用 local 存储，归档 ./data/storage（建议维护窗口先停 app 以获得严格时间点一致）
tar -czf "${BACKUP_DIR}/storage.tar.gz" -C ./data storage

# 3. 校验备份文件非空并记录 SHA-256
(cd "${BACKUP_DIR}" && sha256sum pixel_arcade.dump storage.tar.gz > SHA256SUMS.txt)
ls -lh "${BACKUP_DIR}"
```

### 5.2 恢复演练 / 灾难恢复

```bash
BACKUP_DIR="/var/backups/pixel-arcade/<要恢复的时间戳>"

# 1. 校验备份完整性
(cd "${BACKUP_DIR}" && sha256sum -c SHA256SUMS.txt)

# 2. 停止应用写入（保持 postgres 运行）
docker compose stop pixel-arcade

# 3. 清空并恢复数据库（--clean --if-exists 会覆盖现有表结构与数据）
docker compose exec -T postgres sh -c 'pg_restore -U "$POSTGRES_USER" -d "$POSTGRES_DB" --clean --if-exists --no-owner' \
  < "${BACKUP_DIR}/pixel_arcade.dump"

# 4. 恢复本地存储目录（先备份当前目录以防误操作）
mv ./data/storage "./data/storage.bak.$(date +%s)"
tar -xzf "${BACKUP_DIR}/storage.tar.gz" -C ./data

# 5. 重启应用并验收
docker compose start pixel-arcade
sh ./deploy/healthcheck.sh
```

---

## 6. 升级与回滚

### 6.1 平滑升级

```bash
# 1. 升级前务必先做第 5.1 节备份，并记录当前回滚点提交号与镜像标签
git rev-parse HEAD > .last_good_commit
docker tag pixel-arcade-pixel-arcade:latest pixel-arcade-pixel-arcade:rollback 2>/dev/null || true

# 2. 拉取新代码（若 .env.example 新增变量请同步对照补齐 .env）
git pull --ff-only

# 3. 重新构建并替换容器（启动时自动执行向前兼容的编号迁移，且支持 SIGTERM 优雅停机）
docker compose up -d --build pixel-arcade

# 4. 验收健康检查与日志（注意：/api/ready 检查数据库连接）
sh ./deploy/healthcheck.sh
docker compose logs --tail=50 pixel-arcade
```

### 6.2 回滚步骤

> 注意：若新版本已执行破坏性数据库迁移（本项目约定迁移只允许向前兼容），优先恢复升级前备份；仅代码回退时按以下步骤操作：

```bash
# 1. 停止新版本应用
docker compose stop pixel-arcade

# 2. 如需连同数据库一起回滚，执行第 5.2 节步骤 3–4 恢复升级前 dump

# 3. 切回上一个镜像或提交重新启动
if docker image inspect pixel-arcade-pixel-arcade:rollback >/dev/null 2>&1; then
  docker tag pixel-arcade-pixel-arcade:rollback pixel-arcade-pixel-arcade:latest
  docker compose up -d --no-build pixel-arcade
else
  git checkout "$(cat .last_good_commit)"
  docker compose up -d --build pixel-arcade
fi

# 4. 验证恢复成功
sh ./deploy/healthcheck.sh
```

---

## 7. 日志轮转与资源限制

### 7.1 Docker 日志轮转与内存限制

`docker-compose.yml` 已为 `postgres` 与 `pixel-arcade` 内置：
- `logging.driver: json-file`（`max-size: "50m"`，`max-file: "5"`，单服务上限 250 MB）。
- `mem_limit`：可通过 `.env` 的 `POSTGRES_MEM_LIMIT` 与 `APP_MEM_LIMIT` 调整（默认各 `2g`）。若在 2C2G 小内存机器部署，建议分别设为 `768m` / `768m` 并相应下调 `DB_MAX_CONNECTIONS`。

### 7.2 Coturn 与 Nginx 日志轮转（`/etc/logrotate.d/pixel-arcade-coturn`）

```text
/var/log/turnserver.log {
    daily
    rotate 14
    compress
    delaycompress
    missingok
    notifempty
    copytruncate
}
```

Nginx 标准安装自带 `/etc/logrotate.d/nginx`，已覆盖 `/var/log/nginx/pixel-arcade.*.log`。

---

## 8. 探活与监控端点

- **`GET /api/health`**：仅检查 HTTP 进程存活（`200 {"ok":true}`），不会访问数据库。
- **`GET /api/ready`**：执行 2 秒超时的 `SELECT 1` 数据库探测；正常返回 `200 {"ok":true,"database":"ok"}`，数据库不可用或超时返回 `503 {"ok":false,"code":"unavailable",...}`。`Dockerfile`、`docker-compose.yml` 与 `deploy/healthcheck.sh` 均默认使用 `/api/ready`。
