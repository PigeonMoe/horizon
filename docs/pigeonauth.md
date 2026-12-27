# PigeonAuth 与 HTTPS 面板

此文适用于本分支的 Horizon 26.4.1 专用服务端。默认只启用 Slimefun。PigeonAuth 是独立进程，面板属于服务管理程序。二者都不占用游戏插件名额。

## 选择服务包

公开包提供独立正版入口、服务管理程序和 HTTPS 面板配置。它不含私有认证程序与账号库。仅使用公开包时，省略下文的 `--offline-host` 和 `./run-service.sh auth`。首次配置面板可单独运行以下命令。

```sh
python3 setup-panel.py --panel-host panel.example.org
```

需要混合登录时，优先使用带认证程序的完整包。也可以在首次配置前，用有访问权限的账号从 PigeonAuth 0.1.7 发布页下载对应平台程序并核对摘要。在公开包中创建 `auth/`，把可执行程序安装为 `auth/pigeon-auth`，把 `panel-plugins/pigeonauth.toml` 放到 `instance/panel-plugins/`。保留原包的 `SHA256SUMS`，单独记录新增程序与面板条目的来源。配置前先完成此步骤。

## 部署前检查

```sh
./run-service.sh preflight
```

服务包内的示例实例默认只监听 127.0.0.1，游戏端口 25567，面板端口 18133，开启白名单。脚本默认读取包内 `instance/`，用 `HORIZON_SERVER_DIR` 指向另一份实例目录。也可通过 `runtime/horizon-server --dir DIR preflight` 直接检查已注入环境变量的配置。该命令只读取配置、程序路径和游戏资源清单，不运行引擎，不写入存档，不接受 EULA。若资源未准备或版本不匹配，返回非零退出码。JSON 中的认证标志只表示配置校验通过。连通性、真实会话和代理证书需要分别核对。

Minecraft 26.3 的资源目录不能用于 26.4.1。使用本人持有的 Java 版资源，参考[主机文档](hosting.md)。保留 26.3 整套备份。在世界副本上确认新版的玩家身份、档案和保护范围后，再安排停服切换。升级过的世界不要交给旧版本回读。

## 混合登录新实例配置

在一份未启动过的服务包中操作。准备 Python 3.11 或更新版本和本人的 26.4.1 游戏资源。先检查包内的 `SHA256SUMS`。替换下面两个域名，离线入口、正版入口和 Panel 分别使用不同的主机名。

```sh
python3 prepare-resources.py --import-prepared /path/to/prepared/26.4.1
python3 setup-panel.py --panel-host panel.example.org --offline-host offline.example.org
./run-service.sh preflight
```

`setup-panel.py` 只改本地文件。它检查面板仍在回环地址、`public_url` 为空并且没有同名密钥文件。成功后会写入面板的 HTTPS 来源以及以下文件。只配置面板时省略 `--offline-host`，不会创建后两项。

| 实例目录中的文件 | 用途 |
| --- | --- |
| `Caddyfile.panel` | 同机 Caddy 的独立站点配置，转发到本机面板 |
| `.panel-access-key` | 管理员在 HTTPS 登录页输入的访问密钥 |
| `.pigeonauth-key` | Horizon 和独立认证服务之间的密钥，不能用于登录面板 |
| `.pigeonauth-host` | 玩家在客户端填写的离线入口域名 |

两把密钥分别随机生成，文件权限为 0600。仅在受信任的终端或密码管理器中读取面板密钥。不要将密钥贴在命令、链接、仓库或日志中。显式设置环境变量时，变量优先于上述文件。预检会拒绝复用同一把密钥。若配置已有密钥的旧实例，请先停服备份，再按下文逐项设置，保留原账号库。

