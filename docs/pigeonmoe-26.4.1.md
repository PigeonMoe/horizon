# PigeonMoe Horizon 26.4.1 迁移与离线验证

PigeonMoe 的 `Horizon` 分支基于 [Horizon 26.4.1](https://github.com/horizon-rust/horizon/commit/7081b952ab7a5e61549e7848367a1191cd4bde29)，协议号 779，存档版本 5141。旧服对照版本为 [PigeonMoe 26.3](https://github.com/PigeonMoe/horizon/commit/50888ff4785835889760a3e904dacd22310e9121)。上游与旧分支改动较大，按插件所需的行为分批移植。候选版只做后台验证，保留生产配置和存档。

## 版本选择

| 项目 | 旧版对照 | 26.4.1 候选版 | 部署方式 |
| --- | --- | --- | --- |
| Horizon | `50888ff47` | 使用本分支，须包含两个插件清单中的 SDK 提交 | 使用同一次构建的服务端程序和动态库 |
| Slimefun | `76ae29ad8` | [`0.1.0-dev.100`](https://github.com/PigeonMoe/Slimefun/releases/tag/horizon-v0.1.0-dev.100) | `horizon-mods/slimefun.hmod`，游戏目录中的 `horizon-mods.txt` 添加 `mod.slimefun:true`，配套标准库放在引擎程序旁 |
| PurtmarsArea | `7bd2be0` | [`2.1.1-horizon.40`](https://github.com/PigeonMoe/PurtmarsArea/releases/tag/v2.1.1-horizon.40) | 可选服务端 WASM 包 `horizon-mods/purtmarsarea.hmod`，开关 `mod.purtmarsarea:true`，与 Slimefun 共用标准库 |

[PigeonAuth 与面板 HTTPS](pigeonauth.md) 已接入服务端。认证进程采用 `PigeonMoe/PigeonAuth` 的 `4a66abf`（0.1.7），独立保存账号。HTTPS 由同机反向代理终止，面板只监听回环地址。未配置时沿用普通正版入口和私有面板。下文的两个游戏插件均不负责登录鉴权。

两者均仅在服务端安装。客户端协议兼容性要单独确认。Horizon 的加载器支持原生模组与 WebAssembly 包，不能直接运行 Bukkit、Spigot 或 Paper 插件 JAR。

两个插件均可在接口与标准库兼容时单独换包，重启生效。两个包的 `horizon-wasm-std.wasm` 需要一致。PurtmarsArea 从原生版升级须先停服、备份并迁移数据，再停用原生库及对应清单条目。

### 背包和冷藏箱

Slimefun dev.86 需要支持 `backed_menu_click_pre` 的引擎。停服备份后一起升级服务端程序、动态库、标准库和插件。打开背包后分别在上方容器和下方玩家栏检查左键、右键和 Shift 点击。普通背包限制潜影盒和储物背包，冷藏箱只允许果汁。旧冷藏箱中的其他物品仍可用空快捷栏数字键取出。

插件可在此回调里检查玩家、窗口、槽号、按钮、点击模式和槽中实际物品。只在已绑定库存的模组菜单中，直接点击有物品的可操作槽位时询问。取消时保留光标和两栏物品，重新同步菜单。空槽和拖动分配依旧使用库存自身的放入规则，数字键等其他操作仍由 `menu_clicked` 处理。

### 机器输出槽与光标

Slimefun dev.84 需要包含 `PlayerRef::back_mod_menu_slots_with_empty_cursor` 的引擎。先停服并备份整个实例，再一并升级服务端程序、动态库、标准库和插件。旧插件仍可调用 `back_mod_menu_slots`。

新方法使用菜单中从零开始的槽号。指定的输出槽只在光标为空时响应直接点击，包括 Shift、数字键和副手键。换绑时重新指定槽号。库存自动化和从其他格子发起的双击收集不受该限制。普通只取槽仍可将同类物品合入光标，前提是能放下整叠。

### 严格交接与重试

Slimefun dev.82 需要引擎提供单格占用查询与跨服档案读写接口，所有后端都要升级配套引擎、动态库与插件。普通单服与 PigeonAuth 直连服仍保留 `[player-sync]` 的 `enabled = false`。跨服设置见 [Slimefun 说明](https://github.com/PigeonMoe/Slimefun/blob/codex/horizon-26.4.1/horizon/README.md)。

升级前正常停服并备份世界、玩家文件、交接记录及 `.hprofile`。已接管玩家的背包变更与个人库存槽位一起写入玩家文件，包括已取空的背包。读取时先用本次交接在玩家文件中的改动，再查同代旧世界记录，最后查原始档案。未交接过的单服玩家仍使用共享的世界记录。**请勿在旧插件上直接打开新版保存的数据**，旧版看不到这些改动。需要回退时恢复同一批完整备份。

服务器自动保存在线玩家时会把鼠标光标上的物品写进同一份玩家存档。重连后，未放下的物品仍在光标上。放下、退回或丢弃后，下次保存会清掉旧记录。关菜单、离线与死亡时仍按原规则返还或掉落。合成栏、机器容器和地面掉落物并不随玩家文件一起保存。仅导入经验等非库存数据时，保留目标服的光标物品和待归还的菜单输入。导入 `inventory` 会用来源库存完整替换它们。

卸载模组后，旧物品在 `PlayerRef::inventory_slots` 中可能不可见。插件要向未列出的格子写入时，用 `player_inventory_slot_empty` 查询实际占用情况，只有 `Some(true)` 表示可以作为空格使用。槽号与库存列表相同，副手为 40。

插件可用 `player_transfer_profile_entries` 读取自己名下的档案改动。在线玩家的物品事务内可通过 `player_update_transfer_profile_entries` 一次替换多个键，失败时应撤销同一事务中的物品操作。每个档案段最多 4,096 项，单个玩家全部档案段的本地改动合计最多 8 MiB 压缩数据和 32 MiB 展开数据。交接时插件应将改动合并进要发送的档案。引擎在发送玩家数据时去掉本服标记，接管新代次时从新的空记录开始。

启用必需插件档案时，整份交接会采用源服的玩家数据。首次暂存前，若目的服已载入该插件的旧记录，插件可在 `player_transfer_profile_stage` 的 `DisplacedPlayerPersisted` 中检查它们。每个插件只能看到自己名下的数据。这个字段仅用于防止覆盖未结清的记录，不会自动合并进新档。部分交接仍通过 `PlayerPersisted` 提供目的服记录。退役后端按回流凭据跳过的旧存档不会重新载入。

玩家文件已提交但角色仍在等待时，返回原服的同一连接重试 `player-confirm` 与重连后请求 `player-profile-resume` 都会核验所需插件档案的交接代次、格式版本、长度和摘要。若校验失败，角色保持等待。保留原始回执和交接记录，核对并恢复同一批次的玩家文件与插件档案，再重试。单独查询历史回执不会激活角色，代理应检查 `currently_placed`。

### 消费、菜单操作与 SDK 兼容性

从 Slimefun dev.68 起，需要包含 `player_item_consume_pre` 的服务端。进食或饮用结束时，插件可以根据玩家此时的档案、权限和研究拒绝消费。拒绝后不会扣减物品、发放容器或添加食物与药水效果。瞬间食用也会触发检查。原有的 `living_entity_use_item_tick` 仍可提前完成使用，`living_entity_use_item_finish` 仍用于完成后的处理。

升级时先备份程序和数据，按插件清单更新引擎和动态库。单独更换标准库无法为旧引擎增加该事件。检查双插件实例时，分别用主手和副手食用带研究的物品，进食中途撤销授权，再恢复授权复试。确认另一名玩家正常使用且没有收到错误的动作或背包更新。

从 Slimefun dev.66 起，需要包含 `menu_input_pre` 的引擎。升级时检查插件 `Cargo.toml` 中的 `package.metadata.horizon.sdk`，并同时更新服务端程序与配套动态库。仅使用起始提交 `915252627` 或 dev.65 交付包中的引擎无法提供该事件。旧插件仍可使用原来的 `container_click`。

服务端在分发背包、容器、工作台和交易等菜单操作前调用新事件。插件可在拖拽的每一步、原版配方放置和 Horizon 配方转移前拒绝操作。拒绝时清空未完成的拖拽，向客户端重发菜单和手持堆叠。关闭窗口和只读配方检查不受影响。

### 领地保护与只读权限

使用 PurtmarsArea `.37` 和 Slimefun dev.84 时，升级引擎和配套动态库后再启用插件。领地插件在启动远古祭坛前检查八个基座的容器权限，也会检查盔甲锻造台的输入发射器和工业矿机的燃料箱。

本次引擎更新修复三种领地事件的处理方式。

- 黏性活塞正常收回且前方为空时，在更换底座和通知邻居之前检查领地权限。拒绝时保留伸展的底座和活塞头。
- 启用物品来源追踪后，发射器仍会依次触发槽位选择与发射检查。拒绝时物品和来源编号留在原槽，正常发射时保留来源槽号。
- 区域线程执行 `execute in` 下的 `spreadplayers` 时，将命令选定的目标维度交给插件检查。领地插件按每名被传送玩家判断起点与终点的传送权限和落点的移动权限。

PurtmarsArea 从 `.36` 起需要包含下列权限接口的引擎。升级前核对两个插件各自的 SDK 基准，同步更换引擎和配套动态库。旧版 `.35` 仍可在新引擎上加载。

- 持有只读游戏宿主的插件可调用 `permission_query_shared`，按 UUID 查询在线玩家或离线设备主。已有的 `permission_query_read` 保持原有签名。自定义策略需通过 `permission_handler_query_read` 回答查询。
- 对只能访问局部世界的事件，在 `permission_gather_level_nodes` 中列出所需的已声明节点。通过 `permission_query_snapshot` 获取当次伤害、点火、施肥、物理触发或耕地践踏的责任人权限。只支持无额外上下文的查询。自定义策略在引擎借出世界前回答，当前操作结束后丢弃结果。内置策略直接使用当次操作的玩家等级。
- 自定义处理器应保持只读查询轻量。一次方块更新可能激活多名玩家脚下的机关，因此需要为当前维度内参与模拟的玩家准备所选节点。不要把不使用的节点加入列表。查询失败、玩家不匹配或没有快照时，领地插件不给予绕过权限，照常检查领地主人、成员及公共规则。

### 拴绳和骑乘保护

本次调整在引擎侧生效，配合 PurtmarsArea `.37` 使用。右击已有拴绳结时，先检查绳结所在位置，再逐只检查被拴的实体。潜行转移拴绳时，未获准转移的实体保留原来的连接。

驾驶载具时，玩家位置通知使用与移动检查相同的起点和终点。小幅移动会累计到触发移动事件，拒绝的移动不会提前发出进出领地通知。坐骑有多层乘客时，按座位顺序逐层检查每一支乘客。

## 迁入的服务端能力

- 存档与物品。全服附件在同一存档的多个维度间共享，事务失败回滚。支持驻留、卸载和持久化区块的只读查询，并在替换前检查权限和区块归属。世界标识兼容维度 `uid.dat`、`data/horizon/world_uuid.dat` 和 Paper 元数据。冲突和损坏会报错，保留原文件。
- 机器与菜单。支持设备放置与拆除、能力查询、槽位和批量库存移动、熔炉酿造、交易、末影箱及工作台。WASM 发送方块能力查询的回调资源，Slimefun 可完成物品接口注册。
- 领地保护。补齐玩家与载具移动、跨维度传送、容器、丢弃与拾取、附魔、红石、生长、邻居更新、投射物、药水和爆炸的事件。骑乘时用按键打开背包也检查坐骑所在方块。领地与 Slimefun 使用新版权限声明和跨插件事件。
- 档案同步。按来源处理 26.2、26.3 和 26.4.1 快照，接入玩家档案采集、预告校验、暂存、交接确认和断线恢复。只保留 Horizon 原生跨服交接和离线数据转换，移除旧服外部 SQL 同步通道。
- 管理。面板按加载状态与 `panel-plugins/*.toml` 显示允许的固定操作，见[服务端文档](server.md)。控制台和 RCON 的所有者执行已解析的管理员模组命令时，默认 WASM 预算为 500 毫秒。普通命令和事件默认 100 毫秒，嵌套调用沿用外层剩余预算。

### 跨区珍珠传送与升级

Slimefun dev.57 请配套升级 Horizon 26.4.1 的引擎程序、动态库、标准库和插件包，保留实例配置、玩家与世界数据。旧版服务端可能在跨区传送前就扣血，并漏掉领地和末影靴的检查。

珍珠落到其他区域时，持有投掷者的区域先派发 `ender_pearl_teleport`，允许调整落点、伤害或取消传送。引擎按最终位置检查 `player_teleport_pre`。取消后不移交玩家，也不扣血。获准后在落地时发出 `ender_pearl` 传送原因，随后按 `ender_pearl_damage` 检查脚部装备。免伤保留传送结果。

### 菜单点击和丢弃

Slimefun dev.59 的配方页按内容显示 3、4 或 6 行。拖拽分堆和窗外丢弃需要同时升级引擎。使用插件提供的实物槽位时，引擎会在松开鼠标后核对光标、各槽内容及容量，整次提交或撤销。拖过按钮不会触发按钮操作。左键点击窗口外丢弃全部光标物品，右键仅丢一件。保护取消、投掷取消和实体生成拒绝都会撤销扣减。

同一批数据中的点击会在关闭窗口前结算。插件的背包提供器在打开菜单的事件结束后仍以注册插件的身份访问档案。潜行状态以点击当时收到的按键为准，随后松开按键不会改变这次交互。

从 dev.56 开始，手动丢弃会检查领地权限和实体生成许可。

实物槽由插件判断是否允许 Q 或 Ctrl+Q。插件在最外层事务内从实际库存精确取出物品，再调用 `player.drop_stack(host, stack, true)`。收到拒绝时应中止整个事务。即使有监听器请求返还，也不要额外补发物品。引擎在菜单写入校验后询问掉落物能否加入世界，否决时回滚原槽。需要更新显示或持久化缓存的插件应在事务关闭后重读库存。

## 从源码复现

引擎使用 `Horizon` 分支，两个插件使用各自的 `codex/horizon-26.4.1` 分支。将 `HORIZON`、`SLIMEFUN`、`PURTMARSAREA` 设为各自仓库根目录的绝对路径，`WORK` 指向新的构建目录。引擎需包含两个插件的 `horizon/Cargo.toml` 中 `package.metadata.horizon.sdk` 指定的提交，并通过实际加载检查。先准备引擎 `tools/ci/rust-version` 指定的工具链、`rust-src`、`wasm32-unknown-unknown` 以及 Python 3.11 或以上版本。

```sh
export RUSTUP_TOOLCHAIN="$(cat "$HORIZON/tools/ci/rust-version")"
export PATH="$(rustup run "$RUSTUP_TOOLCHAIN" rustc --print sysroot)/bin:$PATH"
(cd "$SLIMEFUN" && ./horizon/build.sh "$HORIZON" test)
(cd "$PURTMARSAREA" && python3 scripts/check_horizon_sdk.py "$HORIZON" --locked --test)
(cd "$SLIMEFUN" && ./horizon/build.sh "$HORIZON" build)
(cd "$PURTMARSAREA" && python3 scripts/package_horizon.py "$HORIZON")
```

以下测试用实际 WASM 包和模拟宿主检查命令、研究、档案交接、权限、载具保护、爆炸、跨界事件和领地存档重载。单插件检查只设置相应的包路径和标准库，取消另一个插件的环境变量。

```sh
cd "$HORIZON"
export HORIZON_SLIMEFUN_HMOD="$SLIMEFUN/horizon/target/horizon-mod/slimefun.hmod"
export HORIZON_WASM_STD="$SLIMEFUN/horizon/target/horizon-mod/horizon-wasm-std.wasm"
export HORIZON_PURTMARSAREA_HMOD="$PURTMARSAREA/horizon/target/horizon-mod/purtmarsarea.hmod"
cmp "$HORIZON_WASM_STD" "$PURTMARSAREA/horizon/target/horizon-mod/horizon-wasm-std.wasm"
cargo test --locked -p horizon-mod-wasm --features runtime-fixture --test pigeon_slimefun
```

构建完整服务端交付目录时，从干净的引擎提交构建专用服务端 SDK。打包工具验证双 WASM 和默认单插件的加载情况。该过程不启动游戏。

```sh
cd "$HORIZON"
mkdir -p "$WORK"
python3 tools/prebuilt_game.py build "$WORK/server-sdk" --server
cargo build --release --locked -p horizon-server -p horizon-prepare
python3 tools/pigeonmoe_bundle.py --public --sdk "$WORK/server-sdk" \
  --slimefun "$SLIMEFUN/horizon" --purtmarsarea "$PURTMARSAREA/horizon" \
  --supervisor "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-server" \
  --prepare "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-prepare" "$WORK/candidate"
(cd "$WORK/candidate" && shasum -a 256 -c SHA256SUMS)
```

`--public` 保留资源准备工具、启动脚本、插件条目及 `setup-panel.py`。使用该参数时，打包器拒绝接收私有认证程序或认证仓库。独立正版服务器只需配置面板域名，配置步骤见[HTTPS 面板说明](pigeonauth.md#选择服务包)。生成的面板密钥和站点配置只保存在部署实例内。发布服务包前请从源码重新打包，不要分发已启动的实例。

## 打包独立认证服务

在同一主机取得与目标架构一致的 PigeonAuth 0.1.7 源码。将 `PIGEONAUTH` 设置为本地 PigeonAuth 仓库的绝对路径。下面的命令生成新的候选目录，面板只监听本机，游戏端口 25567、面板端口 18133。不会读取现网密钥、下载游戏或改动其他实例。

```sh
cd "$HORIZON"
cargo build --release --locked --manifest-path "$PIGEONAUTH/Cargo.toml" --target-dir "$WORK/auth-target"
python3 tools/pigeonmoe_bundle.py --sdk "$WORK/server-sdk" \
  --slimefun "$SLIMEFUN/horizon" --purtmarsarea "$PURTMARSAREA/horizon" \
  --supervisor "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-server" \
  --prepare "${CARGO_TARGET_DIR:-$HORIZON/target}/release/horizon-prepare" \
  --pigeonauth "$PIGEONAUTH" --pigeonauth-bin "$WORK/auth-target/release/pigeon-auth" \
  "$WORK/services"
python3 -B tools/pigeonmoe/probe_auth.py "$WORK/services/run-service.sh"
python3 -B tools/pigeonmoe/probe_services.py "$WORK/services"
(cd "$WORK/services" && shasum -a 256 -c SHA256SUMS)
```

这两个探针仅使用隔离的临时目录。前者在随机回环端口上测试独立认证进程和临时 SQLite 库。后者检查 17 种合法和错误配置，验证预检不会写入世界、游戏设置或 EULA。发布前应按[认证与面板说明](pigeonauth.md)分别准备运行参数。

资源工具 `prepare-resources.py` 只用于独立目录。使用 `--check-tools` 核对工具，`--import-prepared DIR` 导入已有资源，或 `--installed MINECRAFT_DIR SERVER_JAR` 配合 JDK 25 准备自己的正式版文件。macOS 主机也可在已解锁的本机用户会话中使用 `--launcher`。该操作在临时目录中创建专用的开发版准备环境，使用已安装的 Horizon 启动器验证正版所有权并下载，临时目录在退出时清理。启动器决定能否读取登录凭据。成功后使用 `--check` 和 `./run-service.sh preflight` 检查候选实例。工具不接受 EULA 或启动游戏。

## 交付与验证边界

默认只加载 Slimefun。无需领地时可省略 `--purtmarsarea` 和相应构建步骤。

带领地包的实例先停服，备份配置、旧插件、玩家档案和世界。若有旧版领地，在整合包根目录运行 `python3 optional/purtmarsarea/migrate_wasm_data.py "$INSTANCE" --world world`，按实际更换存档目录，旧路径可用 `--source` 指定。核实 `horizon-mod-data/purtmarsarea/areas.yml` 后停用旧版原生领地。将 `optional/purtmarsarea/instance/` 合并到 `instance/`，把 `optional/purtmarsarea/horizon-mods.txt` 的开关合并到实例同名文件，保留其余开关。执行 `./run-service.sh preflight` 核查包、标准库和迁移状态，启用后用 `/pa status` 检查领地数量。预检无法代替游戏内的权限检查。

后台检查覆盖编译、包校验、插件注册、登录协议、浏览器会话和模拟行为。资源依赖的 `daily` 用例在 `tools/ci/ignored-tests/` 登记。使用 `horizon-server --dir DIR preflight` 可只读检查旧实例。生产切换前另行核对资源版本、额外插件、玩家档案及完整回滚备份。

在 Slimefun 的 `codex/horizon-26.4.1` 分支可使用 `horizon/tools/check-worlds.py` 复跑插件相关的世界测试。资源目录须包含 26.4.1 的 `horizon-resources.json`，存档版本为 5141。将 `HORIZON_TEST_RESOURCES` 指向该目录后运行以下命令。

```sh
python3 "$SLIMEFUN/horizon/tools/check-worlds.py" --engine "$HORIZON" --suite pearls
python3 "$SLIMEFUN/horizon/tools/check-worlds.py" --engine "$HORIZON" --suite plugins
python3 "$SLIMEFUN/horizon/tools/check-worlds.py" --engine "$HORIZON" --suite regions
python3 "$SLIMEFUN/horizon/tools/check-worlds.py" --engine "$HORIZON" --suite auth
```

另在 `56aab962b` 的 macOS arm64 交付包上用协议 779 自动化客户端验证了登录、重连、指南和便携垃圾桶。测试使用本机白名单临时服。本分支新增[临时服联机检查](pigeonauth.md#隔离联机验收)，可用新包验证登录、空背包隔离、重启、WASM 菜单和本机 HTTPS 面板。真人客户端和公网部署尚未验证。
