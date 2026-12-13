# Swarm 模式架构设计：Blackboard vs Conductor

> 派发与验收按 `038de036` 核对，模式切换与投递按 `65574fc6` 核对。后端入口见 [swarm.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm.rs)，工作项规则见 [assignments.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm/assignments.rs)，点名与转交见 [routing.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm/routing.rs)，唤醒确认见 [delivery.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm/delivery.rs)。操作示例见 §2.5，切换示例见 §3.2，故障恢复见 §4.5。

---

## 1. 核心设计结论

ThoughtWorks 的 Swarm 模式支持两种协作模式：**Blackboard（黑板模式，默认）** 与 **Conductor（指挥官模式）**。

两种模式共享黑板、工具通道、调度器和 Git 快照同步。两者的点名路由不同，工作项的派发轮次、报告绑定和关闭规则相同。

| 维度 | Blackboard（黑板模式） | Conductor（指挥官模式） |
| --- | --- | --- |
| 通信拓扑 | 网状 P2P（成员间可自由互 `@`、支持 `@all` / `@group`） | 普通成员可点名协调者、直属上级及自己的直属助手，禁止点名平级成员或新发 `@all` |
| 路由权 | 去中心化：任意成员可直接把工作交接给下游（如 `author → reviewer → author`） | 协调者负责跨同伴交接，直属上下级可直接沟通 |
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
- **独立任务会话**：每个成员都是项目下标准的 `AgentTask`，拥有独立的对话上下文、Provider、Model 与 Effort 配置；正常回合结束后进入 `Ready`。普通成员可由点名或用户消息唤醒，协调者还可在全员空闲时收到未读提醒。
- **三种工作区隔离**（`SwarmWorkspace`，`swarm.rs:82-90`）：
  - `Own`（默认）：独立的 Git worktree 与专属分支，适合会修改代码的作者，避免多写者文件冲突。
  - `Shared`：共享协调者工作目录，适合只读审查、集成测试等角色。
  - `Scratch`：独立临时目录，无 Git 同步开销，适合联网调研、文档写作或跨机独立计算。
- **规模与多机/跨窗口调度**：
  - 单 Swarm 最多同时活跃 `MAX_WORKERS = 8` 个 worker（不含 coordinator）。
  - 支持本地与多台 SSH 远端机器的并发配额调度（`place()` 优先本机空位，其次剩余槽位最多的远端机；满载则置 `queued = true` 排队等待释放）。
  - 支持跨 IDE 窗口成员：通过 `AgentDispatcher::swarm_home(swarm_id)` 将其他窗口内 worker 的工具调用透明路由回拥有该 Swarm 的 Home `AgentManager`。

### 2.2 双文件持久化与逻辑时钟

每个蜂群在 `<store>/swarms/<swarm_id>/` 下保存两份文件。

- `state.json` 是版本 2 的状态快照，含 `mode`、`state`、`policy`、`head`、成员名单及各成员的 `briefSeq`、`readSeq`、`wokenSeq`、`postSeq`。单文件由 `ide_vfs::write_atomic` 替换。日常保存失败会记日志，模式切换的写入顺序见 §3.2。
- `board.jsonl` 按行追加，`seq` 是全群递增的帖号。每行保留公开的 `SwarmPost` 字段，可另带服务端写入的 `assignment` 元数据，记录显式重派、取消、报告归属或模式切换时的转交。正文无需嵌入这些字段，旧记录也可加载。
- 加载时按日志顺序重建工作项、报告归属和按收件人记录的转交索引。旧日志可从首次登记、换人或重新打开的帖号推导轮次，普通历史回帖不会自动成为绑定报告。完整的旧版日志可迁移到版本 2，迁移时会将系统作者 `openidea` 规范为 `thoughtworks` 并补齐帖子类型。

### 2.3 双通道私有工具接入

`swarm.rs` 的 `tool_schemas()` 定义三个工具，调用身份由当前成员会话提供。

| 工具 | 用法 |
| --- | --- |
| `swarm` | `add`、`track`、`status`、`remove`、`agents`、`guide`。只有协调者可调用 `track`。 |
| `post_message` | `text` 必填。点名触发调度，绑定报告需同时提供 `workId` 和整数 `attempt`。 |
| `read_board` | 无参数读未读帖，`since` 读指定帖号之后的内容，`seq` 取一帖全文。每页最多 30 条。多帖正文的 60,000 字符是软预算。超出剩余预算的帖子按 `max(剩余预算, 6000)` 截取，整页可能超过 60,000 字符。 |

