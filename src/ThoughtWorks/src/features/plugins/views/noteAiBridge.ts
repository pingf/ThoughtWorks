/**
 * Host-side bridge allowing the official Note plugin (`thoughtworks.note`) to use
 * ThoughtWorks IDE's built-in coding agents for DishUI RichTextEditor AI generation
 * and rewriting — without exposing any credentials to the sandboxed iframe.
 */
import type { AgentConfigChoice, AgentEntry, AgentProvider } from "@/bindings";
import { useAgents } from "@/features/agents/store";
import { entriesKey } from "@/features/agents/model";
import { call, commands } from "@/platform/ipc";

const MSG_LIST_AGENTS = "note-ai:list-agents";
const MSG_GENERATE = "note-ai:generate";
const MSG_CANCEL = "note-ai:cancel";

interface NoteAiModelInfo {
  value: string;
  name: string;
}

interface NoteAiAgentInfo {
  id: string;
  name: string;
  models: NoteAiModelInfo[];
}

interface GeneratePayload {
  type: typeof MSG_GENERATE;
  requestId: string;
  providerId?: string;
  model?: string;
  action?: string;
  mode?: "replace" | "insert";
  prompt?: string;
  selectedText?: string;
  text?: string;
  systemPrompt?: string;
  documentTitle?: string;
}

interface ActiveRequest {
  cancelled: boolean;
  taskId: string | null;
  cleanup: () => void;
}

function modelOptionOf(provider: AgentProvider) {
  return provider.config.find((opt) => opt.category === "model" || opt.id === "model") ?? null;
}

function serializeProviders(providers: AgentProvider[]): {
  agents: NoteAiAgentInfo[];
  defaultProviderId: string | null;
} {
  const installed = providers.filter((p) => p.installed);
  const agents: NoteAiAgentInfo[] = installed.map((p) => {
    const modelOpt = modelOptionOf(p);
    return {
      id: p.id,
      name: p.name,
      models: (modelOpt?.values ?? []).map((v) => ({ value: v.value, name: v.name })),
    };
  });
  const preferred =
    agents.find((a) => a.id === "thought-agent") ??
    agents.find((a) => a.id === "claude") ??
    agents.find((a) => a.id === "antigravity") ??
    agents[0] ??
    null;
  return { agents, defaultProviderId: preferred?.id ?? null };
}

async function resolveProviders(): Promise<AgentProvider[]> {
  const cached = useAgents.getState().providers;
  if (cached.length > 0) return cached;
  return call(commands.agentProviders()).catch(() => []);
}

function extractAgentReply(entries: AgentEntry[] | undefined): string {
  if (!entries || entries.length === 0) return "";
  const parts: string[] = [];
  for (const entry of entries) {
    if (entry.type === "agent" && entry.text) {
      parts.push(entry.text);
    }
  }
  return parts.join("\n\n");
}

function buildWritingPrompt(req: GeneratePayload): string {
  const lines: string[] = [
    "You are an embedded writing assistant inside ThoughtWorks Note (rich-text editor).",
    "Return ONLY the final text ready to be inserted into the note. Do NOT add conversational preamble, explanations, or surrounding markdown code fences.",
    "Do NOT run shell commands, edit repository files, or invoke coding tools.",
  ];
  if (req.systemPrompt?.trim()) {
    lines.push("", `Style / System instructions:\n${req.systemPrompt.trim()}`);
  }
  if (req.documentTitle?.trim()) {
    lines.push("", `Note title: ${req.documentTitle.trim()}`);
  }
  const mode = req.mode === "insert" ? "insert" : "replace";
  if (mode === "replace" && (req.selectedText?.trim() || req.text?.trim())) {
    const source = (req.selectedText?.trim() || req.text?.trim() || "");
    const action = req.action?.trim() || "rewrite";
    const instruction = req.prompt?.trim()
      ? req.prompt.trim()
      : `Apply the "${action}" editing action to the selected text.`;
    lines.push("", `Task: ${instruction}`, "", `Selected text:\n${source}`);
  } else {
    const instruction = (req.prompt?.trim() || req.text?.trim() || "Continue writing the note naturally.");
    lines.push("", `Task: ${instruction}`);
    if (req.selectedText?.trim()) {
      lines.push("", `Context:\n${req.selectedText.trim()}`);
    }
  }
  return lines.join("\n");
}

function isTerminalStatus(status: string): boolean {
  return status === "ready" || status === "failed" || status === "limited" || status === "archived";
}

