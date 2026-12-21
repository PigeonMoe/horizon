# PigeonMoe Horizon 26.4.1 迁移与离线验证

本地候选分支 `codex/horizon-26.4.1` 基于 [Horizon 26.4.1](https://github.com/horizon-rust/horizon/commit/7081b952ab7a5e61549e7848367a1191cd4bde29)，协议号 779，存档版本 5141。旧服对照版本为 [PigeonMoe 26.3](https://github.com/PigeonMoe/horizon/commit/50888ff4785835889760a3e904dacd22310e9121)。上游与旧分支改动较大，按插件所需的行为分批移植。候选版只做后台验证，保留原发布分支、生产配置和存档。

## 版本选择

| 项目 | 旧版对照 | 26.4.1 候选版 | 部署方式 |
| --- | --- | --- | --- |
| Horizon | `50888ff47` | 以插件锁定的本分支提交为准 | 使用同一次构建的服务端程序和动态库 |
| Slimefun | `76ae29ad8` | `0.1.0-dev.33` | `horizon-mods/slimefun.hmod`，游戏目录中的 `horizon-mods.txt` 添加 `mod.slimefun:true`，配套标准库放在引擎程序旁 |
| PurtmarsArea | `7bd2be0` | `2.1.1-horizon.31` | 原生源码包按服务端 SDK 编译，库和 `native-mods.json` 放在引擎程序旁，清单和代码放在 `horizon-native-mods/purtmarsarea/` |

[PigeonAuth 与面板 HTTPS](pigeonauth.md) 已接入服务端。认证进程采用 `PigeonMoe/PigeonAuth` 的 `2481798`（0.1.4），独立保存账号。HTTPS 由同机反向代理终止，面板只监听回环地址。未配置时沿用普通正版入口和私有面板。下文的两个游戏插件均不负责登录鉴权。

两者均仅在服务端安装。客户端协议兼容性要单独确认。Horizon 的加载器支持原生模组与 WebAssembly 包，不能直接运行 Bukkit、Spigot 或 Paper 插件 JAR。

在接口与标准库兼容时，Slimefun 可以单独换包，重启加载。原生插件与引擎提交、目标架构和 Rust 版本绑定。相同 SDK 下重编插件即可复用引擎，更新引擎要重新生成原生库和清单。不要将预编译的客户端库放进专用服务端。

## 迁入的服务端能力

- 存档与物品。全服附件在同一存档的多个维度间共享，事务失败回滚。支持驻留、卸载和持久化区块的只读查询，并在替换前检查权限和区块归属。世界标识兼容维度 `uid.dat`、`data/horizon/world_uuid.dat` 和 Paper 元数据。冲突和损坏会报错，保留原文件。
- 机器与菜单。支持设备放置与拆除、能力查询、槽位和批量库存移动、熔炉酿造、交易、末影箱及工作台。WASM 发送方块能力查询的回调资源，Slimefun 可完成物品接口注册。
- 领地保护。补齐玩家与载具移动、跨维度传送、容器、丢弃与拾取、附魔、红石、生长、邻居更新、投射物、药水和爆炸的事件。骑乘时用按键打开背包也检查坐骑所在方块。领地与 Slimefun 使用新版权限声明和跨插件事件。
- 档案同步。按来源处理 26.2、26.3 和 26.4.1 快照，接入玩家档案采集、预告校验、暂存、交接确认和断线恢复。只保留 Horizon 原生跨服交接和离线数据转换，移除旧服外部 SQL 同步通道。
- 管理。面板按加载状态与 `panel-plugins/*.toml` 显示允许的固定操作，见[服务端文档](server.md)。控制台和 RCON 的所有者执行已解析的管理员模组命令时，默认 WASM 预算为 500 毫秒。普通命令和事件默认 100 毫秒，嵌套调用沿用外层剩余预算。

## 从源码复现

使用三个仓库配套的候选分支。将 `HORIZON`、`SLIMEFUN`、`PURTMARSAREA` 设为各自仓库根目录的绝对路径，`WORK` 指向新的构建目录。引擎 HEAD 需与 Slimefun 的 `horizon/Cargo.toml` 中的 `sdk` 和 PurtmarsArea 的 `horizon/horizon-mod.toml` 中的 `[native].horizon` 一致。先准备引擎 `tools/ci/rust-version` 中的 Rust 工具链、`rust-src`、`wasm32-unknown-unknown` 以及 Python 3.11 或更新版本。

```sh
export RUSTUP_TOOLCHAIN="$(cat "$HORIZON/tools/ci/rust-version")"
(cd "$SLIMEFUN" && ./horizon/build.sh "$HORIZON" test)
(cd "$PURTMARSAREA" && python3 scripts/check_horizon_sdk.py "$HORIZON" --locked --test)
(cd "$SLIMEFUN" && ./horizon/build.sh "$HORIZON" build)
(cd "$PURTMARSAREA" && python3 scripts/package_horizon.py "$HORIZON")
```

以下后台测试使用真实的 Slimefun 包和模拟玩家，检查命令注册、两种状态查询别名、下界淘金盘配方、指南权限、研究扣费以及同一玩家研究数据的跨服采集和暂存。可以同时检查领地源码包的清单。单独检查 Slimefun 时，省略环境变量 `HORIZON_PURTMARSAREA_HMOD`。此步骤无需完整服务端 SDK。

```sh
cd "$HORIZON"
export HORIZON_SLIMEFUN_HMOD="$SLIMEFUN/horizon/target/horizon-mod/slimefun.hmod"
export HORIZON_WASM_STD="$SLIMEFUN/horizon/target/horizon-mod/horizon-wasm-std.wasm"
export HORIZON_PURTMARSAREA_HMOD="$PURTMARSAREA/horizon/target/horizon-mod/purtmarsarea.hmod"
export HORIZON_EXPECTED_NATIVE_BUILD="$(git rev-parse HEAD)"
cargo test --locked -p horizon-mod-wasm --features runtime-fixture --test pigeon_slimefun
```

需要同时验证本机原生库时，从干净的引擎提交构建专用 SDK。以下命令只用于可信的本地源码，验证程序会执行原生插件的入口和 WASM 初始化代码。无需启动游戏、接受 EULA、操作启动器或准备玩家存档。

```sh
cd "$HORIZON"
mkdir -p "$WORK"
python3 tools/prebuilt_game.py build "$WORK/server-sdk" --server
cargo build --release --locked -p horizon-server -p horizon-prepare
(cd "$PURTMARSAREA" && python3 scripts/package_horizon.py "$HORIZON" --server-sdk "$WORK/server-sdk")
python3 tools/pigeonmoe_bundle.py --sdk "$WORK/server-sdk" \
  --slimefun "$SLIMEFUN/horizon" --purtmarsarea "$PURTMARSAREA/horizon" \
  --supervisor "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-server" \
  --prepare "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-prepare" "$WORK/candidate"
(cd "$WORK/candidate" && shasum -a 256 -c SHA256SUMS)
```

## 打包独立认证服务

在同一主机取得与目标架构一致的 PigeonAuth 0.1.4 源码。将 `PIGEONAUTH` 设置为本地 PigeonAuth 仓库的绝对路径。下面的命令生成新的候选目录，面板只监听本机，游戏端口 25567、面板端口 18133。不会读取现网密钥、下载游戏或改动其他实例。

```sh
cd "$HORIZON"
cargo build --release --locked --manifest-path "$PIGEONAUTH/Cargo.toml" --target-dir "$WORK/auth-target"
python3 tools/pigeonmoe_bundle.py --sdk "$WORK/server-sdk" \
  --slimefun "$SLIMEFUN/horizon" \
  --supervisor "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-server" \
  --prepare "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-prepare" \
  --pigeonauth "$PIGEONAUTH" --pigeonauth-bin "$WORK/auth-target/release/pigeon-auth" \
  "$WORK/services"
python3 -B tools/pigeonmoe/probe_auth.py "$WORK/services/run-service.sh"
python3 -B tools/pigeonmoe/probe_services.py "$WORK/services"
(cd "$WORK/services" && shasum -a 256 -c SHA256SUMS)
```

这两个探针仅使用隔离的临时目录。前者在随机回环端口上测试独立认证进程和临时 SQLite 库。后者检查 15 种合法和错误配置，验证预检不会写入世界、游戏设置或 EULA。发布前应按[认证与面板说明](pigeonauth.md)分别准备运行参数。

资源工具 `prepare-resources.py` 只用于独立目录。使用 `--check-tools` 核对工具，`--import-prepared DIR` 导入已有资源，或 `--installed MINECRAFT_DIR SERVER_JAR` 配合 JDK 25 准备自己的正式版文件。macOS 主机也可在已解锁的本机用户会话中使用 `--launcher`。该操作在临时目录中创建专用的开发版准备环境，使用已安装的 Horizon 启动器验证正版所有权并下载，临时目录在退出时清理。启动器决定能否读取登录凭据。成功后使用 `--check` 和 `./run-service.sh preflight` 检查候选实例。工具不接受 EULA 或启动游戏。

## 交付与验证边界

默认只加载 Slimefun。仅构建 Slimefun 服务端时，可以跳过 PurtmarsArea 的编译与打包步骤，并省略 `--purtmarsarea` 参数。此时无需原生领地源码或编译产物，输出也不含领地插件。已有兼容引擎且只更新 Slimefun 时，只需在 Slimefun 仓库执行前面的 `build.sh` 打包命令。

带领地备选包时，`runtime/` 保留服务端引擎及配套库，`instance/` 提供游戏目录和面板配置示例，`packages/` 保留原生源码包。需要领地保护时，将 `optional/purtmarsarea/` 下的 `runtime/` 和 `instance/` 分别合并到同一次构建的对应目录。已有其他原生插件的服务器需统一重建清单，不能直接覆盖。打包工具分别用双插件和仅 Slimefun 的布局验证注册。项目不会覆盖已有输出目录。先将新配置逐项合并到隔离实例中，保留现有的模组开关、面板授权、玩家档案和世界数据。资源须来自合法的 26.4.1 安装，按需配置 `engine.path` 和 `engine.resources`。不要直接用旧服唯一存档测试升级，也不要把升级后的世界交回旧版引擎。

后台检查覆盖编译、包校验、插件注册、登录协议、浏览器会话和模拟行为。资源依赖的 `daily` 用例在 `tools/ci/ignored-tests/` 登记。使用 `horizon-server --dir DIR preflight` 可只读检查旧实例。生产切换前另行核对资源版本、额外插件、玩家档案及完整回滚备份。
