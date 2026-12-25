# PigeonAuth 与 HTTPS 面板

此文适用于本分支的 Horizon 26.4.1 专用服务端。默认只启用 Slimefun。PigeonAuth 是独立进程，面板属于服务管理程序。二者都不占用游戏插件名额。

## 部署前检查

```sh
./run-service.sh preflight
```

服务包内的示例实例默认只监听 127.0.0.1，游戏端口 25567，面板端口 18133，开启白名单。脚本默认读取包内 `instance/`，用 `HORIZON_SERVER_DIR` 指向另一份实例目录。也可通过 `runtime/horizon-server --dir DIR preflight` 直接检查已注入环境变量的配置。该命令只读取配置、程序路径和游戏资源清单，不运行引擎，不写入存档，不接受 EULA。若资源未准备或版本不匹配，返回非零退出码。JSON 中的认证标志只表示配置校验通过。连通性、真实会话和代理证书需要分别核对。

Minecraft 26.3 的资源目录不能用于 26.4.1。使用本人持有的 Java 版资源，参考[主机文档](hosting.md)。保留 26.3 整套备份。在世界副本上确认新版的玩家身份、档案和保护范围后，再安排停服切换。升级过的世界不要交给旧版本回读。

## 认证服务

1. 使用本分支引擎和 [PigeonAuth 0.1.5](https://github.com/PigeonMoe/PigeonAuth/commit/514738946305f251bd63fe3e4d6024b776afcd1f)，同机运行。正式服与测试服分开设置端口、账号库和密钥。同机的旧实例已占用默认端口时，在认证、预检和服务端三个入口中使用一致的空闲端口，例如 `PIGEONAUTH_BIND=127.0.0.1:38723`。显式指定的 `HORIZON_PIGEONAUTH_URL` 也应匹配。不要让两套进程同时操作同一份数据库。迁移账号库时使用一致的 SQLite 备份并保留权限，不要只拷贝正在写入的主文件。
2. 认证进程配置 `PIGEONAUTH_BIND=127.0.0.1:38721`、`PIGEONAUTH_DATABASE` 和 `HORIZON_PIGEONAUTH_KEY`。后者由服务管理器注入两边，至少 32 个无空格的可打印 ASCII 字符。包内脚本也可读取实例目录中由运行用户拥有、权限为 0600 或 0400 的 `.pigeonauth-key`。勿提交或打印实际密钥。
3. 管理程序配置 `HORIZON_PIGEONAUTH_URL=http://127.0.0.1:38721` 和 `HORIZON_PIGEONAUTH_OFFLINE_HOST=offline.example.com`。替换为实际的独立 DNS 主机名。保持 `[server] online_mode = true`，关闭内置代理和跨服交接，实例目录中不要放 `forwarding.secret`。缺项、代理转发或非回环认证地址会阻止启动。三个 `HORIZON_PIGEONAUTH_*` 变量均未设置时沿用普通登录。
4. 包内脚本的 `auth` 和 `server` 子命令分别供两个进程管理项使用。先准备认证服务，再启动游戏进程。脚本不写入配置或自动接受 EULA。提供的 `instance/panel-plugins/pigeonauth.toml` 只展示状态，不提供密码管理命令。旧服务不提供 `/v1/status` 时显示空版本，认证仍按 `/v1/auth` 的结果处理。

如果这台主机需通过 HTTP 代理访问官方 Minecraft 服务，可在客户端和服务端进程的环境中设置 `HTTPS_PROXY=http://127.0.0.1:端口`。官方 HTTPS 请求遵循 `NO_PROXY`，连接仍验证目标站点的 TLS 证书。本机认证进程使用独立的环回地址。

## 玩家流程

正版入口使用 Mojang 的会话校验。正版玩家可跳过首次离线密码设置。只有与配置主机名匹配的入口才会进入密码流程。离线入口采用 26.4.1 加密连接，玩家在配置阶段完成注册后还需登录，未通过前不会占用已认证玩家的位置、装载玩家数据或进入世界。密码必须为 10 至 64 个字符且不能包含控制字符。该流程要求客户端支持对应协议的对话框。身份沿用 PigeonAuth 账号库，离线注册有独立 UUID，历史未验证的用户档案需要先确认归属。

离线注册和登录分别允许最多 5 次提交，共用 60 秒输入时限。即使第 5 次才注册成功，也必须在剩余时间内重新输入密码登录。认证进程还会限制同一 IP 和玩家名的提交总数，达到限制时可能提前断开。服务端每 15 秒检查连接，心跳和注册成功都不会延长时限。

正版玩家通过会话校验后直接进入游戏。Horizon 在后台登记 UUID 和当前名字，等客户端加载世界、认证进程确认尚无离线密码后才提示设置。认证进程暂时不可用时，加载世界后每 5 秒重试一次，最多快速重试 4 次。此后在线期间每隔 60 至 89 秒重试，按 UUID 错开。每个连接最多有一个查询在途，每个服务端配置最多同时查询 4 个玩家。没有空位时，等待 1 至 5 秒后再试，不扣除快速重试次数。断开连接后，迟到的响应不会给重连的玩家弹窗。

提交离线密码时，认证服务暂时不可用或繁忙会重新显示空白输入框，仍可以关闭。旧名和仅在离线入口经 Mojang 确认过的正版名都会保留。名称查询不会授予设置密码的权限。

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

在面板的 Plugins 页可查看 PigeonAuth 最近一次查询到的版本。显示 “Service status unavailable” 时，可能是刚启动、服务未响应或认证密钥不匹配。请检查独立进程及两边配置。面板不读取账户数据，也没有设置密码的入口。若安装了对应卡片，可以查看 Slimefun 的状态和版本、PurtmarsArea 的保护记录，并在确认后执行相应操作。

## 验证范围

使用 `cargo test --locked --no-default-features -p horizon-client-lib --lib lan::pigeon_auth` 验证登录状态机。使用 `cargo test --locked -p horizon-server --lib panel:: -- --include-ignored --skip isolated_browser_fixture` 验证两种面板模式。安装 Playwright、Chromium 和 OpenSSL 后可运行 `node tools/pigeonmoe/test_panel.cjs <horizon-server库测试程序>`，通过临时 HTTPS 代理测试页面。可追加一个包含三份面板 TOML 的目录，验证真实管理卡。浏览器测试用本机模拟引擎控制连接检查命令的取消、确认与返回结果。以上均不需要启动 Minecraft。