内置 `ThoughtAgent` 通过进程内的 `AgentManager::swarm_tool()` 访问。外部 CLI 和远程成员可通过私有 `ThoughtWorksSwarm` MCP 服务访问，使用与 `Peer` 生命周期绑定的 Bearer Nonce，支持 HTTP、stdio 桥接与 SSH 反向端口转发。跨窗口调用回到持有蜂群的 Home `AgentManager`。

### 2.4 Git 分支快照自动同步
- **唤醒前拉取（`pull_members`）**：任意远端成员结束回合，或即将唤醒任何成员时，先把远端成员分支提交拉回本地。
- **唤醒前推送（`push_to_member`）**：
  - 本地 `Own`/`Shared` 成员（同 Git 仓库）：通过 `git update-ref --stdin` 将所有成员分支批量更新到 `refs/swarm/heads/<branch>`，被唤醒成员可直接 `git log swarm/heads/<branch>` / `git show` 审阅他人提交。
  - 远端 SSH 成员：通过 `machines.push` 将同仓库分支同步到远端工作目录。
  - 跨窗口不同仓库成员：跳过 Git 同步，通过黑板交换结论与 diff。

### 2.5 从派发到关闭

以下各行表示一次工具调用，括号内是完整的 JSON 参数。假设 `api` 和 `review` 均已加入，黑板最新帖为 #40，示例期间没有其他发帖。实际调用要使用服务端返回的帖号和轮次。

**1. 协调者登记工作，取得轮次后点名。** 每次 `track` 可提交 1–64 项，同一请求内 `id` 唯一。更新时按稳定的 `id` 提交整项，保留仍需使用的可选字段。首次创建省略 `attempt`。

```text
swarm({"action":"track","items":[{"id":"login","thread":"认证","title":"验证登录","owner":"api","state":"running"}]})
swarm({"action":"status"})
```

首次登记写入 #41，返回值中的 `Current attempts by workId` 包含 `{"login":41}`。`status` 的 `Tracked work` 按工作项 ID 列出 `owner`、`state`、`attempt`、`reportSeq`、`cancelled` 等字段。此时 `attempt` 为 41，`reportSeq` 为 `null`。完全相同的普通更新可直接返回无需变更。**登记工作不会点名唤醒负责人**，协调者另发 #42。

```text
post_message({"text":"@api 请验证登录，工作项 login，轮次 41。请回报测试结果。"})
```

**2. 负责人核对轮次，提交绑定报告。** `api` 开工前查状态并记下本轮标识，完成后把这两个字段放在工具参数顶层。下例假设未配置额外的返回格式契约。

```text
swarm({"action":"status"})
post_message({"workId":"login","attempt":41,"text":"@coordinator [report] 登录成功和密码错误两项测试均通过。"})
```

报告写入 #43，`reportSeq` 变为 43。工作项仍为 `running`。当前负责人仅能在蜂群运行且本轮未关闭时提交一份带非空证据的 `[report]` 或 `[done]`。同轮重发相同正文返回原帖号，改写已绑定的报告会被拒绝。补充解释可发普通帖。两个绑定参数只传一个会报错，两个都省略的普通回帖不能用于验收。收到过期轮次错误时先查状态，切勿给旧成果换上新轮次。

**3. 协调者检查证据，选择一种处理方式。** 先查 `status`，核对 `owner` 和 `attempt`，再按当前的 `reportSeq` 读全文。

```text
swarm({"action":"status"})
read_board({"seq":43})
```

以下三个分支都从轮次 41 的未关闭工作项出发，互为替代。更新已有项时建议始终带当前 `attempt`。`done` 和显式 `reassign` 强制校验轮次。

- **验收**。保留原负责人，将状态设为 `done`。成员负责的工作需要本轮绑定报告。协调者自领的工作也可在 `summary` 写入验收证据后直接完成。

  ```text
  swarm({"action":"track","items":[{"id":"login","thread":"认证","title":"验证登录","owner":"api","state":"done","attempt":41,"summary":"已复核 #43 的两项测试。"}]})
  ```

