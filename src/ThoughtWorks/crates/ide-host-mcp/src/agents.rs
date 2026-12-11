//! Cross-window multi-agent dispatcher MCP tools for ThoughtWorker.
//!
//! Exposed on the built-in IDE MCP server so ThoughtWorker backed by any external CLI
//! engine (Claude Code, Codex, Antigravity, Kiro, etc.) can coordinate agents across
//! all open IDE windows identically to built-in `ThoughtEngine`.

use crate::tool::{Call, Output, Param, ParamType, Tool};
use ide_agent::{
    AgentConfigChoice, AgentEntry, AgentPrompt, AgentReturnContract, FeedbackKind, FeedbackSource, Isolation,
    NewAgentTask, ThoughtDispatchPolicy, WaitTaskResult, WorkflowControlAction, WorkflowPlanSpec,
};
use ide_core::IdeError;
use serde_json::{Value, json};

pub fn tools() -> Vec<Tool> {
    vec![
        agent_list_windows(),
        agent_list_providers(),
        agent_list_tasks(),
        agent_spawn(),
        agent_dispatch(),
        agent_wait(),
        agent_stop(),
        agent_read_output(),
        agent_relay_message(),
        workflow_plan_graph(),
        workflow_execute_graph(),
        workflow_get_graph(),
        workflow_node_feedback(),
        workflow_control_graph(),
    ]
}

fn caller_task_and_policy(call: &Call) -> (Option<String>, Option<ThoughtDispatchPolicy>) {
    let task_id = call.caller_session.as_ref().and_then(|s| s.task_id.clone());
    let policy = task_id
        .as_deref()
        .and_then(|id| call.host.agent_dispatcher.task_dispatch_policy(id, Some(call.window())));
    (task_id, policy)
}

fn agent_list_windows() -> Tool {
    Tool::new(
        "agent_list_windows",
        "List all open ThoughtWorks IDE windows registered in the cross-window AgentDispatcher \
         (window label, project name, root path, trust status, and active/busy task counts).",
        |call| async move {
            let current = call.window().to_owned();
            let windows = call.host.agent_dispatcher.list_windows(Some(&current));
            Output::json(json!({
                "currentWindow": current,
                "windows": windows,
            }))
        },
    )
}

fn agent_list_providers() -> Tool {
    Tool::new(
        "agent_list_providers",
        "List all configured coding agents in a window (defaults to the current window) with their id, \
         name, installed status, and available models.",
        |call| async move {
            let window_arg = call.opt_str("window")?;
            let (_, policy) = caller_task_and_policy(&call);
            let (win, raw) = call.host.agent_dispatcher.list_providers(window_arg.as_deref(), Some(call.window()))?;
            let providers: Vec<Value> = raw
                .into_iter()
                .map(|p| {
                    let models: Vec<Value> = p
                        .config
                        .iter()
                        .find(|o| o.category.as_deref() == Some("model"))
                        .map(|o| o.values.iter().map(|v| json!({ "value": v.value, "name": v.name })).collect())
                        .unwrap_or_default();
                    let dispatchable = policy
                        .as_ref()
                        .map(|pol| pol.is_provider_allowed(&p.id))
                        .unwrap_or(p.id != "thought-agent");
                    let rule = policy.as_ref().and_then(|pol| pol.rule_for(&p.id));
                    let contract = policy.as_ref().and_then(|pol| pol.effective_contract(Some(&p.id), None));
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "driver": p.driver,
                        "installed": p.installed,
                        "dispatchable": dispatchable,
                        "roleHint": rule.and_then(|r| r.role_hint.as_deref()),
                        "returnContract": contract,
                        "models": models,
                    })
                })
                .collect();
            Output::json(json!({
                "window": win.window,
                "projectName": win.project_name,
                "projectRoot": win.project_root,
                "providers": providers,
            }))
        },
    )
    .param(Param::optional(
        "window",
        ParamType::String,
        "Optional target window label, project name, or project root path (defaults to current window).",
    ))
}

