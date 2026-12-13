# Swarm 模式架构设计：Blackboard vs Conductor

**Blackboard（黑板模式）允许同伴直接交接。Conductor（指挥家模式）要求平级成员通过协调者交接。** 两种模式共享黑板、调度器、Git 快照和验收规则。切换模式改变点名路由，不会改变工作项的负责人或派发轮次。

## 1. 本次升级概览

本文在 2026-12-13 的 Swarm 架构基础上加入可选的 PDCA 循环。**模式决定谁可以点名谁，PDCA 决定何时可以派发、验收和结束。** 两种模式都可启用 PDCA，默认关闭。

| 能力 | 升级后的行为 | 详见 |
| --- | --- | --- |
| 派发策略记忆 | 按协调者的 Provider 保存可派发 Agent、模型和返回契约。仅新任务自动恢复，已有任务保留自己的配置。 | §2.1 |
| 成员与队列 | 并发加人时复查名额和重名。机器满载继续等，确定无法启动则释放名额并通知上级。迁移预检失败不中断当前回合。 | §2.1 |
| 工作项验收 | 报告绑定 `workId + attempt`，改派后旧报告失效。正常结束 Swarm 前，所有跟踪项都须验收或说明理由后取消。 | §2.5 |
| PDCA 循环 | 协调者先规划，再派发、统一验收并复盘。逐轮比较计划与改进，写入项目共享记忆，达到任一上限即退出。 | §2.6 |
| 点名与切换 | `@coordinator` 精确匹配。切换模式时按收件人处理未投递点名，保留合法消息，其余通过 `[handoff]` 转交协调者。 | §3 |
| 唤醒与重试 | 任务接受提示后再推进游标。投递失败保留未读，最多尝试三次。回复旧任务不会跳过回合中刚到的点名。 | §4.1–4.3 |
| 重启恢复 | 先追加日志再发布工作变更。重载时重建报告归属和转交记录，损坏的黑板保留可读历史并禁止追加。 | §2.2、§4.5 |

后端入口见 [swarm.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm.rs)。工作项验收、点名转交和投递确认分别由 [assignments.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm/assignments.rs)、[routing.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm/routing.rs) 和 [delivery.rs](../../src/ThoughtWorks/crates/ide-agent/src/swarm/delivery.rs) 处理。

## 2. 共享架构与派发流程

`SwarmMode` 定义在 [settings.rs](../../src/ThoughtWorks/crates/ide-core/src/settings.rs)。新建任务可指定 `swarmMode`，省略时沿用「设置 → Agents → Swarm」中的 `agents.swarm.defaultMode`，默认值为 `blackboard`。

```mermaid
flowchart TD
    C["协调者和成员 · 独立 AgentTask"] --> IP["本地 ThoughtAgent · 进程内调用"]
    C --> MCP["外部 CLI 或远端成员 · ThoughtWorksSwarm 私有 MCP"]
    IP --> HOME["所属窗口的 AgentManager"]
    MCP --> HOME
    OTHER["其他窗口的 AgentManager"] -->|"swarm_home"| HOME
    HOME --> TOOL["swarm_tool_for_seat · 身份、点名和契约校验"]
    TOOL --> STORE["board.jsonl 帖子日志 · state.json 状态快照"]
    TOOL -->|"Notify"| SCHED["swarm_tick · 调度与定时检查"]
    SCHED --> GIT["Git 分支快照同步"]
    GIT -->|"member_prompt"| C
    TOOL --> BUS["Swarm / SwarmPost / SwarmRemoved"]
    SCHED --> BUS
    BUS --> UI["Tauri IPC → Zustand → 黑板、概览与拓扑图"]
```

### 2.1 派发策略与成员生命周期

#### 可派发 Agent 的配置

[DispatchableAgentsPicker](../../src/ThoughtWorks/src/features/agents/DispatchableAgentsPicker.tsx) 通过 [dispatchPolicyMemory.ts](../../src/ThoughtWorks/src/features/agents/dispatchPolicyMemory.ts) 把 `ThoughtDispatchPolicy` 存入 `persistentState` 的 `thoughtworks.agents.dispatchPolicy.v1`，按协调者的 **Provider ID** 分开保存。更换同一 Provider 下的模型仍使用同一份记忆。