- **改派**。保留 `id`，改给活跃成员 `review`。换人、重新打开已关闭项或显式 `reassign:true` 会以新登记帖号开启新轮次并清空 `reportSeq`。同人返工须显式重派。普通进度更新保留原轮次和报告。下例改派写入 #44，需按新轮次重新报告和验收。

  ```text
  swarm({"action":"track","items":[{"id":"login","thread":"认证","title":"验证登录","owner":"review","state":"running","attempt":41,"reassign":true}]})
  post_message({"text":"@review 请独立复核登录，工作项 login，轮次 44。"})
  ```

- **取消**。保留原负责人，提交 `done`、`cancelled:true` 和非空原因。取消允许没有报告，状态中保留取消标记。原负责人已离队时可改派或取消。

  ```text
  swarm({"action":"track","items":[{"id":"login","thread":"认证","title":"验证登录","owner":"api","state":"done","attempt":41,"cancelled":true,"summary":"本次发布已移除登录功能。"}]})
  ```

**4. 协调者关闭蜂群。** 下面沿用验收分支。所有工作项均为 `done` 后，由协调者发一条以小写 `[done]` 开头、全文不点名的普通帖。未登记工作项的蜂群也可直接关闭。

```text
post_message({"text":"[done] 登录验证已验收，测试结果见 #43。"})
```

`planned`、`running`、`inReview`、`blocked` 都会阻止关闭，错误中会列出未结项。即使 `blocked` 没有 `waitingOn` 也需处理。已结束的蜂群登记新的未结工作或重开工作后会回到 `Running`。用户已停止的蜂群须先恢复，才能登记、提交绑定报告或关闭。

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

### 3.1 新帖的点名校验

`post_message` 在写入前调用 `validate_conductor_mentions`。Blackboard 允许同伴直接点名、组名和 `@all`。名字无匹配时，工具可在发帖成功后提示无人被唤醒。

两种模式下，**`@coordinator` 只匹配协调者**。新帖校验、自动投递和历史转交都遵循这一规则。即使存在 `coordinator-1`，成员也能向协调者正常回报，且该回报不会因 `@coordinator` 唤醒 `coordinator-1`。要点名这名成员，可在路由允许时使用 `@coordinator-1`。

Conductor 下协调者仍可点名任意成员、组或 `@all`，普通成员的每个点名都须通过以下检查。

1. 禁止 `@all`。普通角色名同时匹配同名成员和带数字后缀的组员，例如 `@qa` 可匹配 `qa`、`qa-1` 和 `qa-2`。
2. 排除已移除成员和作者本人后，每个点名至少要匹配一人。所有匹配者都必须是协调者、作者的直属上级或作者亲自添加的直属助手。
3. 只要有一个不合规的收件人，就拒绝整条新帖。作者可以改为向上级说明需要转达的内容，正文中避免再次点名同伴。

```mermaid
flowchart TD
    A["提交新帖"] --> B{"Conductor 下的普通成员？"}
    B -- 否 --> G["继续检查报告归属和契约"]
    B -- 是 --> C{"有点名？"}
    C -- 否 --> G
    C -- 是 --> D{"每个点名均非 @all、有收件人且全部合规？"}
    D -- 是 --> G
    D -- 否 --> F["拒绝整帖，保留原黑板"]
```

### 3.2 运行中切换与未投递点名的转交

在已有蜂群中，只有未归档的本地协调者任务可通过 `set_task_swarm` 切换模式。切换后会更新协调者的 `shell_context`。成员无需重启会话，新帖立即按当前模式校验，可调用 `swarm({"action":"guide"})` 查看规则。

**历史帖子按收件人分别处理。** 每次实际切换模式，`change_swarm_mode` 都会按 Conductor 的上下级关系检查已有点名，包括从旧版 Conductor 切回 Blackboard 的情况。对每名未移除的工作成员，只有来自他人、确实点名该成员、帖号超过其 `max(readSeq, wokenSeq)` 且尚未转交的帖子才进入检查。协调者、系统和直属上下级之间的合法点名保留。其余点名按收件人汇总给协调者。

假设 `api` 有直属助手 `qa`，而 `qa-1`、`web` 与 `api` 平级。在 Blackboard 中，`api` 发了以下三帖。切换到 Conductor 时，`web` 已读 #1，其余点名均未读且未确认投递。

| 原帖 | 切换后的自动唤醒 |
| --- | --- |
| #1 `@web` | `web` 已读，跳过。 |
| #2 `@qa` | 保留给 `qa`，将 `qa-1` 对应的点名转交协调者。 |
| #3 `@all` | 保留给协调者和 `qa`，将 `qa-1`、`web` 对应的点名转交协调者。 |

