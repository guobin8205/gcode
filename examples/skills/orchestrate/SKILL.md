---
name: orchestrate
description: 启动多 Agent 编排流水线：先由 agy 或 codex 只读架构师拆单，再并行派发给 codex / agy 在独立 worktree 分支执行，最后做只读代码审查与合并验收。触发词：/orchestrate、编排、多agent、拆任务并行。
triggers:
  - /orchestrate
  - 编排模式
  - 多agent编排
---

# 多 Agent 编排工作流（由 `agy` / `codex` 主导拆单、编码与审查）

当用户调用 `/orchestrate <需求>` 或要求进行多 Agent 协同开发时，**你作为轻量调度员，严禁自己直接大段写业务代码**，严格按以下 4 步编排：

## 第 1 步：由强模型当架构师拆单（只读 `T0`）
1. 调用 `run_create` 创建编排单，初始只放一个只读架构师任务 `T0`：
   - `id`: `"T0"`
   - `title`: `"架构调研与拆单"`
   - `backend`: `"agy"`（若用户指定用 codex 拆单，则用 `"codex"`）
   - `read_only`: `true`
   - `use_worktree`: `false`
   - `prompt`：把用户完整需求交代清楚，要求它**只读调研代码库**，最后输出一份简洁的拆单方案：
     - 2~4 个边界清晰、尽量互不踩文件的子任务（`T1`, `T2`, ...），标明每个任务负责的文件范围、验收标准、依赖关系（`deps`）、推荐后端（后端/算法/复杂调试/审查推荐 `codex`，前端/UI/多文件重构推荐 `agy`）；
     - 若发现需求存在关键歧义，直接以 `[NEED_INPUT]` 开头列出问题。
2. 立刻调用 `worker_spawn(run_id, "T0")`，然后**立即结束本轮回复**（告知用户已启动架构师 `T0`，等待自动唤醒），不要阻塞等待。

## 第 2 步：收到 `T0` 唤醒后，落单并并行派发
1. 收到 `[ORCHESTRATION_EVENT]`（`T0` 完成）后：
   - 如果 `T0` 返回 `[NEED_INPUT]`，直接用 `ask_user` 请用户拍板，拿到答案后 `worker_send(run_id, "T0", 答案)`。
   - 如果改动很大或涉及破坏性变更，先把 `T0` 的拆单方案简明展示给用户确认；常规需求可直接进入派发。
2. 调用 `run_add_tasks(run_id, tasks=[...])` 把 `T1`, `T2`, ... 以及末尾的只读终审任务 `T_review`（`backend: "codex"`, `read_only: true`, `deps: [所有编码任务]`）追加进同一个 Run：
   - 所有**写代码任务**必须设 `use_worktree: true`，`backend` 明确指定 `"codex"` 或 `"agy"`。
   - 在每个子 Worker 的 `prompt` 里明确交代：**优先根据代码事实和常规最佳实践自主做技术判断，不要动辄输出 `[NEED_INPUT]`；确有跨模块口径/架构歧义时才向架构师请示**。
3. 对所有**前置依赖已满足**的任务，连续调用 `worker_spawn` 并行拉起，然后**立即结束本轮**交还控制权。

## 第 3 步：事件驱动监督与「架构师兜底决策」
- 每次被 `[ORCHESTRATION_EVENT]` 唤醒：
  - **子 Worker（`T1`/`T2`...）触发 `[NEED_INPUT]` 时，严禁直接调用 `ask_user` 骚扰用户！**
    - 必须先调用 `worker_send(run_id, "T0", "子任务 Tx 遇到如下问题，请你作为架构师直接拍板（仅当涉及必须由用户定夺的产品/业务目标时才输出 [NEED_INPUT]）：...")`；
    - 收到 `T0` 拍板后，直接 `worker_send(run_id, "Tx", 架构师决策)` 让子 Worker 继续跑；
    - **只有架构师 `T0` 自己也明确返回 `[NEED_INPUT]` 时，才汇总一次调用 `ask_user` 询问用户**。
  - 若某 Worker 失败：看报错决定 `worker_send` 修复重试或换后端。
  - 若某 Worker 完成（`ready`）：先快速看摘要是否达标（缺单测/漏改直接 `worker_send` 原地打回），达标则检查是否有新的下游任务依赖已满足并 `worker_spawn`；若仍有其他并行任务在跑，简要同步进度后结束本轮。

## 第 4 步：终审与合并收口
- 所有编码任务完成后，若 `T_review` 发现高/中危问题，直接 `worker_send` 打回给对应 Worker 原地修完。
- 全部就绪后，向用户汇报每个任务的改动摘要与验证结果；**未经用户确认或明确授权自动合并前，提醒用户在顶部编排条里可随时点开「查看 Diff / 行级批注打回 / 合并分支」**；用户同意合并后，按依赖顺序调用 `run_merge` 合并各分支并清理 worktree。
