# Swarm 模式架构设计：Blackboard vs Conductor

> 基于当前 ThoughtWorks 实现整理，核心源码位于 `src/ThoughtWorks/crates/ide-agent/src/swarm.rs`、`swarm_mcp.rs`、`crates/ide-core/src/settings.rs` 及前端 `src/ThoughtWorks/src/features/agents/swarm.ts`、`swarmFlowLayout.ts`。

---

## 1. 核心设计结论

ThoughtWorks 的 Swarm 模式支持两种协作模式：**Blackboard（黑板模式，默认）** 与 **Conductor（指挥官模式）**。

两者**并非两套独立引擎**，而是共享同一套底层底座（仅追加黑板存储 + 私有 MCP/进程内工具通道 + 异步事件驱动调度器 + Git 快照同步），仅在**通信拓扑（Topology）与路由治理（Governance）**上通过 **“硬校验 + 软引导 + 视图过滤”** 三层机制区分：

| 维度 | Blackboard（黑板模式） | Conductor（指挥官模式） |
| --- | --- | --- |
| 通信拓扑 | 网状 P2P（成员间可自由互 `@`、支持 `@all` / `@group`） | 严格星型/树状（`boss ↔ member`，禁止平级互 `@` 与非协调者 `@all`） |
| 路由权 | 去中心化：任意成员可直接把工作交接给下游（如 `author → reviewer → author`） | 中心化：除自身创建的 `helper` 子树外，所有跨同伴交接必须经 `coordinator` 中转 |
| 核心实现差异 | `post_message` 放行合法 `@`；Prompt 鼓励按需直连交接；拓扑图绘制平级圆弧边 | `post_message` 强拦截非法 `@`；Prompt 要求回报 `boss`；拓扑图仅展示父子层级边 |

---

## 2. 共享底座架构（两模式通用）

```mermaid
graph TD
    subgraph Agents["Agent 会话层 (独立 AgentTask, 最多 8 个 Worker)"]
        C["Coordinator (coordinator)"]
        W1["Worker A (Own Worktree)"]
        W2["Worker B (Shared / Cross-Window)"]
        W3["Worker C (Remote SSH / Scratch)"]
    end

    subgraph Transport["双通道工具接入层 (swarm / post_message / read_board)"]
        IP["ThoughtAgent 进程内直连"]
        MCP["ThoughtWorksSwarm 私有 MCP Server (HTTP Bearer Nonce / stdio / SSH 反向转发)"]
    end

    subgraph Core["Home AgentManager (ide-agent/src/swarm.rs)"]
        TOOL["swarm_tool_for_seat() 校验 + 契约 + 落盘"]
        STORE["持久化存储: state.json (原子写) + board.jsonl (仅追加)"]
        SCHED["start_swarms() 后台调度器: Notify 实时唤醒 + 800ms 心跳"]
        GIT["Git 同步: pull_members + refs/swarm/heads/<branch> / SSH bundle"]
    end

    subgraph UI["前端视图层 (Tauri IPC + Zustand)"]
        BUS["AgentEvent::Swarm / SwarmPost / SwarmRemoved"]
        ZUSTAND["useSwarms (swarm.ts) + arrivals 竞态缓冲"]
        FLOW["SwarmFlow / SwarmOverview / SwarmPanel"]
    end

    C --> IP
    W1 --> MCP
    W2 -->|"跨窗口 AgentDispatcher::swarm_home()"| TOOL
    W3 -->|"SSH forward_swarm"| MCP
    IP --> TOOL
    MCP --> TOOL
    TOOL --> STORE
    TOOL -->|"swarms.kick.notify_one()"| SCHED
    TOOL --> BUS
    SCHED -->|"唤醒前拉取/推送分支"| GIT
    SCHED -->|"member_prompt([Swarm] ...)"| Agents
    SCHED --> BUS
    BUS --> ZUSTAND --> FLOW
```

### 2.1 Actor 隔离与工作区模型
- **独立任务会话**：每个成员都是项目下标准的 `AgentTask`，拥有独立的对话上下文、Provider、Model 与 Effort 配置；回合结束后进入 `Ready` 休眠状态，**休眠期间零 Token 消耗**，仅在被 `@` 唤醒时启动新回合。
- **三种工作区隔离**（`SwarmWorkspace`，`swarm.rs:82-90`）：
  - `Own`（默认）：独立的 Git worktree 与专属分支，适合会修改代码的作者，避免多写者文件冲突。
  - `Shared`：共享协调者工作目录，适合只读审查、集成测试等角色。
  - `Scratch`：独立临时目录，无 Git 同步开销，适合联网调研、文档写作或跨机独立计算。