- **新任务**开启 Swarm 后，草稿为空时恢复对应策略。切换协调者时，如果草稿仍等于上一位协调者的已保存策略，就随新选择切换。草稿已有独立配置时保留原值。
- **已有任务**打开会话或切换 Provider 时不自动回填。手动编辑会同时记住偏好，并经 `set_dispatch_policy → sync_swarm_policy` 更新该 Swarm。概览中的策略仅供查看。
- **重置**清除当前 Provider 的记忆，恢复默认候选范围。空名单表示不额外限制可用 Agent，显式名单则只允许已启用的条目。机器配置、安装情况与并发配额仍然适用。

后端用同一策略过滤 `swarm({"action":"agents"})` 和校验 `add`。省略 `agent` 时，继承添加者的 Provider，仍要通过校验。模型选择顺序为成员显式指定、策略中的 Provider 规则、Swarm 设置中的预设。

成员提交 `[report]` 或 `[done]` 时，优先使用该 Provider 的返回契约，其次用默认契约。格式、必填字段或长度校验失败时，严格模式拒绝整帖，非严格模式保留报告及校验结果，另发 `[warning]`。

#### 工作区与并发限制

每名已启动成员都有独立的 `AgentTask`、上下文、Provider、模型和推理强度。正常回合结束后进入 `Ready`，可由点名或用户消息再次唤醒。协调者还会收到全员空闲提醒。

| 工作区 | 执行位置与用途 |
| --- | --- |
| `Own`（默认） | 在独立 Git worktree 和专属分支修改代码。 |
| `Shared` | 在已有工作目录中审查或测试，同目录内的其他成员可能同时改文件。 |
| `Scratch` | 在独立临时目录中执行无需 Git 同步的调研或计算。 |

**成员上限与机器并发分别计算。** 每个 Swarm 最多有 8 名未移除的 worker（`MAX_WORKERS`），含助手和排队成员，不含协调者。`place` 自动选机时优先本机，其次选剩余槽位最多的可用远端。指定机器的成员只等待该机。

| 场景 | 处理规则 |
| --- | --- |
| 并发添加 | `validate_members` 先校验整批，探测机器后在锁内再次检查重名和剩余名额，防止两个请求拿到同一名字或最后一个位置。 |
| 等待启动 | 有合适机器但已满时保持 `queued`。若机器被禁用、Agent 消失等导致 `place` 返回错误，`drop_unstarted` 移除未启动成员、释放名称和名额，并向直属上级发 `[error]`。 |
| 跨机迁移 | 先检查目标槽位和分支条件。跨窗口成员不可迁机，本地 `Shared` 或缺少独立分支的非 `Scratch` 成员不可移到远端。通过预检后才结束当前回合并同步提交。 |
| 停止或删除 | 主动停止会尝试中断工作成员，避免把被停止的回合误报为 `[silent]`。删除成员任务时，所属管理器核对任务 ID 后将该成员及其助手移出。删除协调者任务会连同黑板一起移除整个 Swarm。 |

### 2.2 双文件持久化与逻辑时钟

每个 Swarm 在 `<store>/swarms/<swarm_id>/` 下保存两份文件。

- `state.json` 是版本 2 的状态快照，含 `mode`、`state`、`policy`、可选的 `pdca`、`head`、成员名单及各成员的 `briefSeq`、`readSeq`、`wokenSeq`、`postSeq`。单文件由 `ide_vfs::write_atomic` 替换。日常保存失败会记日志，模式切换的写入顺序见 §3.2。
- `board.jsonl` 按行追加，`seq` 是全群递增的帖号。每行保留公开的 `SwarmPost` 字段，可另带服务端写入的 `assignment` 元数据，记录显式重派、取消、报告归属、登记工作时的 PDCA 轮号或模式切换时的转交。正文无需嵌入这些字段，旧记录也可加载。
- 加载时按日志顺序重建工作项、报告归属和按收件人记录的转交索引。旧日志可从首次登记、换人或重新打开的帖号推导轮次，普通历史回帖不会自动成为绑定报告。完整的旧版日志可迁移到版本 2，迁移时会将系统作者 `openidea` 规范为 `thoughtworks` 并补齐帖子类型。

### 2.3 双通道私有工具接入

`swarm.rs` 的 `tool_schemas()` 定义三个工具，调用身份由当前成员会话提供。