export function createNoteAiBridge(post: (message: object) => void) {
  const active = new Map<string, ActiveRequest>();

  const send = (payload: Record<string, unknown>) => {
    post({ text: JSON.stringify(payload) });
  };

  const cleanupTask = (taskId: string | null) => {
    if (!taskId) return;
    void call(commands.agentDelete(taskId, false, false)).catch(() => {});
  };

  const cancelRequest = (requestId: string) => {
    const req = active.get(requestId);
    if (!req) return;
    req.cancelled = true;
    active.delete(requestId);
    req.cleanup();
    if (req.taskId) {
      void call(commands.agentCancel(req.taskId, null)).catch(() => {});
      cleanupTask(req.taskId);
    }
  };

  const handleListAgents = async (requestId: string) => {
    try {
      const providers = await resolveProviders();
      const { agents, defaultProviderId } = serializeProviders(providers);
      send({ type: "note-ai:agents", requestId, agents, defaultProviderId });
    } catch (err) {
      send({
        type: "note-ai:agents",
        requestId,
        agents: [],
        defaultProviderId: null,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  };

  const handleGenerate = async (payload: GeneratePayload) => {
    const { requestId } = payload;
    cancelRequest(requestId);

    const state: ActiveRequest = {
      cancelled: false,
      taskId: null,
      cleanup: () => {},
    };
    active.set(requestId, state);

    try {
      const providers = await resolveProviders();
      if (state.cancelled) return;

      const { agents, defaultProviderId } = serializeProviders(providers);
      const chosenId =
        payload.providerId && agents.some((a) => a.id === payload.providerId)
          ? payload.providerId
          : defaultProviderId;

      if (!chosenId) {
        active.delete(requestId);
        send({
          type: "note-ai:error",
          requestId,
          message: "No installed IDE agent found. Configure an agent in Settings › Agents first.",
        });
        return;
      }

      const providerObj = providers.find((p) => p.id === chosenId);
      const config: AgentConfigChoice[] = [];
      if (payload.model?.trim() && providerObj) {
        const modelOpt = modelOptionOf(providerObj);
        if (modelOpt) {
          config.push({ id: modelOpt.id, value: payload.model.trim() });
        }
      }

      const promptText = buildWritingPrompt(payload);
      const task = await call(
        commands.agentCreate({
          provider: chosenId,
          prompt: { text: promptText, files: [], images: [] },
          config,
          isolation: "local",
          base: null,
        }),
      );

      if (state.cancelled) {
        void call(commands.agentCancel(task.id, null)).catch(() => {});
        cleanupTask(task.id);
        return;
      }

      state.taskId = task.id;
      const key = entriesKey(task.id, null);
      let emittedLen = 0;
      let finished = false;
      let pollTimer: number | null = null;

      const emitFromText = (fullText: string) => {
        if (fullText.length > emittedLen) {
          const delta = fullText.slice(emittedLen);
          emittedLen = fullText.length;
          send({ type: "note-ai:chunk", requestId, delta });
        }
      };

      const finish = async (errorMessage?: string | null) => {
        if (finished) return;
        finished = true;
        if (pollTimer !== null) {
          window.clearInterval(pollTimer);
          pollTimer = null;
        }
        unsub();
        active.delete(requestId);

        if (!state.cancelled) {
          if (emittedLen === 0 && !errorMessage) {
            const fetched = await call(commands.agentEntries(task.id, null)).catch(() => [] as AgentEntry[]);
            emitFromText(extractAgentReply(fetched));
          }
          if (errorMessage) {
            send({ type: "note-ai:error", requestId, message: errorMessage });
          } else {
            send({ type: "note-ai:done", requestId });
          }
        }
        cleanupTask(task.id);
      };

      const inspect = () => {
        if (finished || state.cancelled) return;
        const storeState = useAgents.getState();
        const currentEntries = storeState.entries.get(key);
        if (currentEntries) {
          emitFromText(extractAgentReply(currentEntries));
        }
        const currentTask = storeState.tasks.get(task.id);
        if (currentTask && isTerminalStatus(currentTask.status)) {
          const errMsg =
            currentTask.status === "failed" || currentTask.status === "limited"
              ? (currentTask.error ?? "Agent returned an error")
              : null;
          void finish(errMsg);
        }
      };

      const unsub = useAgents.subscribe(inspect);
      // Fallback poll in case entries for an unopened task are not subscribed in the editor UI.
      pollTimer = window.setInterval(() => {
        if (finished || state.cancelled) return;
        void call(commands.agentEntries(task.id, null))
          .then((fetched) => {
            if (finished || state.cancelled) return;
            emitFromText(extractAgentReply(fetched));
            inspect();
          })
          .catch(() => {});
      }, 350);

      state.cleanup = () => {
        finished = true;
        if (pollTimer !== null) {
          window.clearInterval(pollTimer);
          pollTimer = null;
        }
        unsub();
      };

      inspect();
    } catch (err) {
      active.delete(requestId);
      if (!state.cancelled) {
        send({
          type: "note-ai:error",
          requestId,
          message: err instanceof Error ? err.message : String(err),
        });
      }
    }
  };

  return {
    handle(raw: string): boolean {
      if (!raw.startsWith("{")) return false;
      let parsed: unknown;
      try {
        parsed = JSON.parse(raw);
      } catch {
        return false;
      }
      if (!parsed || typeof parsed !== "object") return false;
      const msg = parsed as Record<string, unknown>;
      if (msg.type === MSG_LIST_AGENTS && typeof msg.requestId === "string") {
        void handleListAgents(msg.requestId);
        return true;
      }
      if (msg.type === MSG_GENERATE && typeof msg.requestId === "string") {
        void handleGenerate(msg as unknown as GeneratePayload);
        return true;
      }
      if (msg.type === MSG_CANCEL && typeof msg.requestId === "string") {
        cancelRequest(msg.requestId);
        return true;
      }
      return false;
    },
    close() {
      for (const id of [...active.keys()]) {
        cancelRequest(id);
      }
    },
  };
}