- **规模与多机/跨窗口调度**：
  - 单 Swarm 最多同时活跃 `MAX_WORKERS = 8` 个 worker（不含 coordinator）。
  - 支持本地与多台 SSH 远端机器的并发配额调度（`place()` 优先本机空位，其次剩余槽位最多的远端机；满载则置 `queued = true` 排队等待释放）。
  - 支持跨 IDE 窗口成员：通过 `AgentDispatcher::swarm_home(swarm_id)` 将其他窗口内 worker 的工具调用透明路由回拥有该 Swarm 的 Home `AgentManager`。

### 2.2 双文件持久化与逻辑时钟
路径：`<store>/swarms/<swarm_id>/`（`swarm.rs:735-859`）
- `state.json`：存储 `AgentSwarm`（`version = 2`、`mode`、`state`、`policy`、`head`、`members` 及每名成员的 `brief_seq / read_seq / woken_seq / post_seq`）。每次变更通过 `ide_vfs::write_atomic` 原子写入，防止半写损坏。
- `board.jsonl`：每行一条 `SwarmPost` JSON，**严格仅追加（Append-only）**，以单调递增的 `seq` 作为全群逻辑时钟；引用历史消息只需 `#seq`，避免上下文重复拷贝。
- 加载时自动执行 Schema v1 → v2 迁移（旧系统作者名 `openidea` 规范为 `thoughtworks`，补齐 `SwarmPostKind` 解析结果并原子回写）。

### 2.3 双通道私有工具接入
所有成员通过 3 个工具与黑板交互（`swarm.rs:3332-3392`）：
- `swarm`：`add` / `track` / `status` / `remove` / `agents` / `guide`
- `post_message`：发帖并触发 `@mention` 唤醒
- `read_board`：按未读游标、`since` 或单条完整 `seq` 读取黑板（单次分页上限 `READ_LIMIT = 30`，总字符预算 `READ_BOARD_BUDGET_CHARS = 60_000`）

底层传输分两种路径（`task.rs:3107-3123`、`swarm_mcp.rs:134-184`）：
1. **内置 `ThoughtAgent`（本地）**：直接在进程内调用 `AgentManager::swarm_tool()`，无外部 IPC/HTTP 开销。
2. **外部 CLI Agent（Claude / Codex 等）或远端 SSH 成员**：按需懒启动私有 `ThoughtWorksSwarm` MCP Server，为每个成员会话签发绑定 `Peer` 生命周期的 Bearer Nonce（会话关闭即自动失效）；支持 HTTP Streamable MCP、stdio 桥接以及 SSH 反向端口转发（`machines.forward_swarm`），且该私有端点绝不暴露给 IDE 通用 MCP 发现列表。

### 2.4 Git 分支快照自动同步
- **唤醒前拉取（`pull_members`）**：任意远端成员结束回合，或即将唤醒任何成员时，先把远端成员分支提交拉回本地。
- **唤醒前推送（`push_to_member`）**：
  - 本地 `Own`/`Shared` 成员（同 Git 仓库）：通过 `git update-ref --stdin` 将所有成员分支批量更新到 `refs/swarm/heads/<branch>`，被唤醒成员可直接 `git log swarm/heads/<branch>` / `git show` 审阅他人提交。
  - 远端 SSH 成员：通过 `machines.push` 将同仓库分支同步到远端工作目录。
  - 跨窗口不同仓库成员：跳过 Git 同步，通过黑板交换结论与 diff。

---

## 3. Blackboard 与 Conductor 的三层实现差异

`SwarmMode` 定义在 `crates/ide-core/src/settings.rs:257-261`：
```rust
pub enum SwarmMode {
    #[default]
    Blackboard,
    Conductor,
}
```

### 3.1 第一层：执行态硬校验（`post_message` 拦截）
核心函数：`validate_conductor_mentions`（`swarm.rs:416-447`），在 `swarm_tool_for_seat("post_message")` 中执行（`swarm.rs:2785-2788`）。