| 工具 | 用法 |
| --- | --- |
| `swarm` | `add`、`track`、`pdca`、`status`、`remove`、`agents`、`guide`。只有协调者可调用 `track` 和 `pdca`。 |
| `post_message` | `text` 必填。点名触发调度，绑定报告需同时提供 `workId` 和整数 `attempt`。 |
| `read_board` | 无参数读未读帖，`since` 读指定帖号之后的内容，`seq` 取一帖全文。每页最多 30 条。多帖正文的 60,000 字符是软预算。超出剩余预算的帖子按 `max(剩余预算, 6000)` 截取，整页可能超过 60,000 字符。 |

本地 `ThoughtAgent` 通过进程内的 `AgentManager::swarm_tool()` 访问。外部 CLI 和远程成员可通过私有 [ThoughtWorksSwarm MCP 服务](../../src/ThoughtWorks/crates/ide-agent/src/swarm_mcp.rs) 访问，使用与 `Peer` 生命周期绑定的 Bearer Nonce，支持 HTTP、stdio 桥接与 SSH 反向端口转发。

`add` 可用 `window` 指定受信任的 IDE 窗口，支持窗口标签、项目名或根路径。跨窗口成员在目标窗口创建任务，工具调用由 `AgentDispatcher::swarm_home` 转回持有黑板的管理器。指定其他窗口时不能同时指定远端机器。

### 2.4 Git 分支快照

远端成员结束回合或调度器准备唤醒成员时，`pull_members` 先拉取远端提交。唤醒前，`push_to_member` 为接收方同步**已提交**的分支快照。

- 同一 Git 仓库按 `git-common-dir` 判断。本地 `Own` / `Shared` 通过 `git update-ref --stdin` 批量更新 `refs/swarm/heads/<branch>`，接收者可用 `git log swarm/heads/<branch>` 或 `git show` 审阅。远端通过 SSH 同步。
- 跨窗口且仓库不同时，成员使用目标项目的 `Shared` 或 `Scratch` 目录，双方通过黑板交换结论和差异。快照同步不会自动合并分支。

### 2.5 从派发到验收

**任务接收提示**只说明消息已送达或排队，**成员提交报告**留下本轮证据，**协调者验收**才表示该项工作通过。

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

**2. 负责人核对轮次，提交绑定报告。** `api` 开工前查状态并记下工作项 ID 和当前轮次，完成后把 `workId` 和 `attempt` 放在工具参数顶层。下例假设未配置额外的返回格式契约。

```text
swarm({"action":"status"})
post_message({"workId":"login","attempt":41,"text":"@coordinator [report] 登录成功和密码错误两项测试均通过。"})
```

报告写入 #43，`reportSeq` 变为 43。工作项仍为 `running`。当前负责人仅能在 Swarm 运行且本轮未关闭时提交一份带非空证据的 `[report]` 或 `[done]`。本轮尚未关闭时重发相同正文返回原帖号，改写已绑定的报告会被拒绝。补充解释可发普通帖。两个绑定参数只传一个会报错，两个都省略的普通回帖不能用于验收。收到过期轮次错误时先查状态，切勿给旧成果换上新轮次。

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

- **改派**。保留 `id`，改给活跃成员 `review`。换人、重新打开已关闭项或显式 `reassign:true` 会以新登记帖号开启新轮次并清空 `reportSeq`。由同一负责人返工时须显式重派。普通进度更新保留原轮次和报告。下例改派写入 #44，需按新轮次重新报告和验收。

  ```text
  swarm({"action":"track","items":[{"id":"login","thread":"认证","title":"验证登录","owner":"review","state":"running","attempt":41,"reassign":true}]})
  post_message({"text":"@review 请独立复核登录，工作项 login，轮次 44。"})
  ```

- **取消**。保留原负责人，提交 `done`、`cancelled:true` 和非空原因。取消允许没有报告，状态中保留取消标记。原负责人已离队时可改派或取消。

  ```text
  swarm({"action":"track","items":[{"id":"login","thread":"认证","title":"验证登录","owner":"api","state":"done","attempt":41,"cancelled":true,"summary":"本次发布已移除登录功能。"}]})
  ```

**4. 未开启 PDCA 时，协调者关闭 Swarm。** 下面沿用验收分支。所有工作项均为 `done` 后，由协调者发一条以小写 `[done]` 开头、全文不点名的普通帖。未登记工作项的 Swarm 也可直接关闭。

```text
post_message({"text":"[done] 登录验证已验收，测试结果见 #43。"})
```