系统将这批转交合并成一条以 `@coordinator [handoff]` 开头的通知，自动投递目标只有协调者。通知按收件人分行列出 `qa-1: #2-#3` 和 `web: #3`，不复制原文或再次点名这些成员。切换后若 `api` 新发相同的混合组点名或广播，按 §3.1 拒绝整帖。

**转交只改变自动唤醒。** 调度器在判断是否唤醒和组装提示正文时都排除已转交给协调者处理的那部分点名。原帖和成员读点保持原样，`web` 仍可用 `read_board({"seq":3})` 主动读取原始广播。协调者应按通知中的帖号查阅原文，再决定是否另发点名或按 §2.5 改派工作。转交通知本身不变更工作项负责人或 `attempt`。

**转交范围。** 连续帖号压缩为包含两端的范围，不相邻的帖号用逗号分隔。例如 `api: #1-#500, #503` 指第 1 至 500 帖和第 503 帖。日志中的 `assignment.handoff.recipients` 仍按成员保存每个原帖号。唤醒提示若只引用了通知的前 6,000 个字符，可按通知自身的帖号用 `read_board` 取全文。若压缩后的整条通知仍超过 20,000 字符，系统在写入前拒绝切换，处理步骤见 §4.5。

**落盘与重启。** 无需转交时，先写入新模式的 `state.json`。需要转交时，先向 `board.jsonl` 追加带目标模式和收件人索引的通知，再更新内存并尝试保存快照。前置写入失败会返回错误，原模式和待处理点名保留。若通知追加成功而快照滞后，重载时从日志尾部恢复模式，并从完整日志重建转交索引。即使切回原模式或重启，同一收件人也不会因已转交的原帖再次被自动唤醒。

**在途投递。** 每次成功切换都会作废旧预约，即使快速切回也要重新判断路由。已被任务接受或排队的提示无法撤回。若切换恰逢发送，旧确认可能失效，协调者需核对成员的实际进展后再转达。

**失败批次的重试。** 切换只在原失败批次内查找仍待投递的点名。若仅部分转交，保留原有失败次数和退避时间，以剩余点名的最后一帖为重试目标。若全部转交，清除该批次的退避与失败计数，之后的新点名从第一次尝试开始。此规则适用于仍在重试的批次。已经耗尽次数的协调者不会因系统转交而恢复自动唤醒，恢复步骤见 §4.5。

### 3.3 前端拓扑图过滤（`swarmFlowLayout.ts`）

拓扑图只展示部分消息边。要核实历史点名和转交，请查看黑板原帖及系统通知。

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

    A->>M: post_message(text, workId, attempt)
    M->>M: 校验成员、点名、报告归属、返回契约及关闭条件
    M->>D: 追加 board.jsonl，成功后发布并尝试保存 state.json
    M-->>UI: SwarmPost 和 Swarm
    M->>S: kick.notify_one()
    S->>S: 检查任务状态与槽位，预约唤醒，保留原游标
    S->>G: pull_members() 和 push_to_member()
    S->>S: 复核成员身份、模式和游标
    S->>B: member_prompt()
    alt 任务接受或排队，预约仍有效
        B-->>S: Ok
        S->>D: 按预约快照推进游标并尝试保存
        S-->>UI: Swarm
    else 投递失败，预约和游标仍有效
        B-->>S: Err
        S->>S: 保留未读，退避重试，耗尽后发出系统告警
    end