fn agent_list_tasks() -> Tool {
    Tool::new(
        "agent_list_tasks",
        "List agent tasks across all open windows (default) or within a specific window, including each task's \
         window, projectName, id, provider, title, status, and error.",
        |call| async move {
            let window_arg = call.opt_str("window")?;
            let all_windows = call.flag("allWindows", window_arg.is_none())?;
            let provider = call.opt_str("provider")?;
            let status = call.opt_str("status")?;
            let include_archived = call.flag("includeArchived", false)?;
            let items = call.host.agent_dispatcher.list_tasks(
                window_arg.as_deref(),
                Some(call.window()),
                all_windows,
                provider.as_deref(),
                status.as_deref(),
                include_archived,
            )?;
            let tasks: Vec<Value> = items
                .into_iter()
                .map(|item| {
                    let t = item.task;
                    json!({
                        "id": t.id,
                        "window": item.window,
                        "projectName": item.project_name,
                        "projectRoot": item.project_root,
                        "currentWindow": item.current,
                        "provider": t.provider,
                        "title": t.title,
                        "status": t.status,
                        "model": t.model,
                        "isolation": t.isolation,
                        "error": t.error,
                    })
                })
                .collect();
            Output::json(json!({ "tasks": tasks }))
        },
    )
    .param(Param::optional(
        "window",
        ParamType::String,
        "Optional window label, project name, project root path, or `all`.",
    ))
    .param(Param::optional(
        "allWindows",
        ParamType::Boolean,
        "When true (default if `window` is omitted), list tasks across every open window.",
    ))
    .param(Param::optional("provider", ParamType::String, "Optional provider id filter."))
    .param(Param::optional("status", ParamType::String, "Optional task status filter."))
    .param(Param::optional("includeArchived", ParamType::Boolean, "Include archived tasks (default false)."))
}

fn agent_spawn() -> Tool {
    Tool::new(
        "agent_spawn",
        "Start a new worker agent task in the current window or another open trusted window (`window`). \
         When wait=true (default), waits for the turn to complete and returns the agent's reply directly.",
        |call| async move {
            let provider = call.str("provider")?;
            let mut prompt_text = call.str("prompt")?;
            if provider.trim().is_empty() || prompt_text.trim().is_empty() {
                return Err(IdeError::invalid("provider and prompt are required"));
            }
            let (_, policy) = caller_task_and_policy(&call);
            if let Some(pol) = &policy
                && !pol.is_provider_allowed(&provider)
            {
                return Err(IdeError::invalid(format!(
                    "agent `{provider}` is not enabled in ThoughtWorker's Dispatchable Agents policy"
                )));
            }
            let explicit_contract: Option<AgentReturnContract> = call
                .args
                .get("returnContract")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok());
            let effective_contract = match &policy {
                Some(pol) => pol.effective_contract(Some(&provider), explicit_contract.as_ref()),
                None => explicit_contract.map(|c| c.normalized()).filter(|c| !c.is_empty()),
            };
            if let Some(contract) = &effective_contract {
                let contract_text = contract.render_prompt_instructions();
                if !contract_text.is_empty() {
                    prompt_text.push_str("\n\n");
                    prompt_text.push_str(&contract_text);
                }
            }
            let rule = policy.as_ref().and_then(|p| p.rule_for(&provider));
            let window_arg = call.opt_str("window")?;
            let instructions = call.opt_str("instructions")?;
            let model = call.opt_str("model")?.or_else(|| rule.and_then(|r| r.model.clone()));
            let isolation = match call.opt_str("isolation")?.as_deref() {
                Some("worktree") => Isolation::Worktree,
                Some("local") => Isolation::Local,
                _ => rule.and_then(|r| r.isolation).unwrap_or(Isolation::Local),
            };
            let wait = call.flag("wait", true)?;
            let timeout_secs = wait_timeout(call.opt_i64("timeoutSecs")?);

            let mut config = Vec::new();
            if let Some(model_val) = model.filter(|m| !m.trim().is_empty()) {
                let model_id = call
                    .host
                    .agent_dispatcher
                    .list_providers(window_arg.as_deref(), Some(call.window()))
                    .ok()
                    .and_then(|(_, ps)| {
                        ps.into_iter()
                            .find(|p| p.id == provider)
                            .and_then(|p| p.config.into_iter().find(|o| o.category.as_deref() == Some("model")))
                            .map(|o| o.id)
                    })
                    .unwrap_or_else(|| "model".to_owned());
                config.push(AgentConfigChoice { id: model_id, value: model_val });
            }

            let req = NewAgentTask {
                provider,
                prompt: AgentPrompt { text: prompt_text, ..Default::default() },
                instructions,
                config,
                isolation,
                ..Default::default()
            };
            let (win, task) = call
                .host
                .agent_dispatcher
                .spawn(window_arg.as_deref(), Some(call.window()), Some(call.window()), Some(&call.client), req)
                .await?;
            if wait {
                let summary = call
                    .host
                    .agent_dispatcher
                    .wait_for_task(&task.id, Some(&win.window), Some(call.window()), timeout_secs, Some(&call.cancel))
                    .await?;
                let mut out = format_wait_result(summary);
                if let Some(contract) = &effective_contract
                    && let Some(raw) = out.get("reply").and_then(Value::as_str).map(str::to_owned)
                {
                    let (eff, val) = contract.validate_and_apply(&raw);
                    out["reply"] = Value::String(eff);
                    out["returnValidation"] = serde_json::to_value(val).unwrap_or(Value::Null);
                }
                return Output::json(out);
            }
            Output::json(json!({
                "window": win.window,
                "projectName": win.project_name,
                "projectRoot": win.project_root,
                "taskId": task.id,
                "provider": task.provider,
                "title": task.title,
                "status": task.status,
                "isolation": task.isolation,
            }))
        },
    )
    .write()
    .param(Param::optional(
        "window",
        ParamType::String,
        "Optional target window label, project name, or project root path (defaults to current window).",
    ))
    .param(Param::required("provider", ParamType::String, "Provider id from `agent_list_providers`."))
    .param(Param::required("prompt", ParamType::String, "Initial prompt/instruction for the agent."))
    .param(Param::optional("instructions", ParamType::String, "Optional extra system instructions."))
    .param(Param::optional("model", ParamType::String, "Optional model id override."))
    .param(Param::optional("isolation", ParamType::String, "`local` (default) or `worktree`."))
    .param(Param::optional("wait", ParamType::Boolean, "Wait for the agent's reply before returning (default true)."))
    .param(Param::optional("timeoutSecs", ParamType::Integer, "Max seconds to wait when wait=true (default 120; 0 = no limit until cancelled)."))
}

