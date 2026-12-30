# 第三方开源组件与内置核心许可证声明（THIRD_PARTY_NOTICES）

> **重要声明（必读）**
>
> 本仓库根目录的 [`LICENSE`](./LICENSE)（**MIT License**）**仅适用于像素游戏厅（Pixel Arcade）本项目自有源代码**（`crates/`、`web/`、`migrations/`、`deploy/` 等原创部分），**不覆盖** `data/cores/` 中随仓库分发的 18 款第三方 WebAssembly 模拟器核心。
>
> 其中 **8 款核心禁止商业用途**（`fbneo`、`fbalpha2012`、`fbalpha2012_cps1`、`fbalpha2012_cps2` 甚至**明确禁止募捐/接受捐赠**），**9 款核心采用 GPLv2/GPLv3 强传染开源协议**，**1 款核心采用 MPL-2.0 协议**。如计划用于任何商业用途、收费服务、广告变现或接受捐赠，必须先移除受限核心或取得各权利人书面授权。

---

## 1. 内置 18 款 WebAssembly 模拟器核心清单（`data/cores/`）

全部 18 份官方许可证原文已按原始字节逐字收录于 [`THIRD_PARTY_LICENSES/`](./THIRD_PARTY_LICENSES/) 目录，并在 Docker 镜像构建时随 `/app/THIRD_PARTY_NOTICES.md` 与 `/app/THIRD_PARTY_LICENSES/` 一并分发。

### 编译提交号（Commit）核验口径说明
- **已校验完整提交号（5 款）**：`fbneo`、`mame2003_plus`、`fbalpha2012`、`fbalpha2012_cps1`、`fbalpha2012_cps2` 均已与 [`contracts/arcade-import/cores.json`](./contracts/arcade-import/cores.json) 中的 JS/WASM SHA-256 哈希逐字节核对一致，下列提交号来自该冻结契约文件。
- **未知（13 款）**：其余 13 款核心当前没有经哈希锁定的构建溯源清单，本表统一如实标注 **「未知」**（若 `.wasm` 二进制中存在未核验的内嵌版本字符串，仅在备注列如实记录，不作为已证实的上游提交号）。

### A. 禁止商业用途（8 款 —— 其中 4 款同时禁止募捐）

| 核心名 | 对应平台 | 许可证类型 | 禁商 / 关键义务 | 上游仓库 | 编译提交号 | 许可证原文 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `fbneo` | `arcade` | FB Neo 非商定制（并受 MAME 协议约束） | **禁止营利/出售/出租，禁止募捐**；须逐字附完整许可文本；修改须公开源码；不得随无合法权利的 ROM 分发 | https://github.com/libretro/FBNeo | `2f41022002337ed20186144bbddb2d53392fab85`（`cores.json` 哈希核对一致） | [`fbneo.license.txt`](./THIRD_PARTY_LICENSES/fbneo.license.txt) |
| `mame2003_plus` | `arcade` | MAME 0.78 非商许可 | **禁止出售、禁用于商业产品**；分发二进制须附源码或下载链接；同站提供 ROM 须警示版权；衍生作品须公开源码 | https://github.com/libretro/mame2003-plus-libretro | `62c7089644966f6ac5fc79fe03592603579a409d`（`cores.json` 哈希核对一致） | [`mame2003_plus.LICENSE.md`](./THIRD_PARTY_LICENSES/mame2003_plus.LICENSE.md) |
| `fbalpha2012` | `arcade` | FB Alpha 非商定制（并受 MAME 协议约束） | **禁止营利/出售/出租，禁止募捐**；须逐字附完整许可文本；修改须公开源码；禁止支持三年内新作 | https://github.com/libretro/fbalpha2012 | `77167cea72e808384c136c8c163a6b4975ce7a84`（`cores.json` 哈希核对一致） | [`fbalpha2012.license.txt`](./THIRD_PARTY_LICENSES/fbalpha2012.license.txt) |
| `fbalpha2012_cps1` | `arcade` | FB Alpha 非商定制（并受 MAME 协议约束） | 同上（**禁止营利与募捐**） | https://github.com/libretro/fbalpha2012_cps1 | `2499e30247da4d2535c2df886186e165cbff48e7`（`cores.json` 哈希核对一致） | [`fbalpha2012_cps1.license.txt`](./THIRD_PARTY_LICENSES/fbalpha2012_cps1.license.txt) |
| `fbalpha2012_cps2` | `arcade` | FB Alpha 非商定制（并受 MAME 协议约束） | 同上（**禁止营利与募捐**） | https://github.com/libretro/fbalpha2012_cps2 | `d618e992f33bc79d040f01e3b1589a05566725d9`（`cores.json` 哈希核对一致） | [`fbalpha2012_cps2.license.txt`](./THIRD_PARTY_LICENSES/fbalpha2012_cps2.license.txt) |
| `snes9x` | `sfc`, `snes` | Snes9x 非商许可 | **仅限个人非商业用途**；Libretro 移植明确声明不授予商业权利；须随拷贝保留版权声明与完整许可文本 | https://github.com/snes9xgit/snes9x | 未知（`.wasm` 内嵌未核验字符串：`1.63 5a40cd5`） | [`snes9x.LICENSE`](./THIRD_PARTY_LICENSES/snes9x.LICENSE) |
| `genesis_plus_gx` | `megadrive`, `genesis`, `sms`, `gamegear` | 非商 BSD 变体（另含 Nuked OPN2 LGPL-2.1+ 等组件） | **禁止出售或用于商业产品/活动**；修改版须提供完整源码；须保留版权与免责声明 | https://github.com/ekeeke/Genesis-Plus-GX | 未知（`.wasm` 内嵌未核验字符串：`v1.7.4 46a5521`） | [`genesis_plus_gx.LICENSE.txt`](./THIRD_PARTY_LICENSES/genesis_plus_gx.LICENSE.txt) |
| `picodrive` | `megadrive`, `genesis`, `sms` | 非商定制 | **禁止出售或用于商业产品/活动**；修改版须提供完整源码；须保留版权与免责声明 | https://github.com/libretro/picodrive | 未知（`.wasm` 内嵌未核验字符串：`2.05-5b8cdea`） | [`picodrive.COPYING`](./THIRD_PARTY_LICENSES/picodrive.COPYING) |