- **Blackboard 模式**：直接放行（`return Ok(())`）。解析出的 `@name`、`@group`（如 `@tester` 匹配 `tester-1`、`tester-2`）、`@all` 全部生效；若提及不存在的名字，仍正常发帖，但会在工具返回中提示 `No member is called @xxx: nobody was woken by that`。
- **Conductor 模式**：
  - `author == "coordinator"`：豁免限制，协调者可 `@` 任意成员、组或 `@all`。
  - `author != "coordinator"`：逐一检查 `targets`，**仅以下四类目标合法**：
    1. `target == boss`（自己的直接上级：顶层 worker 的 boss 是 `coordinator`；helper 的 boss 是拉起它的 `parent`）
    2. `target == "coordinator"`
    3. `target` 是自己拉起的活跃 helper（`!m.removed && m.parent.as_deref() == Some(author)`）
    4. `target` 是一个组名，且**匹配到自己的至少一个 helper，同时不能命中任何非自己 helper / 非 boss / 非 coordinator 的其他活跃成员**（封堵借组名绕过限制的漏洞）
  - 禁止 `@all` 及任何平级 peer。
  - 违规时直接返回 `IdeError::invalid("conductor 模式：只能 @{boss}（或 @coordinator / 自己的 helper），不能 @{target}")`，帖子**不会落盘、不会广播**，模型收到明确报错后可立即改发给上级。

```mermaid
flowchart TD
    A["Worker 调用 post_message(text)"] --> B["提取 mentions(&text)"]
    B --> C{"swarm.mode == Conductor 且 author != coordinator?"}
    C -- 否 (Blackboard 或 Coordinator) --> G["通过，进入契约校验与 record_post()"]
    C -- 是 --> D{"逐个检查 target"}
    D --> E{"target != 'all' 且属于:<br/>boss / coordinator / 自己的 helper / 纯自有 helper 组?"}
    E -- 是 --> G
    E -- 否 --> F["返回 IdeError::invalid 拒绝落盘<br/>模型根据错误提示改发 @boss"]
```

### 3.2 第二层：软引导与运行中热切换
1. **初始引导注入（`shell_context`）**：
   - `coordinator_guide(mode)`（`swarm.rs:528-533`）：Conductor 模式在通用指南末尾追加 `CONDUCTOR_COORDINATOR_ADDENDUM`，明确协调者负责路由所有交接（包括评审与返工）。
   - `member_preface_in(...)`（`swarm.rs:614-625`）：根据 `swarm.mode` 注入不同的 `{handoff}` 与 `{mention_rule}` 条款。
   - 这些规则通过 `TaskState.shell_context` 在成员首条消息发出前自动注入（`manager.rs:1688-1690`），不在用户聊天记录中刷屏。
2. **动态热切换（`set_task_swarm`，`swarm.rs:1544-1579`）**：
   - 支持在 Swarm 运行中途切换 `Blackboard ↔ Conductor`（仅允许在 coordinator 任务上操作）。
   - 切换时更新 `run.swarm.mode`、原子保存 `state.json`、广播 `AgentEvent::Swarm`，并刷新/追加 coordinator 的 `shell_context`。
   - 对已运行的 worker：无需重启会话——`validate_conductor_mentions` 实时读取内存中的 `run.swarm.mode`，切至 Conductor 后立即硬生效；若 worker 调用 `swarm{action:"guide"}` 也会动态渲染最新模式规则。

### 3.3 第三层：前端拓扑图过滤（`swarmFlowLayout.ts`）
- 两种模式共用自顶向下的树形节点排布（Coordinator 在顶部，成员按 `parent` 分层，实线表达归属关系）。
- 动态消息边（`mentionEdges`，`swarmFlowLayout.ts:404-409`）：
  - **Blackboard**：渲染所有最近 `@mention` 的有向贝塞尔曲线；同层成员间自动计算上下拱形弧线（`relation === "same"`），直观展现 P2P 交互。
  - **Conductor**：过滤掉所有非父子关系的边（`if (mode === "conductor" && !isHierarchyPair(post.author, to)) continue;`），画布只保留清晰的层级收发流。

---

## 4. 事件响应与消息流转全链路

### 4.1 端到端时序图