fn agent_dispatch() -> Tool {
    Tool::new(
        "agent_dispatch",
        "Send a follow-up prompt to an existing agent task (`taskId`) in the current window or any other open window \
         (auto-resolved by taskId if `window` is omitted). When wait=true (default), waits for its reply.",
        |call| async move {
            let task_id = call.str("taskId")?;
            let prompt_text = call.str("prompt")?;
            if task_id.trim().is_empty() || prompt_text.trim().is_empty() {
                return Err(IdeError::invalid("taskId and prompt are required"));
            }
            let window_arg = call.opt_str("window")?;
            let now = call.flag("now", false)?;
            let wait = call.flag("wait", true)?;
            let timeout_secs = wait_timeout(call.opt_i64("timeoutSecs")?);
            let prompt = AgentPrompt { text: prompt_text, ..Default::default() };
            let (win, _) = call
                .host
                .agent_dispatcher
                .dispatch(
                    &task_id,
                    window_arg.as_deref(),
                    Some(call.window()),
                    Some(call.window()),
                    Some(&call.client),
                    prompt,
                    now,
                )
                .await?;
            if wait {
                let summary = call
                    .host
                    .agent_dispatcher
                    .wait_for_task(&task_id, Some(&win.window), Some(call.window()), timeout_secs, Some(&call.cancel))
                    .await?;
                return Output::json(format_wait_result(summary));
            }
            Output::json(json!({
                "window": win.window,
                "projectName": win.project_name,
                "taskId": task_id,
                "dispatched": true,
                "now": now,
            }))
        },
    )
    .write()
    .param(Param::optional("window", ParamType::String, "Optional target window label, project name, or project root path."))
    .param(Param::required("taskId", ParamType::String, "Target agent task id."))
    .param(Param::required("prompt", ParamType::String, "Prompt text to send."))
    .param(Param::optional("now", ParamType::Boolean, "Interrupt current turn immediately if busy (default false)."))
    .param(Param::optional("wait", ParamType::Boolean, "Wait for reply before returning (default true)."))
    .param(Param::optional("timeoutSecs", ParamType::Integer, "Max seconds to wait (default 120; 0 = no limit until cancelled)."))
}