`planned`、`running`、`inReview`、`blocked` 都会阻止关闭，错误中会列出未结项。即使 `blocked` 没有 `waitingOn` 也需处理。未启用 PDCA 时，已结束的 Swarm 登记新的未结工作或重开工作后会回到 `Running`。用户已停止的 Swarm 须先恢复，才能登记、提交绑定报告或关闭。

### 2.6 可选的 PDCA 循环与逐轮报告

#### 入口与配置

在新任务或已有协调者会话中打开 Swarm，选择 Blackboard 或 Conductor。桌面勾选 **PDCA** 后会展开上限，之后可用右侧箭头修改。手机端在「智能体设置」底部配置。首次勾选默认 **3 轮**，Token 和时长不限。Swarm 结束后，PDCA 设置只读。

新任务向 `NewAgentTask` 传以下字段即可同时限制轮次、Token 和时间。

```json
{
  "swarm": true,
  "swarmMode": "conductor",
  "swarmPdca": { "enabled": true, "maxRounds": 3, "maxTokens": 50000000, "maxHours": 5 }
}
```

已有会话通过 `agent_set_swarm` 更新。外层 `enabled:true` 保持 Swarm 开启，`mode:null` 保留路由模式。传完整的 `pdca` 配置替换上限，省略或传 `null` 保留原配置，切模式也不重置历史。显式传 `"pdca":{"enabled":false}` 关闭循环，保留配置与已有报告，重新启用时按原进度继续。旧快照没有 `pdca` 时沿用 §2.5 的行为。

关闭整个 Swarm 会删除黑板。已添加工作成员、已提交计划或已有退出记录时，系统会锁定 Swarm 总开关。即使首轮在添加成员前就被限额中断，报告也会保留。需要停用尚未结束的循环时，单独取消勾选 PDCA。

| 上限 | 可选值 | 退出时点 |
| --- | --- | --- |
| `maxRounds` | 1–8 的整数 | 允许最后一轮完成 A，禁止再开新轮。若把上限调到小于当前轮次，立即结束。 |
| `maxTokens` | 10、50、100、300、500 百万，接口传实际 Token 数 | 累计已结算量达到上限。并行请求和迟到的结算可能使实际用量超出上限。 |
| `maxHours` | 2、3、5、6、8、12、18、24 小时 | 从首次启用开始计算墙钟时长，含等待、停止、重启及关闭后再启用之间的间隔。 |

启用时至少选一项，**任何一项触发即退出**。未选的维度没有隐含上限。只按 Token 限制且驱动未提供完整用量时，可能迟迟无法触发退出，建议同时限制轮次或时长。

#### 协调者如何推进一轮

[状态机](../../src/ThoughtWorks/crates/ide-agent/src/swarm/pdca.rs) 的 `phase` 表示下一次应提交的阶段。只有当前协调者可用 `swarm` 的 `pdca` 动作推进阶段。字段放在顶层，每个文本最多 20,000 个 Unicode 字符。轮次不符、重复提交、跳阶段、缺必填内容或夹带其他阶段内容均会被拒绝。**PDCA 的 `round` 从 1 开始，工作项的 `attempt` 仍取登记帖号。**

1. **P · 规划**。先读 `status`，梳理需求、范围、依赖、负责人和验收标准。后续轮要说明如何回应上一轮反馈。

   ```text
   swarm({"action":"status"})
   swarm({"action":"pdca","round":1,"phase":"plan","plan":"api 验证登录成功和超时。review 复核两项证据，协调者在合并后跑集成测试。"})
   ```

2. **D · 执行**。此时才可用 `add`、`track` 和成员点名派发，独立任务可并行，有依赖的按序交接。按 §2.5 第 1–3 步登记、绑定报告、验收或说明原因后取消。每轮要登记成员工作，复用已关闭的 ID 要重新打开并使用新 `attempt`。提交执行记录前，须关闭全部工作项、处理完排队和在途派发，并等所有工作成员结束当前回合。异步添加成员时若轮次已变，查 `status` 后按最新计划重新派发。
3. **C · 统一验收**。协调者按计划验证集成结果，记录命令、结果、失败原因及遗漏。成员报告和单项验收不能代替这一步。提交 D、C、A 时都会复查成员是否空闲。若有成员还在工作、等待输入或状态无法确认，处理后再提交，避免验证期间代码继续变动。
4. **A · 反思改进**。提交可复用的改进、结论和决策。选 `continue` 必填 `feedback`，选 `finish` 可省略。协调者不再另发 `[done]`。

   以下是假定 D 已按上述流程验收后的三次调用。实际使用时填入真实证据。

   ```text
   swarm({"action":"pdca","round":1,"phase":"do","execution":"api 补齐成功和超时用例，review 复核通过，两项工作均已验收。"})
   swarm({"action":"pdca","round":1,"phase":"check","verification":"pnpm test login 集成测试 2 项通过，尚未覆盖超时后的重试。"})
   swarm({"action":"pdca","round":1,"phase":"act","improvement":"用可控时钟模拟超时，避免真实等待。","conclusion":"两条主路径通过，重试风险待验证。","decision":"continue","feedback":"补测超时后重试，确认只创建一个会话。"})
   ```

