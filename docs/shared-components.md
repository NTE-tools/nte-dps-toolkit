# DPS Toolkit 与 Calc 的四个共用组件

## 发布者只维护一份记录

1. 在 UETools 的 `tools/package_toolkit.py` 中，只改行为有变化的 DLL 对应的 `COMPONENTS` 版本及能力。版本用 `6.正式序号.开发序号`，开发递增末段，正式发布递增中段并将末段归零。不加第四段区分作者。分支出现同号不同功能时，先合并再递增；不能按作者、哈希或 SemVer 的 `+构建标识` 判定谁更新。
2. UETools 完整的 `Release|x64` 解决方案构建在保护后生成 `game/.nte-shared-market.json`，Toolkit ZIP 也带此文件。只构建单个项目时，从 UETools 根目录运行 `python tools/package_toolkit.py --manifest-only`。脚本核对保护回执，读取最终文件大小、SHA-256 和 Git HEAD。HEAD 不包含未提交改动，正式交付应在干净检出上构建。
3. 按原命令运行 DPS [市场发布脚本](../scripts/build_mod_market_release.py)。缺清单或任一记录不匹配即停止。发布机照旧签整个 `payload.json`，其中已包含 `shared_components`。无需单独上传可信列表或增加新的密钥。市场下载包的日期和摘要不是 DLL 版本。
4. Calc 随自己的发行包携带同一份清单与对应 DLL，沿用发行校验；两端无需同时发布。游戏目录的清单用于比较版本和核对文件，不替代市场验签或发行包校验。

| 市场项 | 固定路径 |
| --- | --- |
| nte-host | d3d12.dll |
| nte_plugincombat | plugins/NTE_PluginCombat.dll |
| nte_pluginuser | plugins/NTE_PluginUser.dll |
| nte_plugintraining | plugins/NTE_PluginTraining.dll |

DPS 内置下限见 [individual.rs](../src/core/mod_market/shared_release/individual.rs) 的 `BASE`。确需提高下限时，给市场脚本传 `--shared-minimums` 和路径到最低版本的 JSON 映射。该字段也随市场签名，只能提高要求。既有旧市场仍可服务旧布局，不能覆盖共用目录。

## 下载、部署与清理

- 市场按项下载并保存原始签名目录。已有 DLL 相同但缺少清单、或只改了市场下限时，从宿主项刷新。未选的其他本地 DLL 不改；以后确需从缓存补件时，其字节必须符合缓存的签名记录，否则先下载该项。
- 部署时，四件满足各自记录、接口、能力和最低版本就原地复用。缺件才补，过旧才升级；无清单的旧目录只迁移已匹配候选的文件或旧 DPS 回执能核实的文件。未知、混装或切换中则保留现场。写入前检查游戏已关闭，双方共用目录锁。Loader、驱动和旧 Calc 专用件不加入四件清单。
- `.nte-proxy.json` 是 DPS 部署回执。复用不认领，补别人的插件也不会认领宿主。卸载时同时核对清单、回执和文件。无回执、混合归属或另一端已替换文件时不拆散四件。DPS 独立部署且仍归属 DPS 的文件可显式卸载，另一端之后需要重新部署。
- Calc 后台按旧记录清理时遇到 DPS 回执会保留现场。Calc 的**手动清理游戏目录**是整套清理，不是单独退出共用；会影响另一端，需要重新部署。

离线回归：`cargo test --locked --lib core::mod_market`。另设 `NTE_CALC_LEASE_WORKTREE` 为 Calc 根目录、`NTE_CALC_LEASE_PYTHON` 为其 Python 路径后，运行 `cargo test --locked --lib -- calc_reads_dps_projection calc_and_toolkit_reject --ignored` 核对两端清单与互斥锁。