fn agent_wait() -> Tool {
    Tool::new(
        "agent_wait",
        "Wait concurrently for one or more agent tasks across any open windows to finish their active turns \
         and return their statuses and replies.",
        |call| async move {
            let timeout_secs = wait_timeout(call.opt_i64("timeoutSecs")?);
            let default_window_arg = call.opt_str("window")?;
            let mut targets: Vec<(String, Option<String>)> = Vec::new();
            for id in call.str_list("taskIds")? {
                if !id.trim().is_empty() {
                    targets.push((id.trim().to_owned(), default_window_arg.clone()));
                }
            }
            if let Some(id) = call.opt_str("taskId")?
                && !id.trim().is_empty()
            {
                targets.push((id.trim().to_owned(), default_window_arg.clone()));
            }
            if targets.is_empty() {
                return Err(IdeError::invalid("provide `taskIds` or `taskId`"));
            }
            let results: Vec<Value> = call
                .host
                .agent_dispatcher
                .wait_for_tasks(&targets, Some(call.window()), timeout_secs, Some(&call.cancel))
                .await
                .into_iter()
                .map(|res| match res {
                    Ok(item) => format_wait_result(item),
                    Err((task_id, error)) => json!({ "taskId": task_id, "completed": false, "error": error }),
                })
                .collect();
            Output::json(json!({ "results": results }))
        },
    )
    .param(Param::optional("taskIds", ParamType::StringList, "Task IDs to wait for concurrently across open windows."))
    .param(Param::optional("taskId", ParamType::String, "Single task ID shorthand."))
    .param(Param::optional("window", ParamType::String, "Optional window hint."))
    .param(Param::optional("timeoutSecs", ParamType::Integer, "Max seconds to wait (default 120; 0 = no limit until cancelled)."))
}

fn agent_stop() -> Tool {
    Tool::new(
        "agent_stop",
        "Cancel a running agent task (`taskId`) in any open window, optionally archiving it.",
        |call| async move {
            let task_id = call.str("taskId")?;
            let window_arg = call.opt_str("window")?;
            let archive = call.flag("archive", false)?;
            let (win, _) = call.host.agent_dispatcher.stop(
                &task_id,
                window_arg.as_deref(),
                Some(call.window()),
                Some(call.window()),
                archive,
            )?;
            Output::json(json!({
                "window": win.window,
                "projectName": win.project_name,
                "taskId": task_id,
                "stopped": true,
                "archived": archive,
            }))
        },
    )
    .write()
    .param(Param::optional("window", ParamType::String, "Optional target window label, project name, or project root path."))
    .param(Param::required("taskId", ParamType::String, "Task id to stop."))
    .param(Param::optional("archive", ParamType::Boolean, "Archive the task after stopping (default false)."))
}

fn agent_read_output() -> Tool {
    Tool::new(
        "agent_read_output",
        "Read the status and recent conversation entries/replies of an agent task in any open window.",
        |call| async move {
            let task_id = call.str("taskId")?;
            let window_arg = call.opt_str("window")?;
            let limit = call.opt_i64("limit")?.unwrap_or(12).clamp(1, 40) as usize;
            let (win, task, total, entries) = call.host.agent_dispatcher.read_output(
                &task_id,
                window_arg.as_deref(),
                Some(call.window()),
                limit,
            )?;
            let recent: Vec<Value> = entries.iter().map(format_entry).collect();
            Output::json(json!({
                "window": win.window,
                "projectName": win.project_name,
                "projectRoot": win.project_root,
                "taskId": task.id,
                "provider": task.provider,
                "title": task.title,
                "status": task.status,
                "error": task.error,
                "totalEntries": total,
                "entries": recent,
            }))
        },
    )
    .param(Param::optional("window", ParamType::String, "Optional target window label, project name, or project root path."))
    .param(Param::required("taskId", ParamType::String, "Task id to read."))
    .param(Param::optional("limit", ParamType::Integer, "Number of recent entries to return (1..=40, default 12)."))
}

