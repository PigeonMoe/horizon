# PigeonMoe Horizon 26.4.1 迁移记录

2026-12-20，分支 `codex/horizon-26.4.1`。目前可继续开发，两个插件仍无法在新 SDK 下构建。旧版发布配置保留在 `50888ff47`。本文的测试都在后台完成，未启动客户端或服务端，未接触线上存档。

## 版本与迁移方式

| 仓库 | 对照版本 | 本轮代码提交 |
| --- | --- | --- |
| Horizon | [官方 26.4.1](https://github.com/horizon-rust/horizon/commit/c2fa48c53ba54f2202b08cdba0fbcaf7ced29711) 与 [PigeonMoe 26.3](https://github.com/PigeonMoe/horizon/commit/50888ff4785835889760a3e904dacd22310e9121) | `0a034e3c0`、`b050d19ce` |
| Slimefun | `Horizon` 分支 `76ae29ad8` | `864cf4bd4`、`c0e5238b4`、`ff52dc1a4`、`f3c273825` |
| PurtmarsArea | `Horizon` 分支 `7bd2be0` | `883dacd` |

官方与 PigeonMoe 分支分别有 4,521 和 278 个独有提交。试合并出现 226 个文件冲突，已撤销。当前从官方版本逐项移入 PigeonMoe 的功能，旧分支继续作为行为对照。尚未完成原分支全部改动的迁移，尤其要复核登录验证、跨服档案同步和原有面板功能。

## 已迁入及验证范围

- 服务端管理面板根据已加载的插件和 `panel-plugins/*.toml` 显示固定操作。执行前检查会话、插件加载状态及配置的命令。Slimefun 和 PurtmarsArea 的面板配置分别识别出 1 个与 4 个操作。详见 [服务端文档](server.md)。
- 跨插件的同步取消、结果编辑、整批有序通知和延迟事件队列已迁入。各区域在同一世界会话共享队列，容量 128，每个全局刻最多取 32 条。详见 [加载阶段](modding/src/concepts/load-phases.md)。
- SDK 补入方块阻挡移动和重力属性、物品查找、计时、数字格式与日志接口。Slimefun 的电梯、GPS 和研究提示在 26.4 预检时依次写入时间、副标题和主标题。测试替身同步支持配置文件删除和方块属性遍历。
- 世界 UUID 读取兼容维度目录下的 `uid.dat`、`data/horizon/world_uuid.dat` 与 Paper 的 `data/paper/metadata.dat`。仅主世界继承根目录 `uid.dat`。遇到冲突或损坏时记录错误并返回不可用，保留原文件。仅使用临时目录验证，真实存档迁移和读取开销仍待验证。

## 回归和编译诊断

旧 SDK 上 Slimefun 606 项测试、导入工具 25 项测试和 PurtmarsArea 76 项测试通过。以下数字是不同编译目标报告的错误条数，同一缺失接口会在多处重复报错。不得相加或折算为完成率。

| 编译目标 | 旧插件直接使用官方 26.4.1 | 本轮引擎和插件 |
| --- | ---: | ---: |
| Slimefun 插件库 | 425 | 363 |
| Slimefun 测试目标 | 248 | 217 |
| PurtmarsArea 测试目标 | 120 | 114 |

新版已通过 SDK 生成器 195 项、接口类型库 468 项、跨插件分发及诊断 2 项、世界标识与生命周期 16 项、面板与管理接口 18 项。所选测试中另有 60 项被标记为跳过。WASM 样例通过 `wasm32-unknown-unknown` 编译检查。以上验证未包含真实世界内的 WASM 与原生插件联动。

在各自迁移分支的仓库根目录单独执行对应命令。将 `HORIZON` 设为此引擎检出目录的绝对路径。当前三条插件预检都预期因缺失接口返回非零，使用临时副本保留发布用版本锁定。

```sh
# Slimefun
./horizon/build.sh "$HORIZON" probe-lib --sdk-26-4
./horizon/build.sh "$HORIZON" probe --sdk-26-4

# PurtmarsArea
python3 scripts/check_horizon_sdk.py "$HORIZON"

# Horizon
cargo test --locked -p horizon-mod-api-gen -p horizon-mod-vocab --lib
cargo test --locked -p horizon-mod-api --features testing --test server_mod_events --test slimefun_diagnostics
cargo test --locked --no-default-features -p horizon-client --lib -- game::native_level_uid:: game::native_lifecycle::
cargo test --locked -p horizon-server --lib -- --include-ignored panel:: admin::
```

## 下一批改动顺序

1. 对照旧分支 `872cf3027` 恢复 `Holder::Server` 的跨维度存档、事务回滚和序列化。以同服跨维度读写、重载、失败回滚和不同存档隔离为验收条件。按维度分开的 `Holder::Level` 不能代替全服存储。
2. 对照 `8c67ff384`、`aa2d9b514` 恢复未驻留区块及方块实体的只读附件。核对四类机器的物品能力查询，在只读阶段判断是否提供处理器，确认查询没有触发区块加载和库存修改。
3. 对照 `b0e6cba4c`、`5516ee5b9`、`dc7ff6518` 恢复命名权限、货运检查和保护事件。Slimefun 和 PurtmarsArea 各缺 33 和 28 个 Hooks 方法，共同缺失 `block_dispense_pre`、`block_trigger_entity_pre` 与 `player_leash_change_pre`。验证拒绝操作后物品、方块和载具位置保持不变。
4. 核对跨服档案预告、登录、传送、冷区块和爆炸逻辑。待两插件编译与回归通过后再同步 SDK 提交和锁文件，按目标系统及架构构建原生插件，配套生成 WASM 标准库。先用隔离的存档副本进行后台联调。