[运行时](../../src/ThoughtWorks/crates/ide-agent/src/swarm/pdca_runtime.rs) 先保存阶段快照，再发布更新。允许继续时创建下一轮空报告，并追加只点名协调者的系统反馈帖。协调者结束当前回合，收到唤醒后查 `status`，从新一轮 P 开始。即使反馈正文提到其他成员，也不会因此派发。两种路由模式都沿用 §3 的成员权限。

主动结束记为 `completed`。即使协调者建议继续，达到轮次上限也会记为 `maxRounds`。若中途达到用量或时长上限，独立监控和工具入口会检查限额，停止派发并尝试中断回合，保留未结工作及部分报告。此时 `decision` 为空，`exitReason` 记为 `maxTokens` 或 `maxHours`。**Swarm 显示 Done 只说明循环结束**，要结合验收记录和中断阶段判断成果。终态不能恢复或重开。

#### 查报告、核对用量与恢复

- 打开 **Swarm → 概览 → PDCA 逐轮报告**。顶部显示累计用量和实际状态，展开任一轮查看起止时间、当轮消耗、四阶段原文、结论、反馈和共享记忆写入结果。从第二轮起勾选对比选项，查看相对上一轮的计划及改进增删，窄屏改为上下排列。未提交的阶段保留空缺。完整历史由 [报告组件](../../src/ThoughtWorks/src/features/agents/SwarmPdcaReports.tsx) 直接读取 `AgentSwarm.pdca.rounds`，无须从帖子推断阶段。
- 启用时 `status` 返回当前轮次、阶段、上限、累计计量、退出原因、最近两轮 `recentRounds` 及未写入的轮号 `unsavedMemoryRounds`。响应丢失先查状态，再决定是否重交。A 已记录但反馈帖缺失时，调度器会尝试补发。系统帖可能被截断，完整反馈以报告为准。
- [计量与记忆](../../src/ThoughtWorks/crates/ide-agent/src/swarm/pdca_ledger.rs) 按协调者和成员各自发起 `session/prompt` 时的轮次记账，跨窗口汇总到所属 Swarm，迟到的结算仍归原轮。ACP 优先取 `usage.totalTokens`，否则累加输入与输出，不重复加缓存读取和思考量。原生 Codex 使用线程累计用量的差值，缺少可靠基线时只计可核验部分。原生 Claude 累加 `result.usage` 的输入、输出、缓存读取和创建量。进行中的请求尚未结算，缺失或部分用量会标记 `tokensIncomplete`。上下文占用和任务最后一次统计不能代替累计消耗。
- 完成 A 后直接向协调者项目的共享 Memory 写入改进、结论和反馈，勿填入密钥等敏感内容。写入键由 Swarm ID、PDCA 开始时间和轮号构成。报告的 `memoryId` 表示已写入，`memoryError` 保留失败原因。重启后尚无写入结果的记录会尝试补写。若已明确失败，恢复存储后由协调者调用 `swarm({"action":"pdca","round":1,"retryMemory":true})`，替换成实际轮号。重试复用同一键，不推进阶段，也不重复派发。

#### 验证路径

在 `src/ThoughtWorks` 执行以下检查。后端覆盖状态迁移、调度、跨窗口记账和共享记忆，前端覆盖配置与逐轮报告。

```sh
cargo test -p ide-agent --lib pdca
pnpm exec vitest run src/features/agents/SwarmPdcaSettings.test.tsx src/features/agents/SwarmPdcaReports.test.tsx src/features/agents/SwarmComponents.test.tsx
```

手工验证时，在两种模式下各设置 2 轮，保持其他维度不限。首轮选择继续，确认第二轮能读到反馈且计划对比可见。第二轮再次建议继续，核对实际退出原因是轮次上限，并在项目 Memory 中查验两轮写入键。关闭 PDCA 的对照任务仍可按 §2.5 结束。