fn agent_relay_message() -> Tool {
    Tool::new(
        "agent_relay_message",
        "Relay a message from one agent to another agent task (`toTaskId`), supporting cross-window handoffs \
         across open IDE windows.",
        |call| async move {
            let to_task_id = call.str("toTaskId")?;
            let message = call.str("message")?;
            let to_window = call.opt_str("toWindow")?.or(call.opt_str("window")?);
            let from_task_id = call.opt_str("fromTaskId")?;
            let from_window = call.opt_str("fromWindow")?;
            let from_name = call.opt_str("fromName")?;
            let now = call.flag("now", false)?;
            let wait = call.flag("wait", true)?;
            let timeout_secs = wait_timeout(call.opt_i64("timeoutSecs")?);
            let (win, _, entry) = call
                .host
                .agent_dispatcher
                .relay(
                    &to_task_id,
                    to_window.as_deref(),
                    from_task_id.as_deref(),
                    from_window.as_deref(),
                    from_name.as_deref(),
                    Some(call.window()),
                    &message,
                    now,
                )
                .await?;
            if wait {
                let summary = call
                    .host
                    .agent_dispatcher
                    .wait_for_task(&to_task_id, Some(&win.window), Some(call.window()), timeout_secs, Some(&call.cancel))
                    .await?;
                return Output::json(format_wait_result(summary));
            }
            Output::json(json!({
                "window": win.window,
                "projectName": win.project_name,
                "toTaskId": to_task_id,
                "fromLabel": entry.from_label,
                "relayed": true,
            }))
        },
    )
    .write()
    .param(Param::required("toTaskId", ParamType::String, "Recipient agent task id."))
    .param(Param::required("message", ParamType::String, "Message content to relay."))
    .param(Param::optional("toWindow", ParamType::String, "Optional recipient window label, project name, or root."))
    .param(Param::optional("fromTaskId", ParamType::String, "Optional sender agent task id."))
    .param(Param::optional("fromWindow", ParamType::String, "Optional sender window label, project name, or root."))
    .param(Param::optional("fromName", ParamType::String, "Optional sender display label."))
    .param(Param::optional("now", ParamType::Boolean, "Interrupt recipient's current turn if busy (default false)."))
    .param(Param::optional("wait", ParamType::Boolean, "Wait for recipient's reply (default true)."))
    .param(Param::optional("timeoutSecs", ParamType::Integer, "Max seconds to wait (default 120; 0 = no limit until cancelled)."))
}

fn workflow_plan_graph() -> Tool {
    Tool::new(
        "workflow_plan_graph",
        "Plan and validate a formal execution dataflow graph with nodes, directed dataflow edges, explicit wait \
         conditions (`all`, `any`, `quorum`, `allSettled`, `feedbackApproved`), and return contracts.",
        |call| async move {
            let (owner_task_id, policy) = caller_task_and_policy(&call);
            let spec: WorkflowPlanSpec = serde_json::from_value(call.args.clone())
                .map_err(|e| IdeError::invalid(format!("invalid workflow plan spec: {e}")))?;
            let graph = call.host.agent_dispatcher.workflows().plan(
                &call.host.agent_dispatcher,
                spec,
                owner_task_id,
                Some(call.window().to_owned()),
                policy.as_ref(),
            )?;
            Output::json(json!({
                "graphId": graph.id,
                "title": graph.title,
                "status": graph.status,
                "requireApproval": graph.require_approval,
                "nodeCount": graph.nodes.len(),
                "edgeCount": graph.edges.len(),
                "graph": graph,
            }))
        },
    )
    .write()
    .param(Param::required("title", ParamType::String, "Short title for this workflow graph."))
    .param(Param::optional("goal", ParamType::String, "Overall objective of this workflow graph."))
    .param(Param::optional("requireApproval", ParamType::Boolean, "Require explicit user approval before running."))
    .schema_param(
        "nodes",
        true,
        json!({
            "type": "array",
            "description": "Ordered list of workflow nodes (`id`, `title`, `kind`, `provider`, `prompt`, `waitCondition`, `returnContract`, `isolation`, `model`).",
            "items": { "type": "object" }
        }),
    )
    .schema_param(
        "edges",
        false,
        json!({
            "type": "array",
            "description": "Directed dataflow edges (`from`, `to`, `label`, `dataKey`, `extractField`, `condition`, `isFeedbackEdge`).",
            "items": { "type": "object" }
        }),
    )
}