准备上线时，将面板的 DNS 指向运行 Caddy 的主机，保留面板与认证端口的回环绑定。在同机 Caddy 的配置中引入生成的站点文件，确保 Caddy 用户只能读到该站点文件，无需授予其读取密钥或整个实例目录的权限。可将站点文件单独复制到 Caddy 配置目录。使用 `caddy validate --config /path/to/Caddyfile --adapter caddyfile` 校验合并后的配置，再按主机的服务管理流程启用站点。公网证书所需的 DNS、80 和 443 端口见 [Caddy 自动 HTTPS 文档](https://caddyserver.com/docs/automatic-https)。保留 [HTTP 反向代理](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy) 的外部主机名。工具不会修改 DNS、防火墙、系统代理或已运行的服务。

确认本人已阅读并接受适用的 Minecraft EULA，完成白名单和游戏监听设置，再分别运行 `./run-service.sh auth` 和 `./run-service.sh server`。仅启用面板时只启动后者。游戏端口默认仍只接受本机连接。混合登录时，两个游戏域名都应直连同一游戏端口，玩家连接时携带的主机名区分入口。不要经面板站点转发游戏连接。

若要撤销面板的公开入口，先停用对应的代理站点、停止管理程序，再恢复空的 `public_url` 并撤下 `.panel-access-key` 和面板密钥环境变量。重启后用一次性本地链接检查。保留 PigeonAuth 的文件和账号库。更换面板密钥时只轮换 `.panel-access-key`，确保文件属主和权限正确，重启管理程序使旧会话失效。

## 认证服务

1. 使用本分支引擎和 [PigeonAuth 0.1.7](https://github.com/PigeonMoe/PigeonAuth/commit/4a66abf3656cb7e7e6beab785eaf91e5e58e46b6)，同机运行。正式服与测试服分开设置端口、账号库和密钥。同机的旧实例已占用默认端口时，在认证、预检和服务端三个入口中使用一致的空闲端口，例如 `PIGEONAUTH_BIND=127.0.0.1:38723`。显式指定的 `HORIZON_PIGEONAUTH_URL` 也应匹配。不要让两套进程同时操作同一份数据库。迁移账号库时使用一致的 SQLite 备份并保留权限，不要只拷贝正在写入的主文件。
2. 认证进程配置 `PIGEONAUTH_BIND=127.0.0.1:38721`、`PIGEONAUTH_DATABASE` 和 `HORIZON_PIGEONAUTH_KEY`。后者由服务管理器注入两边，至少 32 个无空格的可打印 ASCII 字符。包内脚本也可读取实例目录中由运行用户拥有、权限为 0600 或 0400 的 `.pigeonauth-key`。勿提交或打印实际密钥。
3. 管理程序配置 `HORIZON_PIGEONAUTH_URL=http://127.0.0.1:38721` 和 `HORIZON_PIGEONAUTH_OFFLINE_HOST=offline.example.com`。替换为实际的独立 DNS 主机名。保持 `[server] online_mode = true`，关闭内置代理和跨服交接，实例目录中不要放 `forwarding.secret`。缺项、代理转发或非回环认证地址会阻止启动。三个 `HORIZON_PIGEONAUTH_*` 变量均未设置时沿用普通登录。
4. 包内脚本的 `auth` 和 `server` 子命令分别供两个进程管理项使用。先准备认证服务，再启动游戏进程。脚本不写入配置或自动接受 EULA。提供的 `instance/panel-plugins/pigeonauth.toml` 只展示状态，不提供密码管理命令。旧服务不提供 `/v1/status` 时显示空版本，认证仍按 `/v1/auth` 的结果处理。

如果这台主机需通过 HTTP 代理访问官方 Minecraft 服务，可在客户端和服务端进程的环境中设置 `HTTPS_PROXY=http://127.0.0.1:端口`。官方 HTTPS 请求遵循 `NO_PROXY`，连接仍验证目标站点的 TLS 证书。本机认证进程使用独立的环回地址。

## 玩家流程

正版入口使用 Mojang 的会话校验。正版玩家可跳过首次离线密码设置。只有与配置主机名匹配的入口才会进入密码流程。离线入口采用 26.4.1 加密连接，新玩家注册后还需单独登录。密码必须为 10 至 64 个字符且不能包含控制字符。身份沿用 PigeonAuth 账号库，离线注册有独立 UUID，历史未验证的用户档案需要先确认归属。

离线登录时，每条连接先进入独立的临时场景。客户端显示失明效果，背包 46 格和鼠标光标均为空。位置固定，移动会被纠正。服务端不创建世界角色，不装载玩家存档或区块，也不会把挖掘、攻击、物品操作和命令传给游戏。其他玩家无法攻击等待中的玩家。登录成功且客户端确认重新配置后，才进入正式准入流程。正式角色沿用自己的物品和状态效果，等待时调整的语言和视距也会保留。

客户端需要支持 26.4.1 的对话框和重新配置。服务端声明了模组通道时，等待室会在首次配置阶段询问客户端的通道需求。原版客户端可以忽略询问。对于回应询问的客户端，等待室只确认客户端必需且双方名称、阶段、方向和版本一致的模组通道。缺失或不匹配的必需通道仍可能使客户端在显示登录框前断开。

等待室不处理模组业务消息，也不提供世界和玩家数据。登录成功后，双方会重新协商正式游戏使用的完整通道清单。

离线注册和登录分别允许最多 5 次提交。从首次配置到退出临时场景共用最多 60 秒。即使第 5 次才注册成功，也必须在剩余时间内重新输入密码登录。认证进程还会限制同一 IP 和玩家名的提交总数，达到限制时可能提前断开。等待输入时服务端每 15 秒检查连接，心跳和注册成功都不会延长时限。

正版玩家通过会话校验后直接进入游戏。Horizon 在后台登记 UUID 和当前名字，等客户端加载世界、认证进程确认尚无离线密码后才提示设置。认证进程暂时不可用时，加载世界后每 5 秒重试一次，最多快速重试 4 次。此后在线期间每隔 60 至 89 秒重试，按 UUID 错开。每个连接最多有一个查询在途，每个服务端配置最多同时查询 4 个玩家。没有空位时，等待 1 至 5 秒后再试，不扣除快速重试次数。断开连接后，迟到的响应不会给重连的玩家弹窗。

提交离线密码时，认证服务暂时不可用或繁忙会重新显示空白输入框，仍可以关闭。旧名和仅在离线入口经 Mojang 确认过的正版名都会保留。名称查询不会授予设置密码的权限。首次设置仅接受最近一次正版会话确认的名称和 UUID。正版改名后密码跟随 UUID，旧名称后来被另一正版玩家取得时需用新持有者自己的密码。旧窗口或改名前发出的迟到查询不能覆盖新绑定。

PigeonAuth 0.1.7 启动时为旧数据库补充 `profile_bindings`，保留玩家、口令哈希和历史名称。每次离线连接、注册和验证都会重新查验名称归属。可复用连接，查询结果逐次更新。官方查询失败时保持隔离或拒绝准入，请检查认证进程的诊断日志后重试。

混合模式不强制安全聊天，因为离线玩家没有 Mojang 签发的聊天密钥。只启用此模式才有该变化。其他兼容客户端可能直接显示输入，建议使用本站专用密码。服务端插件无需在客户端安装。只有按本分支编译的客户端包含密码遮蔽和输入法隐藏改动。不要向聊天或控制台发送密码。

## HTTPS 面板

```toml
[panel]
bind = "127.0.0.1:18133"
allow_public = false
public_url = "https://panel.example.org"
```

使用专属域名替换示例，并由同机受信的反向代理终止 TLS。代理只把该域名转到面板回环端口，保留外部 `Host`（含非默认端口）和浏览器 `Origin`。管理 API 不经过此公网代理。域名、证书和代理都由部署方管理。代理禁用请求体、密钥和会话日志。每套实例使用独立域名。

管理程序读取 `HORIZON_PANEL_ACCESS_KEY`，或由脚本读取实例内的 `.panel-access-key`。该密钥需独立生成，长度 32 至 128 个无空格可打印 ASCII 字符，权限同上。通过 HTTPS 提交密钥，成功后使用有效期最长 12 小时的 Secure、HttpOnly、SameSite=Strict Cookie。退出立即失效。密钥不写入 URL、配置文件、游戏进程或浏览器存储。

`public_url` 留空时仍是私有面板，通过 `horizon-server panel` 获取有效期 10 分钟的一次性链接。带有 `.panel-access-key` 文件并不会自动打开 HTTPS。切换模式或轮换密钥需要重启管理程序。

在面板的 Plugins 页可查看 PigeonAuth 最近一次查询到的版本。显示 “Service status unavailable” 时，可能是刚启动、服务未响应或认证密钥不匹配。请检查独立进程及两边配置。面板不读取账户数据，也没有设置密码的入口。安装两款插件的配套条目后，可在页面上查看 Slimefun 的状态、版本和当前生效的网络及机器配置，也可查看 PurtmarsArea 的领地上限、粒子设置、拦截计数和爆炸记录。修改领地配置文件后，可在页面上确认执行重载。

### 加入其他插件的管理条目

将 UTF-8 TOML 放到 `instance/panel-plugins/<插件ID>.toml`。例如，某个已加载的 `example` 插件提供 `example status` 命令时，可在 `example.toml` 写入以下内容。

```toml
title = "示例插件"
description = "查看本实例中的运行状态"

[[actions]]
id = "status"
label = "查看状态"
command = "example status"
```

只安装可信且经过审阅的条目，操作以控制台权限执行。每个插件最多 16 项，插件 ID 和操作 ID 由 1 至 64 个小写英文字母、数字和下划线组成。操作 ID 不能重复，命令首词须匹配插件 ID。浏览器只提交两个 ID。确认前可以取消，执行期间按钮暂时禁用。管理程序会再次检查加载清单及磁盘中的固定命令。旧卡片的 `[config]` 字段不开放文件读写。安装后刷新 Plugins 页核对实际版本和操作。

## 验证范围

使用 `cargo test --locked --no-default-features -p horizon-client-lib --lib lan::pigeon_auth` 验证登录状态机。将 `HORIZON_TEST_RESOURCES` 指向已准备好的 26.4.1 资源目录，并在命令末尾追加 `-- --include-ignored --test-threads=1`，可以用 Horizon 客户端网络层测试注册、登录、重新配置和正式准入。测试通过回环连接使用模拟认证服务，未覆盖真实正版账号和图形界面。

使用 `cargo test --locked -p horizon-server --lib panel:: -- --include-ignored --skip isolated_browser_fixture` 验证两种面板模式。安装 Playwright、Chromium 和 OpenSSL 后可运行 `node tools/pigeonmoe/test_panel.cjs <horizon-server库测试程序>`，通过临时 HTTPS 代理测试页面。可追加一个包含三份面板 TOML 的目录，验证真实管理卡。浏览器测试用本机模拟引擎控制连接检查命令的取消、确认与返回结果。以上均不需要启动 Minecraft。

### 隔离联机验收

以下检查**会启动临时游戏服**，只在获准后执行。使用干净的完整服务包、为测试服准备好的资源和已由本人接受的 `eula.txt`。测试会向官方资料服务发送随机测试名。可移除 `--caddy` 跳过浏览器部分，或追加 `--regions` 验证分区配置。运行浏览器检查需安装 Node.js、Playwright、Chromium 和 OpenSSL，使用本机临时证书。

```sh
cargo build --locked -p horizon-protocol --example pigeon_loopback
python3 tools/pigeonmoe/check_loopback.py --bundle "$WORK/services" \
  --client "${CARGO_TARGET_DIR:-target}/debug/examples/pigeon_loopback" \
  --resources "$HORIZON_TEST_RESOURCES" --accepted-eula /path/to/test/eula.txt \
  --caddy /path/to/caddy
```

用 `--plugins slimefun` 检查只启用远古工艺的默认配置，用 `--plugins purtmarsarea` 检查单独加载领地插件。省略 `--plugins` 时，两款插件共用同一份标准库。

额外传入 `--multiplayer` 检查双账号协作。两个普通玩家从独立登录窗口进入同一个临时平坦世界。测试向随机角色发放测试核心、方块和研究权限，检查主副手指南、领地管理、原版领地传送菜单、成员授权、撤权以及跨界祭坛。祭坛西侧的基座位于领地内。访客在拒绝后应可使用原有八份材料和同一件催化剂完成仪式，并在服务器重启后保留一件空白符文。此模式只能在两款插件均已加载时使用。

脚本在临时目录生成测试实例，在回环端口启动各进程。检查 Panel 登录、操作与退出，以及等候室、注册、错误密码、登录、实际指南菜单、领地帮助和重启后大小写变化的重连。首次准入遇到上游暂时不可用时，客户端最多额外重连一次。退出时停止服务并删除临时副本，不改动输入目录。真实正版会话、生产旧档与公网证书需另外验收。