### B. 强传染 Copyleft（GPL-2.0 / GPL-3.0，9 款）

| 核心名 | 对应平台 | 许可证类型 | 关键义务 | 上游仓库 | 编译提交号 | 许可证原文 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `fceumm` | `nes`, `famicom`, `fds` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/libretro/libretro-fceumm | 未知 | [`fceumm.Copying`](./THIRD_PARTY_LICENSES/fceumm.Copying) |
| `nestopia` | `nes`, `famicom`, `fds` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/0ldsk00l/nestopia | 未知（`.wasm` 内嵌未核验字符串：`1.53.2 5deada5`） | [`nestopia.COPYING`](./THIRD_PARTY_LICENSES/nestopia.COPYING) |
| `quicknes` | `nes`, `famicom` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/libretro/QuickNES_Core | 未知 | [`quicknes.LICENSE`](./THIRD_PARTY_LICENSES/quicknes.LICENSE) |
| `gambatte` | `gb`, `gbc` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/libretro/gambatte-libretro | 未知（`.wasm` 内嵌未核验字符串：`v0.5.0 6924c76`） | [`gambatte.COPYING`](./THIRD_PARTY_LICENSES/gambatte.COPYING) |
| `tgbdual` | `gb`, `gbc` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/libretro/tgbdual-libretro | 未知（`.wasm` 内嵌未核验字符串：`v0.8.3 933707c`） | [`tgbdual.COPYING-2.0.txt`](./THIRD_PARTY_LICENSES/tgbdual.COPYING-2.0.txt) |
| `vba_next` | `gba` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/libretro/vba-next | 未知（`.wasm` 内嵌未核验字符串：`v1.0.2 d0ec7f3`） | [`vba_next.LICENSE`](./THIRD_PARTY_LICENSES/vba_next.LICENSE) |
| `pcsx_rearmed` | `psx` | GPL-2.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/libretro/pcsx_rearmed | 未知（`.wasm` 内嵌未核验字符串：`r25l-80-g228c14e`） | [`pcsx_rearmed.COPYING`](./THIRD_PARTY_LICENSES/pcsx_rearmed.COPYING) |
| `gearboy` | `gb`, `gbc` | GPL-3.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/drhelius/Gearboy | 未知 | [`gearboy.LICENSE`](./THIRD_PARTY_LICENSES/gearboy.LICENSE) |
| `gearsystem` | `sms`, `gamegear` | GPL-3.0 | 随分发附许可证副本，并提供或告知对应源码获取方式 | https://github.com/drhelius/Gearsystem | 未知 | [`gearsystem.LICENSE`](./THIRD_PARTY_LICENSES/gearsystem.LICENSE) |

### C. 弱传染 Copyleft（MPL-2.0，1 款）

| 核心名 | 对应平台 | 许可证类型 | 关键义务 | 上游仓库 | 编译提交号 | 许可证原文 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `mgba` | `gb`, `gbc`, `gba` | MPL-2.0 | 保留 Exhibit A 声明，告知对应源码获取方式；对 MPL 文件的修改须以 MPL-2.0 公开 | https://github.com/mgba-emu/mgba | 未知 | [`mgba.LICENSE`](./THIRD_PARTY_LICENSES/mgba.LICENSE) |

---

## 2. 专有 BIOS 固件说明（`data/bios/`）

- 本仓库 Git 历史与 `Dockerfile` 构建镜像**均不包含**任何专有主机/街机 BIOS 固件文件（`data/bios/` 下仅跟踪 `.gitkeep` 占位文件）。
- 如部署者在宿主机 `data/bios/` 放置文件并通过只读卷挂载（`- ./data/bios:/app/data/bios:ro`），服务启动时会自动将其导入数据库并由 `/api/bios/*` 提供读取（关闭「允许游客游玩」时需登录才可访问；开启时游客亦可读取）。部署前请务必自行确认持有合法使用授权。

---

## 3. 主要应用依赖

本项目的 Rust 与前端直接依赖清单详见 [`Cargo.toml`](./Cargo.toml)、[`Cargo.lock`](./Cargo.lock)、[`web/package.json`](./web/package.json) 与 [`web/package-lock.json`](./web/package-lock.json)，均遵循各自的开源许可证（如 MIT / Apache-2.0 / BSD 等）。