fn workflow_execute_graph() -> Tool {
    Tool::new(
        "workflow_execute_graph",
        "Execute a planned workflow graph strictly via the underlying graph state machine, enforcing wait \
         conditions and return contracts and streaming live progress to the UI.",
        |call| async move {
            let graph_id = call.str("graphId")?;
            let wait = call.flag("wait", true)?;
            let timeout_secs = wait_timeout(call.opt_i64("timeoutSecs")?);
            let dispatcher = call.host.agent_dispatcher.clone();
            let started = dispatcher.workflows().start_execution(dispatcher.clone(), &graph_id, false)?;
            if wait {
                let settled = dispatcher
                    .workflows()
                    .wait_until_settled(&graph_id, timeout_secs, Some(&call.cancel))
                    .await?;
                return Output::json(json!({
                    "graphId": settled.id,
                    "status": settled.status,
                    "feedbackSummary": settled.feedback_summary(),
                    "nodes": settled.nodes.iter().map(|n| json!({
                        "id": n.id,
                        "title": n.title,
                        "status": n.status,
                        "provider": n.provider,
                        "taskId": n.task_id,
                        "output": n.output,
                        "returnValidation": n.return_validation,
                        "error": n.error,
                        "feedbackCount": n.feedback.len(),
                    })).collect::<Vec<_>>(),
                }));
            }
            Output::json(json!({
                "graphId": started.id,
                "status": started.status,
                "started": true,
            }))
        },
    )
    .write()
    .param(Param::required("graphId", ParamType::String, "Workflow graph id returned by `workflow_plan_graph`."))
    .param(Param::optional("wait", ParamType::Boolean, "Wait until the graph settles (default true)."))
    .param(Param::optional("timeoutSecs", ParamType::Integer, "Max seconds to wait (default 120; 0 = unlimited)."))
}

fn workflow_get_graph() -> Tool {
    Tool::new(
        "workflow_get_graph",
        "Read the live state, dataflow payloads, return validations, and collected feedback of a workflow graph.",
        |call| async move {
            let (owner_task_id, _) = caller_task_and_policy(&call);
            if let Some(gid) = call.opt_str("graphId")?.filter(|s| !s.trim().is_empty()) {
                let graph = call
                    .host
                    .agent_dispatcher
                    .workflows()
                    .get(gid.trim())
                    .ok_or_else(|| IdeError::not_found(format!("workflow graph `{gid}` not found")))?;
                return Output::json(json!({
                    "graph": graph,
                    "feedbackSummary": graph.feedback_summary(),
                }));
            }
            let graphs = call.host.agent_dispatcher.workflows().list(owner_task_id.as_deref());
            Output::json(json!({ "graphs": graphs }))
        },
    )
    .param(Param::optional("graphId", ParamType::String, "Optional graph id (omit to list all graphs for this session)."))
}

fn workflow_node_feedback() -> Tool {
    Tool::new(
        "workflow_node_feedback",
        "Submit structured feedback (`approve`, `requestRevision`, `reject`, `comment`, `warning`) on a workflow node.",
        |call| async move {
            let graph_id = call.str("graphId")?;
            let node_id = call.str("nodeId")?;
            let kind: FeedbackKind = call
                .args
                .get("kind")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or(FeedbackKind::Comment);
            let message = call.opt_str("message")?.unwrap_or_default();
            let author = call.opt_str("author")?.unwrap_or_else(|| call.client.clone());
            let rerun = call.flag("rerun", false)?;
            let dispatcher = call.host.agent_dispatcher.clone();
            let graph = dispatcher.workflows().submit_feedback(
                dispatcher.clone(),
                &graph_id,
                &node_id,
                FeedbackSource::Orchestrator,
                author,
                kind,
                message,
                rerun,
            )?;
            Output::json(json!({
                "graphId": graph.id,
                "status": graph.status,
                "feedbackSummary": graph.feedback_summary(),
            }))
        },
    )
    .write()
    .param(Param::required("graphId", ParamType::String, "Workflow graph id."))
    .param(Param::required("nodeId", ParamType::String, "Target node id."))
    .param(Param::required("kind", ParamType::String, "`approve`, `requestRevision`, `reject`, `comment`, or `warning`."))
    .param(Param::required("message", ParamType::String, "Feedback message."))
    .param(Param::optional("author", ParamType::String, "Optional feedback author label."))
    .param(Param::optional("rerun", ParamType::Boolean, "Re-run this node and downstream subgraph with the feedback."))
}

