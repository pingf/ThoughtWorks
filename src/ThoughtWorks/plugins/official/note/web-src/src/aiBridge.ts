import type { AIRequest } from "dishui";
import type { NoteAiSettings } from "./document";

export interface IdeAgentModel {
  value: string;
  name: string;
}

export interface IdeAgentInfo {
  id: string;
  name: string;
  models: IdeAgentModel[];
}

export interface IdeAgentsResult {
  agents: IdeAgentInfo[];
  defaultProviderId: string | null;
  error?: string;
}

type StreamListener = {
  onChunk: (delta: string) => void;
  onDone: () => void;
  onError: (message: string) => void;
};

let seq = 0;
function nextRequestId(): string {
  seq += 1;
  return `note-ai-${Date.now()}-${seq}`;
}

export class NoteAiClient {
  private bridge: ThoughtWorksBridge;
  private listWaiters = new Map<string, (result: IdeAgentsResult) => void>();
  private streamListeners = new Map<string, StreamListener>();

  constructor(bridge: ThoughtWorksBridge) {
    this.bridge = bridge;
    bridge.onMessage((raw) => this.handleMessage(raw));
  }

  private handleMessage(raw: string) {
    if (!raw.startsWith("{")) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return;
    }
    if (!parsed || typeof parsed !== "object") return;
    const msg = parsed as Record<string, unknown>;
    const requestId = typeof msg.requestId === "string" ? msg.requestId : "";
    if (!requestId) return;

    if (msg.type === "note-ai:agents") {
      const waiter = this.listWaiters.get(requestId);
      if (waiter) {
        this.listWaiters.delete(requestId);
        waiter({
          agents: Array.isArray(msg.agents) ? (msg.agents as IdeAgentInfo[]) : [],
          defaultProviderId: typeof msg.defaultProviderId === "string" ? msg.defaultProviderId : null,
          error: typeof msg.error === "string" ? msg.error : undefined,
        });
      }
      return;
    }

    const listener = this.streamListeners.get(requestId);
    if (!listener) return;

    if (msg.type === "note-ai:chunk" && typeof msg.delta === "string") {
      listener.onChunk(msg.delta);
    } else if (msg.type === "note-ai:done") {
      this.streamListeners.delete(requestId);
      listener.onDone();
    } else if (msg.type === "note-ai:error") {
      this.streamListeners.delete(requestId);
      listener.onError(typeof msg.message === "string" ? msg.message : "AI generation failed");
    }
  }

  listAgents(): Promise<IdeAgentsResult> {
    const requestId = nextRequestId();
    return new Promise<IdeAgentsResult>((resolve) => {
      const timer = window.setTimeout(() => {
        if (this.listWaiters.delete(requestId)) {
          resolve({ agents: [], defaultProviderId: null });
        }
      }, 6000);
      this.listWaiters.set(requestId, (result) => {
        window.clearTimeout(timer);
        resolve(result);
      });
      this.bridge.postMessage(JSON.stringify({ type: "note-ai:list-agents", requestId }));
    });
  }

  async *generate(
    params: AIRequest,
    settings: NoteAiSettings,
    documentTitle: string,
  ): AsyncGenerator<string, void, unknown> {
    const requestId = nextRequestId();
    const queue: string[] = [];
    let done = false;
    let error: Error | null = null;
    let notify: (() => void) | null = null;

    const wake = () => {
      const fn = notify;
      notify = null;
      fn?.();
    };

    const onAbort = () => {
      this.streamListeners.delete(requestId);
      this.bridge.postMessage(JSON.stringify({ type: "note-ai:cancel", requestId }));
      done = true;
      wake();
    };

    if (params.signal.aborted) return;
    params.signal.addEventListener("abort", onAbort, { once: true });

    this.streamListeners.set(requestId, {
      onChunk: (delta) => {
        if (delta) {
          queue.push(delta);
          wake();
        }
      },
      onDone: () => {
        done = true;
        wake();
      },
      onError: (message) => {
        error = new Error(message);
        done = true;
        wake();
      },
    });

    this.bridge.postMessage(
      JSON.stringify({
        type: "note-ai:generate",
        requestId,
        providerId: settings.providerId || undefined,
        model: settings.model || undefined,
        action: params.action,
        mode: params.mode,
        prompt: params.prompt,
        selectedText: params.selectedText,
        text: params.text,
        systemPrompt: [params.systemPrompt, settings.systemPrompt].filter(Boolean).join("\n\n"),
        documentTitle,
      }),
    );

    try {
      while (true) {
        while (queue.length > 0) {
          yield queue.shift()!;
        }
        if (error) throw error;
        if (done) return;
        await new Promise<void>((resolve) => {
          notify = resolve;
        });
      }
    } finally {
      params.signal.removeEventListener("abort", onAbort);
      if (this.streamListeners.delete(requestId)) {
        this.bridge.postMessage(JSON.stringify({ type: "note-ai:cancel", requestId }));
      }
    }
  }
}
