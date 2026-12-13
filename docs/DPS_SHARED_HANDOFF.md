# DPS 共用组件开发交接

接手时先读[共用组件维护说明](shared-components.md)，再按下表核对改动是否成套。只拿新增文件会漏掉调用入口；只拿已有文件的差异会漏掉新模块。

| 功能 | 新文件 | 需要一起核对的已有文件 |
| --- | --- | --- |
| 共用组件逐件验证、选择、安装和卸载 | [individual.rs](../src/core/mod_market/shared_release/individual.rs) | [市场接入](../src/core/mod_market.rs)、[部署与回滚](../src/core/mod_market/shared_release.rs)、[市场构建脚本](../scripts/build_mod_market_release.py)；确认旧的 `shared_release/calc_approval.rs` 删除项未漏 |
| HUD 在线状态 | [toolkit_hud_presence.rs](../src/core/toolkit_hud_presence.rs) | [模块入口](../src/core/toolkit.rs)、[桌面生命周期](../src-tauri/src/lib.rs)。在线状态与采集启停分开核对 |
| 采集占用提示 | [capture-conflict-dialog.tsx](../frontend/src/components/nte/capture-conflict-dialog.tsx) | [窗口入口](../frontend/src/entries/window-bootstrap.tsx)、[错误映射](../frontend/src/lib/tauri/command-error.ts)、[中文](../res/languages/zh-CN.json)和[日文](../res/languages/ja.json) |

## 本次核对结论（2026-12-13）

本地对照时，两端的宿主、User、Training 共用记录一致。DPS 离线样本与 Calc 随包 Combat 同为 6.1.0，但文件摘要不同，各自符合自己的清单。本次没有发现必须同步 DLL、提高最低版本或修改 DPS 接口的依赖。这个结论只适用于当次离线样本，不代表线上市场、实际部署或游戏加载结果。

## 接手后的检查

1. 先核对工作区和暂存区的完整差异，尤其是上表列出的模块入口、语言文件和删除项。不要把暂存区单独当作完整交付。
2. 按[维护说明中的离线回归入口](shared-components.md#代码与核对入口)检查逐件复用、缺件补齐、拒绝损坏记录和卸载边界。核对 HUD 状态随窗口生命周期释放，采集占用提示不会自动启动或停止其他会话。
3. 如需复测指定的 Combat 构建，在隔离目录使用与该构建配套的四个共用件和清单，保留 DPS 市场验签。不要将 Calc 专用组件或清单带入 DPS。发布、部署与实机验收分别确认。

实时 Buff、逐击实际伤害修正、公式实际读取由战报开发验收，不属于此次共用组件交接的通过项。