```

### 4.2 写入、发布与读点

1. `prepare_post` 去除首尾空白，保留前 20,000 个字符。点名、标签和关闭判定使用这份实际存储的正文。工作项更新帖不提取点名或标签。
2. `post_message` 校验活跃成员身份和路由。绑定报告还要匹配工作项、当前负责人及轮次。为成员配置了返回契约时，`[report]` 和 `[done]` 的正文仍需通过相应检查。严格模式拒绝不合规的报告，非严格模式可附加警告帖。
3. `record_post` 在写入关闭帖前检查未结项。普通发帖与 `track` 先追加日志，成功后才更新派发记录和蜂群状态。添加成员时也先追加首份任务说明，成功后将新成员的 `briefSeq`、`readSeq`、`wokenSeq` 初始化为说明帖号。排队成员启动时由首条提示携带说明。
4. `publish_post` 推进 `head` 和作者的 `postSeq`，重置空闲计数。`track` 不推进作者读点。若有尚未投递给作者的点名，普通发帖只将读点推进到最早一条待投递点名的前一帖。否则推进到新帖的前一帖。例如成员在回合中收到 #10 的新点名，再用 #11 回答旧任务，#10 仍可唤醒该成员。
5. 系统尝试保存快照，发送 `SwarmPost` 和 `Swarm` 事件，通知调度器。写入失败时的恢复边界见 §4.5。

### 4.3 调度与投递确认

`start_swarms` 在有活跃成员时运行 `swarm_tick`。每轮处理完毕后，调度器等待新帖通知或最多 800 毫秒的超时。通知可提前结束等待，Git 同步和任务调度也会占用时间。

#### 第一阶段　检查已结束的回合

- `swarm_step` 跳过正在投递的成员。此前忙碌、现在空闲的远端成员会触发 `Pull`。普通成员的回合以 `Failed` 或 `Limited` 结束时，系统按更新时间去重，向直属上级发 `[error]`。
- 被点名的成员回到 `Ready` 且本轮未发帖时，系统可向上级发 `[silent]` 并附上最多 4,000 字符的最后输出。只有整批点名全为 `@all` 才按纯广播豁免，分页后的定向点名也计入判断。用户主动开始或停止的回合另有豁免。
- 有系统回报时先发帖，后续轮次再唤醒接收者。只有 `Running` 蜂群会安排新的唤醒。

#### 第二阶段　预约点名唤醒

`Run::pending` 查找满足 `seq > max(read_seq, woken_seq)` 且通过 `Run::routed` 的第一条帖子。唤醒正文从 `readSeq` 之后按同一路由规则选取，已转交的点名不会夹在其他合法消息中发给原收件人。忙碌、限流、归档、无可用任务或机器槽位不足的成员暂不投递。协调者不占成员配额，等待重试也不占槽位。

同一成员同时最多有一个有效预约。生成 `Action::Wake` 时记录任务、窗口、模式、游标、黑板头和本批最后目标帖。此时游标与忙碌状态保持原值。调度器在锁外执行 Git 同步和 `member_prompt`，推送前后复核预约、成员身份与游标。取消调度会释放预约，停止蜂群或移除成员会使旧确认失效。

#### 第三阶段　全员空闲时检查协调者

有未移除的工作成员且无人忙碌时，调度器开始累计空闲轮次。在途投递、等待槽位或退避的点名、待启动的成员以及其他调度动作都会重置计数。在第二次连续空闲检查时，如果协调者为 `Ready` 且没有待处理的直接点名，调度器检查其他作者的未读帖。只要其中有帖号大于 `wokenSeq` 的新帖，`idle_text` 就从 `readSeq` 之后的非本人未读列表取第一页。上一批若未翻完页，首页可能再次展示先前已提示过的帖子。

没有这类新帖时，`stall_notice` 检查未结工作。每次工作项更新最多触发一条 `[stall]` 提醒。等待用户或外部事件的 `blocked` 项应省略 `waitingOn`，这类工作不触发停滞提醒，但仍阻止关闭。若由另一名活跃成员解除阻塞，`waitingOn` 填该成员名。

#### 任务接受后的确认

点名和空闲提醒共用 `Wake::deliver`。**确认表示任务已接受提示，可能仍在排队。** 它不证明模型执行、交付成果或协调者验收。预约仍有效时才标记 `seen.busy`，并将 `wokenSeq` 单调推进到预约时的黑板头。同步期间新到的帖子留给后续调度。

一次唤醒最多展示 30 条，每帖最多引用 6,000 字符。整批装得下时，`readSeq` 单调推进到最后目标帖。超过 30 条时，确认不推进 `readSeq`，成员应按提示调用 `read_board`，再按返回的 `since` 继续翻页。单帖在唤醒提示中被截断时用 `seq` 读取黑板保存的全文。按帖号读取也会推进读点，跳读较新的帖可能跳过较早的点名。

### 4.4 前端事件同步与防竞态合并（`swarm.ts:122-179`）
- 列表页启动时调用 `agentSwarmList()` 加载所有 Swarm 元数据，后续靠 `AgentEvent::Swarm` 增量更新。
- 具体黑板帖子按需懒加载（`loadBoard(id)`）：在异步请求 `agentSwarmGet(id)` 尚未返回期间，新到达的 `swarmPost` 事件会先推入 `boardLoads.get(id).arrivals` 缓冲区；快照返回后由 `mergePosts(board.posts, arrivals)` 按 `seq` 去重并升序合并，彻底消除“拉取历史与实时推送并发”导致的丢帖或乱序问题。

### 4.5 故障定位与恢复

| 现象 | 处理方法 |
| --- | --- |
| `member_prompt` 返回错误 | 当前预约和游标仍有效时保留未读，不标记忙碌。通常首次失败后等待 1 秒，第二次失败后等待 4 秒，再由调度器择机重试。追加消息不会重置未读批次的失败计数。退避期间若旧目标帖已被读完或确认，新工作有独立的重试预算。 |
| 系统提示 `Could not wake … after 3 attempts` | 该成员的自动唤醒已暂停。先检查任务、所在窗口和日志，排除故障后由有权限的成员重新发帖点名。新点名必须来自非系统作者，且帖号大于失败批次的黑板头。空闲检查和系统提醒不会自行解除暂停。也可在客户端停止再恢复蜂群，这会影响整个蜂群并尝试中断各工作成员正在执行的回合。 |
| 切换提示 `Mode unchanged. The handoff exceeds 20000 characters.` | 帖号过于分散，压缩后仍超限。原模式、预约、读点和日志保持不变。请错误消息列出的**各收件人**在自己的会话中调用 `read_board({})`，逐页处理未读点名。例如本页末帖为 #30 时，用 `read_board({"since":30})` 继续。协调者代读只会更新自己的读点。待积压减少后，在协调者任务上重新切换模式。 |
| 切换后协调者没有收到转交提示 | 先在黑板查找 `@coordinator [handoff]` 并按帖号核对原文。新转交可让正在退避的协调者提前重试，但会保留已用次数。若三次尝试都已失败，系统通知和再次切换都不会解除暂停。排除故障后，请另一名成员新发 `@coordinator` 点名帖，或在客户端停止再恢复蜂群。 |
| 报告被拒绝或响应丢失 | 查 `swarm({"action":"status"})`，核对当前负责人、轮次及 `reportSeq`。若已有报告，按该帖号查证。仍在原轮次且工作未关闭时，可重发相同报告。若已改派，把旧证据作为普通说明交给协调者。 |
| 重启后状态与帖子不一致 | 加载时取快照中的 `head` 与可解析帖号的最大值作为 `head`。只对超过原快照 `head` 的尾帖重放工作重开和蜂群关闭，保留用户已保存的 `Stopped`。重载后核对成员名单和工作项，按最新轮次继续。 |
| 提示 `Cannot safely append` | 暂停写入，备份蜂群目录。检查 `board.jsonl` 的损坏行或残缺末行，修复或从可信备份恢复后重新加载项目，再用 `status` 和 `read_board` 核对。不要直接删掉未确认的工作记录。 |

快照和日志没有跨文件事务。普通发帖、工作登记和首份任务说明追加失败时会返回错误。普通系统提醒采用尽力写入，落盘失败仍可能在当前会话中可见。模式切换的转交通知必须先成功追加。投递预约、退避与耗尽标记只保存在内存中。任务接受后若快照尚未保存就崩溃，重启可能重复投递。已经进入任务队列的提示也无法靠作废预约撤回。处理有副作用的工作前，应再次核对工作项轮次和实际执行结果。

---

## 5. 两种模式优劣对比与选型指南

### 5.1 综合对比

| 评估维度 | Blackboard（黑板模式） | Conductor（指挥官模式） |
| --- | --- | --- |
| **协作延迟** | **低**：`author → reviewer → author` 单跳直达 | **较高**：每次跨同伴交接需 `A → coordinator → B`（2 跳） |
| **Token 成本** | 正常协作时更省；但若成员滥用 `@all` 或无序互呛，成本可能失控 | 跨同伴交接需协调者转达，普通成员不能新发 `@all` |
| **全局可控性** | **弱**：协调者可能直到全员停下才看到中间多轮往返，容易偏离主线 | **强**：协调者掌握每次状态转移，可随时校验、裁决、更新 `track` |
| **抗死循环能力** | **中**：两个同级 Agent 可能在局部细节上乒乓死循环 | **高**：协调者天然充当熔断器与仲裁者 |
| **契约/质量门禁** | 同伴可直接交流，受跟踪的工作仍由协调者验收 | 交接集中到协调者，沿用相同的报告契约与验收规则 |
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