```mermaid
sequenceDiagram
    participant A as Member A (发帖方)
    participant M as Home AgentManager
    participant D as 磁盘 (board.jsonl / state.json)
    participant S as swarm_tick 调度循环
    participant G as Git / SSH 同步
    participant B as Member B (接收方)
    participant UI as 前端 Zustand (swarm.ts)

    A->>M: post_message("@B [done] ...")
    M->>M: 1. 移除态校验 & Conductor 白名单校验
    M->>M: 2. Return Contract 契约校验 (strict 拒收 / 否则补 warning)
    M->>D: 3. record_post(): 分配 seq, 追加 board.jsonl, 原子写 state.json
    M-->>UI: 4. emit(SwarmPost) + emit(Swarm)
    M->>S: 5. swarms.kick.notify_one() 立即唤醒

    Note over S: 无新帖时也每 800ms (TICK) 自动巡检一次
    S->>S: start_queued(): 为排队成员分配空槽位
    S->>S: swarm_step():
    Note right of S: Phase 1: 边沿检测回合结束 (Pull / [error] / [silent])<br/>Phase 2: wake_trigger 匹配 @mention + 机器并发限流<br/>Phase 3: idle_ticks==2 兜底唤醒 coordinator / [stall]
    S->>G: pull_members() 拉回远端提交
    S->>G: push_to_member() 同步 refs/swarm/heads/<branch>
    S->>B: member_prompt("[Swarm] New posts for you: #seq ...")
    B-->>B: 开启新回合推理并执行任务
```

### 4.2 写入链路（Write Path）细节
在 `record_post()`（`swarm.rs:1064-1106`）中：
1. 截断过长正文（`MAX_POST_CHARS = 20_000`），提取 `mentions`（非单词字符前导的 `@name`，过滤邮箱 `a@b.com`）与头部标签 `kind`（`[done]`、`[blocked]`、`[report]`、`[error]`、`[silent]`、`[stall]`）。
2. 分配 `seq = run.swarm.head + 1`，重置 `run.idle_ticks = 0`。
3. 更新作者游标：`member.post_seq = seq`，`member.read_seq = max(read_seq, seq - 1)`。
4. 自动完结判定：若 `author == "coordinator"`、非 `track` 帖、无任何 `@mention` 且正文以 `[done]` 开头，将 `run.swarm.state = SwarmState::Done`。
5. 落盘 → 发射 `AgentEvent::SwarmPost` 与 `AgentEvent::Swarm` → `swarms.kick.notify_one()` 立刻踢醒调度器。

### 4.3 调度器事件响应状态机（`swarm_tick`）
后台循环（`swarm.rs:888-905`）采用 **“事件实时触发（`tokio::sync::Notify`） + 800ms 定时巡检（`TICK`）”** 混合模型：新帖落盘零延迟响应，而成员回合结束或槽位释放则由 800ms 心跳可靠捕获。

每次 `swarm_step()`（`swarm.rs:1256-1423`）严格分 3 个阶段推进：

#### Phase 1：回合结束边沿检测（`seen.busy && !view.busy`）
- **远端提交拉取**：远端成员回合一结束，产出 `Action::Pull`。
- **失败/限流自动上报**：状态变为 `Failed` 或 `Limited`（通过 `updated_ms > seen.reported_error_ms` 去重），由系统 `thoughtworks` 自动发帖 `@{boss} [error] ...`。
- **静默结束兜底**：非 coordinator 正常返回 `Ready`，但整个回合未发新帖（`post_seq <= head_at_start`）且并非纯 `@all` 广播唤醒时，自动截取其最后一段助手输出（最多 `SILENT_FALLBACK_CHARS = 4_000` 字符），系统代发 `@{boss} [silent] ...`，防止信息黑洞。
- **因果隔离**：若 Phase 1 产生了系统 `Action::Post`，本轮直接提前返回只落盘发帖，等待 `kick` 触发的下一轮 tick 再唤醒 `boss`。

#### Phase 2：`@mention` 精确唤醒与防重机制
对每个活跃且空闲的成员（排除 `busy`、`Limited`、`Archived`）：
1. **双水位线防重（`wake_trigger`，`swarm.rs:364-367`）**：
   ```rust
   let after = member.read_seq.max(member.woken_seq);
   posts.iter().find(|p| p.seq > after && p.author != member.name && addressed_to(p, &member.name))
   ```
   保证**每条帖子最多只唤醒同一成员一次，且作者永不被自己的帖子唤醒**。
2. **机器并发槽位流控**：检查 `busy_at[machine] < parallel`（`coordinator` 豁免，不占 worker 配额）；若满载则跳过并记 `waiting_for_room = true`，等槽位释放后自动唤醒。
3. **上下文防爆包装**：收集所有未读且指向自己的帖子（最多 `READ_LIMIT = 30` 条），单条超过 `WAKE_POST_CHARS = 6_000` 字符时截断并提示 `call read_board{seq: N}` 获取全文，生成 `Action::Wake`，推进 `woken_seq = head` 与 `read_seq`，并标记 `seen.busy = true`。