## 3. Blackboard 与 Conductor 的路由差异

| 维度 | Blackboard（黑板模式，默认） | Conductor（指挥家模式） |
| --- | --- | --- |
| 普通成员 | 可直接点名同伴、组或 `@all` | 可点名协调者、直属上级和自己添加的直属助手。禁止点名平级成员和 `@all`。 |
| 协调者 | 可点名任意成员、组或 `@all` | 同左，并负责在平级成员之间转交工作。 |
| 开发与评审 | `api → review → api` | `api → coordinator → review`，返工意见也经协调者转达。 |
| 非法点名 | 名字无匹配时仍可发帖，工具提示无人被该名字唤醒。 | 普通成员只要有一个点名未通过校验，就拒绝整帖，不写入黑板。 |

### 3.1 新帖的点名校验

`post_message` 在写入前调用 `validate_conductor_mentions`。`coordinator_guide` 和 `member_preface_in` 将各自的交接规则注入任务的 `shell_context`。

两种模式下，后端都将 **`@coordinator` 精确匹配到协调者**。新帖校验、自动投递和历史转交都遵循这一规则。即使存在 `coordinator-1`，成员也能向协调者正常回报，且该回报不会因 `@coordinator` 唤醒 `coordinator-1`。要点名这名成员，可在路由允许时使用 `@coordinator-1`。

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

已有 Swarm 中，只有未归档的本地协调者任务可通过 `set_task_swarm` 切换模式。切换后会更新协调者的 `shell_context`。成员无需重启会话，新帖立即按当前模式校验，可调用 `swarm({"action":"guide"})` 查看规则。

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

### 3.3 拓扑图能看到什么

[swarmFlowLayout.ts](../../src/ThoughtWorks/src/features/agents/swarmFlowLayout.ts) 按 `parent` 分层，实线表示归属。节点可拖动，消息边按方向合并近期点名。Blackboard 可绘制同层弧线，Conductor 仅绘制直属父子间的消息边。

**拓扑图不能用作投递回执。** 例如，助手直接向协调者回报是合法的，但两者若隔了一层，Conductor 视图不会画出这条边。图中也会跳过系统帖。[swarmBoard.ts](../../src/ThoughtWorks/src/features/agents/swarmBoard.ts) 仍按数字后缀展开组名，筛选结果可能把 `coordinator-1` 列为 `@coordinator` 的收件人，后端不会据此唤醒它。

核对转交时应查看黑板原帖和 `[handoff]` 通知，核对绑定报告时应查 `status` 中的 `reportSeq`。

## 4. 从发帖到唤醒

### 4.1 端到端时序图

```mermaid
sequenceDiagram
    participant A as 发帖成员
    participant M as AgentManager
    participant D as 日志与快照
    participant S as 调度器
    participant B as 接收任务

    A->>M: post_message
    M->>M: 校验身份、路由、报告和结束条件
    M->>D: 追加 board.jsonl
    D-->>M: 追加成功
    M->>D: 更新状态后尝试保存 state.json
    M->>M: 发布 SwarmPost 和 Swarm 事件
    M->>S: kick.notify_one()
    S->>S: 预约唤醒，保留原游标
    S->>S: 同步 Git 并复核预约
    S->>B: member_prompt()
    alt 任务接受或排队，预约仍有效
        B-->>S: Ok
        S->>D: 按预约快照推进游标并尝试保存
        S->>S: 发布 Swarm 事件
    else 投递失败，预约和游标仍有效
        B-->>S: Err
        S->>S: 保留未读，退避重试或发出告警
    else 预约已失效
        S->>S: 忽略旧结果，后续调度重新判断
    end
```

### 4.2 写入、发布与读点

1. `prepare_post` 去除首尾空白，保留前 20,000 个字符。点名、标签和关闭判定使用这份实际存储的正文。工作项更新帖不提取点名或标签。
2. `post_message` 校验活跃成员身份和路由。绑定报告还要匹配工作项、当前负责人及轮次。为成员配置了返回契约时，`[report]` 和 `[done]` 的正文仍需通过相应检查。严格模式拒绝不合规的报告，非严格模式可附加警告帖。
3. `record_post` 在写入关闭帖前检查未结项。普通发帖与 `track` 先追加日志，成功后才更新派发记录和 Swarm 状态。添加成员时也先追加首份任务说明，追加成功后才发布新名单及标题，并将新成员的 `briefSeq`、`readSeq`、`wokenSeq` 初始化为说明帖号。排队成员启动时由首条提示携带说明。
4. `publish_post` 推进 `head` 和作者的 `postSeq`，重置空闲计数。`track` 不推进作者读点。若有尚未投递给作者的点名，普通发帖只将读点推进到最早一条待投递点名的前一帖。否则推进到新帖的前一帖。例如成员在回合中收到 #10 的新点名，再用 #11 回答旧任务，#10 仍可唤醒该成员。
5. 系统尝试保存快照，发送 `SwarmPost` 和 `Swarm` 事件，通知调度器。写入失败时的恢复边界见 §4.5。