fn workflow_control_graph() -> Tool {
    Tool::new(
        "workflow_control_graph",
        "Control a workflow graph (`pause`, `resume`, `cancel`).",
        |call| async move {
            let graph_id = call.str("graphId")?;
            let action: WorkflowControlAction = call
                .args
                .get("action")
                .cloned()
                .ok_or_else(|| IdeError::invalid("action is required"))
                .and_then(|v| serde_json::from_value(v).map_err(|e| IdeError::invalid(format!("invalid action: {e}"))))?;
            let dispatcher = call.host.agent_dispatcher.clone();
            let graph = dispatcher.workflows().control(dispatcher.clone(), &graph_id, action)?;
            Output::json(json!({
                "graphId": graph.id,
                "status": graph.status,
            }))
        },
    )
    .write()
    .param(Param::required("graphId", ParamType::String, "Workflow graph id."))
    .param(Param::required("action", ParamType::String, "`pause`, `resume`, or `cancel`."))
}

/// MCP callers default to 120s so client-side tool timeouts are not hit; `0` waits until cancelled.
fn wait_timeout(raw: Option<i64>) -> Option<u64> {
    match raw {
        Some(0) => None,
        Some(secs) => Some(secs.max(5) as u64),
        None => Some(120),
    }
}

fn format_wait_result(res: WaitTaskResult) -> Value {
    let recent: Vec<Value> = res.entries.iter().map(format_entry).collect();
    json!({
        "window": res.window,
        "projectName": res.project_name,
        "projectRoot": res.project_root,
        "taskId": res.task_id,
        "provider": res.provider,
        "title": res.title,
        "status": res.status,
        "error": res.error,
        "completed": res.completed,
        "reply": res.reply,
        "entries": recent,
    })
}

fn format_entry(entry: &AgentEntry) -> Value {
    match entry {
        AgentEntry::User { text, steered, .. } => json!({
            "type": "user",
            "steered": steered,
            "text": truncate_chars(text, 2_000),
        }),
        AgentEntry::Agent { text, .. } => json!({
            "type": "agent",
            "text": truncate_chars(text, 4_000),
        }),
        AgentEntry::Thought { text, .. } => json!({
            "type": "thought",
            "text": truncate_chars(text, 500),
        }),
        AgentEntry::Tool { title, kind, status, .. } => json!({
            "type": "tool",
            "title": title,
            "kind": kind,
            "status": status,
        }),
        AgentEntry::Error { message } => json!({
            "type": "error",
            "message": truncate_chars(message, 1_000),
        }),
        other => json!({
            "type": format!("{other:?}").split([' ', '{', '(']).next().unwrap_or("other"),
        }),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ide_host::Host;
    use ide_core::CancellationToken;
    use ide_mcp::ToolRegistry;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_lists_multiple_open_windows_via_dispatcher() {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let proj_a = base.join("alpha");
        let proj_b = base.join("beta");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        let host = std::sync::Arc::new(Host::new(crate::test_host_config(&base)));
        host.open_project("win-a", &proj_a).unwrap();
        host.open_project("win-b", &proj_b).unwrap();

        let registry = crate::Registry::new(host.clone());
        let raw = tokio::task::spawn_blocking(move || {
            registry.call(&proj_a, "agent_list_windows", "{}", CancellationToken::new())
        })
        .await
        .unwrap()
        .unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["currentWindow"], "win-a");
        let windows = parsed["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().any(|w| w["window"] == "win-a" && w["projectName"] == "alpha" && w["current"] == true));
        assert!(windows.iter().any(|w| w["window"] == "win-b" && w["projectName"] == "beta" && w["current"] == false));

        host.close_project("win-a");
        host.close_project("win-b");
    }
}