#### Phase 3：全员空闲与停滞防死锁（Idle & Stall Guard）
当且仅当无人 busy、无排队/启动中成员且无待执行 Action 时，`idle_ticks` 递增；在 **`idle_ticks == 2`（连续空闲约 1.6s）** 且 coordinator 空闲时：
1. **未读兜底唤醒**：若 coordinator 仍有未读的非己帖子（典型如 Blackboard 模式下同伴间聊完后集体停下，没人 `@coordinator`），系统以 `idle_text` 主动唤醒 coordinator 决策下一步或收尾。
2. **停滞熔断提醒（`stall_notice`，`swarm.rs:709-729`）**：若连未读帖都没有，但 `swarm track` 中仍存在未完成且非等待外部/用户阻塞（`Done` 除外、`Blocked && waiting_on.is_none()` 除外）的工作项，系统发帖 `@coordinator [stall] Everyone is idle. Outstanding assignments: N...`。通过倒序查找最近一条 `work_items` 或 `[stall]` 帖，保证**每次工作项变更最多只提醒一次**（跨重启幂等，不会无限刷屏）。

### 4.4 前端事件同步与防竞态合并（`swarm.ts:122-179`）
- 列表页启动时调用 `agentSwarmList()` 加载所有 Swarm 元数据，后续靠 `AgentEvent::Swarm` 增量更新。
- 具体黑板帖子按需懒加载（`loadBoard(id)`）：在异步请求 `agentSwarmGet(id)` 尚未返回期间，新到达的 `swarmPost` 事件会先推入 `boardLoads.get(id).arrivals` 缓冲区；快照返回后由 `mergePosts(board.posts, arrivals)` 按 `seq` 去重并升序合并，彻底消除“拉取历史与实时推送并发”导致的丢帖或乱序问题。

---

## 5. 两种模式优劣对比与选型指南

### 5.1 综合对比

| 评估维度 | Blackboard（黑板模式） | Conductor（指挥官模式） |
| --- | --- | --- |
| **协作延迟** | **低**：`author → reviewer → author` 单跳直达 | **较高**：每次跨同伴交接需 `A → coordinator → B`（2 跳） |
| **Token 成本** | 正常协作时更省；但若成员滥用 `@all` 或无序互呛，成本可能失控 | 每次交接多消耗 1 轮协调者上下文；但彻底杜绝 `@all` 广播风暴 |
| **全局可控性** | **弱**：协调者可能直到全员停下才看到中间多轮往返，容易偏离主线 | **强**：协调者掌握每次状态转移，可随时校验、裁决、更新 `track` |
| **抗死循环能力** | **中**：两个同级 Agent 可能在局部细节上乒乓死循环 | **高**：协调者天然充当熔断器与仲裁者 |
| **契约/质量门禁** | 适合自由探讨，同伴间沟通不一定走 `[done]` 校验 | 与 `Return Contract`（strict 模式）和 `swarm track` 契合度极高 |
| **扩展与吞吐** | 高并发自组织吞吐好，无中心瓶颈 | 协调者在高并发频繁汇报时可能成为串行瓶颈 |
| **子树弹性** | 任意网状协作 | 支持局部 `helper` 子树（如 `coordinator → api → api-1`），子树内可父子直连、跨分支隔离 |

### 5.2 场景选型与实践建议

1. **优先使用 Blackboard（默认）的场景**：
   - 2–4 个高能力模型成员紧耦合协作（例如“开发 + 独立 Reviewer”自闭环改代码与修 Review 意见）。
   - 多角色并行探索、方案评审、跨模块接口快速对齐。
   - 需要最快端到端交付速度、减少协调者中转轮次的任务。

2. **优先使用 Conductor 的场景**：
   - 大型复杂任务拆分清晰、阶段依赖严格（设计 → 实现 → 评审 → 集成），要求每步都经协调者验收并更新 `track` 看板。
   - 成员中混用轻量/较弱模型，容易跑偏、乱 `@all` 或在细节里死循环，需要中心化强治理。
   - 跨多仓库/多窗口协同，或配置了严格 `Return Contract` 验收门禁的高合规流程。

3. **组合打法（利用运行中热切换）**：
   - **前期拆分**：用 **Conductor** 锁定任务边界与接口契约；
   - **中期攻坚**：热切为 **Blackboard** 让开发与评审直接高速乒乓收敛；
   - **后期收口**：切回 **Conductor** 统一聚合证据、合入分支并发布 `[done]`。