### 4.3 调度与投递确认

`start_swarms` 在有活跃成员时运行 `swarm_tick`。每轮处理完毕后，调度器等待新帖通知或最多 800 毫秒的超时。通知可提前结束等待，Git 同步和任务调度也会占用时间。

#### 第一阶段　检查已结束的回合

- `swarm_step` 跳过正在投递的成员。此前忙碌、现在空闲的远端成员会触发 `Pull`。普通成员的回合以 `Failed` 或 `Limited` 结束时，系统按更新时间去重，向直属上级发 `[error]`。
- 被点名的成员回到 `Ready` 且本轮未发帖时，系统可向上级发 `[silent]` 并附上最多 4,000 字符的最后输出。只有整批点名全为 `@all` 才按纯广播豁免，分页后的定向点名也计入判断。用户主动开始或停止的回合另有豁免。
- 有系统回报时先发帖，后续轮次再唤醒接收者。调度器仅为处于 `Running` 状态的 Swarm 安排新唤醒。

#### 第二阶段　预约点名唤醒

`Run::pending` 查找满足 `seq > max(read_seq, woken_seq)` 且通过 `Run::routed` 的第一条帖子。唤醒正文从 `readSeq` 之后按同一路由规则选取，已转交的点名不会夹在其他合法消息中发给原收件人。忙碌、限流、归档、无可用任务或机器槽位不足的成员暂不投递。协调者不占成员配额，等待重试也不占槽位。

同一成员同时最多有一个有效预约。生成 `Action::Wake` 时记录任务、窗口、模式、游标、黑板最新帖号（`head`）和本批最后一条目标帖。此时游标与忙碌状态保持原值。调度器在锁外执行 Git 同步和 `member_prompt`，推送前后复核预约、成员身份与游标。取消调度会释放预约，停止 Swarm 或移除成员会使旧确认失效。

#### 第三阶段　全员空闲时检查协调者

有未移除的工作成员且无人忙碌时，调度器开始累计空闲轮次。在途投递、等待槽位或退避的点名、待启动的成员以及其他调度动作都会重置计数。在第二次连续空闲检查时，如果协调者为 `Ready` 且没有待处理的直接点名，调度器检查其他作者的未读帖。只要其中有帖号大于 `wokenSeq` 的新帖，`idle_text` 就从 `readSeq` 之后的非本人未读列表取第一页。上一批若未翻完页，首页可能再次展示先前已提示过的帖子。

没有这类新帖时，`stall_notice` 检查未结工作。每次工作项更新最多触发一条 `[stall]` 提醒。等待用户或外部事件的 `blocked` 项应省略 `waitingOn`，这类工作不触发停滞提醒，但仍阻止关闭。若由另一名活跃成员解除阻塞，`waitingOn` 填该成员名。

#### 任务接受后的确认

点名和空闲提醒共用 `Wake::deliver`。**确认表示任务已接受提示，可能仍在排队。** 它不证明模型执行、交付成果或协调者验收。预约仍有效时才标记 `seen.busy`，并将 `wokenSeq` 单调推进到预约时的黑板最新帖号（`head`）。同步期间新到的帖子留给后续调度。

一次唤醒最多展示 30 条，每帖最多引用 6,000 字符。整批装得下时，`readSeq` 单调推进到最后目标帖。超过 30 条时，确认不推进 `readSeq`，成员应按提示调用 `read_board`，再按返回的 `since` 继续翻页。单帖在唤醒提示中被截断时用 `seq` 读取黑板保存的全文。按帖号读取也会推进读点，跳读较新的帖可能跳过较早的点名。

### 4.4 前端事件同步

[swarm.ts](../../src/ThoughtWorks/src/features/agents/swarm.ts) 通过 `agentSwarmList` 初始化列表，并消费 `Swarm`、`SwarmPost` 和 `SwarmRemoved` 事件。打开黑板时，`loadBoard` 按需拉取历史，期间的新帖先放入 `arrivals`。请求返回后，`mergePosts` 按 `seq` 去重、排序。如果成员列表已由事件更新，旧快照不会覆盖它。

### 4.5 故障定位与恢复

| 现象 | 处理方法 |
| --- | --- |
| `member_prompt` 返回错误 | 当前预约和游标仍有效时保留未读，不标记忙碌。通常首次失败后等待 1 秒，第二次失败后等待 4 秒，再由调度器择机重试。追加消息不会重置未读批次的失败计数。退避期间若旧目标帖已被读完或确认，新工作有独立的重试预算。 |
| 系统提示 `Could not wake … after 3 attempts` | 该成员的自动唤醒已暂停。先检查任务、所在窗口和日志，排除故障后由有权限的成员重新发帖点名。新点名必须来自其他非系统作者，且帖号大于失败批次记录的 `head`。空闲检查和系统提醒不会自行解除暂停。也可在客户端停止再恢复 Swarm，这会影响整个 Swarm 并尝试中断各工作成员正在执行的回合。 |
| 切换提示 `Mode unchanged. The handoff exceeds 20000 characters.` | 帖号过于分散，压缩后仍超限。原模式、预约、读点和日志保持不变。请错误消息列出的**各收件人**在自己的会话中调用 `read_board({})`，逐页处理未读点名。例如本页末帖为 #30 时，用 `read_board({"since":30})` 继续。协调者代读只会更新自己的读点。待积压减少后，在协调者任务上重新切换模式。 |
| 切换后协调者没有收到转交提示 | 先在黑板查找 `@coordinator [handoff]` 并按帖号核对原文。新转交可让正在退避的协调者提前重试，但会保留已用次数。若三次尝试都已失败，系统通知和再次切换都不会解除暂停。排除故障后，请另一名成员新发 `@coordinator` 点名帖，或在客户端停止再恢复 Swarm。 |
| 报告被拒绝或响应丢失 | 查 `swarm({"action":"status"})`，核对当前负责人、轮次及 `reportSeq`。若已有报告，按该帖号查证。仍在原轮次且工作未关闭时，可重发相同报告。若已改派，把旧证据作为普通说明交给协调者。 |
| 重启后状态与帖子不一致 | 加载时取快照中的 `head` 与可解析帖号的最大值作为 `head`。只对超过原快照 `head` 的尾帖重放工作重开和 Swarm 关闭，保留用户已保存的 `Stopped`。重载后核对成员名单和工作项，按最新轮次继续。 |
| 提示 `Cannot safely append` | 暂停写入，备份 Swarm 目录。检查 `board.jsonl` 的损坏行或残缺末行，修复或从可信备份恢复后重新加载项目，再用 `status` 和 `read_board` 核对。不要直接删掉未确认的工作记录。 |

快照和日志没有跨文件事务。普通发帖、工作登记和首份任务说明追加失败时会返回错误。普通系统提醒采用尽力写入，落盘失败仍可能在当前会话中可见。模式切换的转交通知必须先成功追加。

投递预约、退避与耗尽标记只保存在内存中。任务接受后若快照尚未保存就崩溃，重启可能重复投递。已经进入任务队列的提示也无法靠作废预约撤回。处理有副作用的工作前，应再次核对工作项轮次和实际执行结果。

## 5. 如何选择协作模式

| 决策因素 | Blackboard（默认） | Conductor |
| --- | --- | --- |
| 适用场景 | 开发与审查反复验证、并行调研、直接对齐接口 | 阶段依赖明确、跨团队交接、需要统一裁决的集成任务 |
| 交接成本 | 同伴直达，减少中转。频繁广播或反复互相点名会增加回合数。 | 同伴交接多一轮转达。并发汇报多时，协调者可能成为瓶颈。 |
| 协调者职责 | 定期查看进展、处理分歧，按当前轮次验收。 | 组织转交、安排返工，同样按当前轮次验收。 |

同一任务可以先用 Conductor 确定分工，再用 Blackboard 让作者和评审直接协作。切回 Conductor 时，先检查 `[handoff]` 并核对在途任务，再按 `status` 中各项的 `reportSeq` 复核证据。只需改变沟通路径时切换模式，需要改变负责人或让同一人返工时用 `track` 开启新轮次。
