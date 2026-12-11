/** Durable browser-style UI state. Bootstrap completes before feature modules load. */
import { tx } from "./i18n";
import { Channel, invoke, invokeLocal } from "./tauriCore";
import { ideEventsReady, isTauri, onIdeEvent, type RemoteSession } from "./ipc";
export interface UiStateEntry {
  scope: string;
  key: string;
  value: string | null;
}
export interface UiStateSnapshot {
  storeId: string;
  revision: number;
  entries: UiStateEntry[];
  persistent: boolean;
  imported: boolean;
}
export interface PersistentStateChange {
  key: string | null;
  oldValue: string | null;
  newValue: string | null;
}
export interface UiStateChanged {
  storeId: string;
  revision: number;
  entries: UiStateEntry[];
  origin: string;
}
export interface PersistenceNotice {
  level: "info" | "warning" | "error";
  title: string;
  body: string;
}
export interface StateTransport {
  read(): Promise<UiStateSnapshot>;
  write(entries: UiStateEntry[], origin: string): Promise<UiStateSnapshot>;
  import(entries: UiStateEntry[], origin: string): Promise<UiStateSnapshot>;
  subscribe(listener: (event: UiStateChanged) => void): Promise<() => void>;
}
interface BootstrapOptions {
  transport: StateTransport | null;
  legacy?: Storage;
  remote?: boolean;
  notify?: (notice: PersistenceNotice) => void;
}

const BOOT_MIRRORS: Readonly<Record<string, true>> = { "thoughtworks.theme": true, "thoughtworks.pluginTheme": true };
const BATCH_MS = 100;

/** UTF-8 FNV-1a, identical to ide_store::project_key. */
export function persistentScopeKey(path: string): string {
  let hash = 0xcbf29ce484222325n;
  for (const byte of new TextEncoder().encode(path)) hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  return hash.toString(16).padStart(16, "0");
}

/** Existing keys keep their names; their path owner selects a durable database scope. */
export function persistentScope(key: string): string {
  const match = /:((?:ssh|wsl|devcontainer):\/\/.*|\/.*|[A-Za-z]:[\\/].*|\\\\.*)$/.exec(key);
  if (!match) return "global";
  let owner = match[1]!.replace(/^\\\\\?\\/, "").replace(/\\/g, "/");
  if (key.startsWith("thoughtworks.vcs.logRecent.v1:")) owner = owner.slice(0, owner.lastIndexOf(":"));
  const kind = key.startsWith("thoughtworks.notebook.python:") ? "file"
    : key.startsWith("thoughtworks.vcs.logBranches:") ? "repo" : "project";
  return `${kind}:${persistentScopeKey(owner)}`;
}

/** Separate instances make ordering and restart behavior testable without browser storage. */
export class PersistentStateCache implements Storage {
  private values = new Map<string, string>();
  private pending = new Map<string, UiStateEntry>();
  private versions = new Map<string, number>();
  private deferred = new Map<string, { revision: number; entry: UiStateEntry }>();
  private listeners = new Set<(event: PersistentStateChange) => void>();
  private transport: StateTransport | null = null;
  private unsubscribe: (() => void) | null = null;
  private timer: number | undefined;
  private writing: Promise<void> | null = null;
  private booting: Promise<void> | null = null;
  private generation = 0;
  private floor = 0;
  private storeId = "";
  private mirror: Storage | undefined;
  private report: (notice: PersistenceNotice) => void = () => {};
  private origin = globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random()}`;
  private status: "uninitialized" | "loading" | "durable" | "memory" | "failed" | "suspended" = "uninitialized";

  get mode() { return this.status; }
  get hasPending() { return this.pending.size > 0 && this.status !== "memory" && this.status !== "uninitialized"; }
  get length() { return this.values.size; }
  key(index: number): string | null { return [...this.values.keys()][index] ?? null; }
  getItem(key: string): string | null { return this.values.get(String(key)) ?? null; }
  setItem(key: string, value: string): void {
    key = String(key);
    value = String(value);
    if (this.getItem(key) === value) return;
    this.values.set(key, value);
    this.queue(key, value);
  }
  removeItem(key: string): void {
    key = String(key);
    this.values.delete(key);
    this.queue(key, null);
  }
  clear(): void {
    for (const key of this.values.keys()) this.queue(key, null);
    this.values.clear();
  }
  subscribe(listener: (event: PersistentStateChange) => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  private queue(key: string, value: string | null) {
    this.pending.set(key, { scope: persistentScope(key), key, value });
    if (this.status === "suspended") this.report({ level: "error", title: "Remote UI state is waiting to be saved", body: "Changes made during the connection switch remain in the previous host's cache. Reconnect to that host to save them." });
    this.updateMirror(key, value);
    this.schedule();
  }
  private updateMirror(key: string, value: string | null) {
    if (!BOOT_MIRRORS[key] || !this.mirror) return;
    try {
      if (value === null) this.mirror.removeItem(key);
      else this.mirror.setItem(key, value);
    } catch (error) {
      this.report({ level: "warning", title: "Startup theme preview could not be saved", body: String(error) });
    }
  }
  private schedule() {
    if (this.status !== "durable" || this.timer !== undefined || this.writing) return;
    this.timer = window.setTimeout(() => {
      this.timer = undefined;
      void this.flush().catch(() => {}); // flush reports and retains the complete pending batch.
    }, BATCH_MS);
  }
  private apply(entry: UiStateEntry, revision: number) {
    if (revision <= (this.versions.get(entry.key) ?? this.floor)) return;
    if (this.pending.has(entry.key)) {
      const prior = this.deferred.get(entry.key);
      if (!prior || prior.revision < revision) this.deferred.set(entry.key, { revision, entry });
      return;
    }
    const oldValue = this.getItem(entry.key);
    if (entry.value === null) this.values.delete(entry.key);
    else this.values.set(entry.key, entry.value);
    this.versions.set(entry.key, revision);
    this.updateMirror(entry.key, entry.value);
    if (oldValue !== entry.value) {
      for (const listener of this.listeners) listener({ key: entry.key, oldValue, newValue: entry.value });
    }
  }

  bootstrap(options: BootstrapOptions): Promise<void> {
    if (this.booting) return this.booting;
    const generation = this.generation;
    this.unsubscribe?.();
    this.unsubscribe = null;
    this.transport = options.transport;
    this.report = options.notify ?? (() => {});
    this.mirror = options.legacy;
    this.status = "loading";
    this.booting = (async () => {
      if (!options.transport) {
        this.status = "memory";
        return;
      }
      const queued: UiStateChanged[] = [];
      let hydrated = false;
      try {
        this.unsubscribe = await options.transport.subscribe((event) => {
          if (generation !== this.generation || event.origin === this.origin) return;
          if (!hydrated) queued.push(event);
          else if (event.storeId === this.storeId) for (const entry of event.entries) this.apply(entry, event.revision);
        });
        let snapshot = await options.transport.read();
        let importedNow = false;
        const legacy: UiStateEntry[] = [];
        if (!options.remote && options.legacy) {
          for (let i = 0; i < options.legacy.length; i++) {
            const key = options.legacy.key(i);
            if (!key?.startsWith("thoughtworks.")) continue;
            const value = options.legacy.getItem(key);
            if (value !== null) legacy.push({ scope: persistentScope(key), key, value });
          }
          if (!snapshot.imported && snapshot.persistent) {
            snapshot = await options.transport.import(legacy, this.origin);
            importedNow = true;
          }
        }
        if (generation !== this.generation) return;
        this.versions.clear();
        this.deferred.clear();
        this.storeId = snapshot.storeId;
        for (const key of this.values.keys()) if (!this.pending.has(key)) this.values.delete(key);
        this.floor = snapshot.revision;
        for (const entry of snapshot.entries) {
          if (!this.pending.has(entry.key) && entry.value !== null) this.values.set(entry.key, entry.value);
        }
        if (!snapshot.persistent && !options.remote) {
          for (const entry of legacy) {
            if (!this.pending.has(entry.key) && !this.values.has(entry.key) && entry.value !== null) this.values.set(entry.key, entry.value);
          }
        }
        if (snapshot.persistent && snapshot.imported && options.legacy && !options.remote) {
          let removed = 0;
          let retained = 0;
          for (const entry of legacy) {
            const acknowledged = importedNow || snapshot.entries.some((saved) => saved.key === entry.key && saved.scope === entry.scope && saved.value === entry.value);
            if (BOOT_MIRRORS[entry.key]) continue;
            if (acknowledged && options.legacy.getItem(entry.key) === entry.value) {
              options.legacy.removeItem(entry.key);
              removed++;
            } else retained++;
          }
          if (removed) this.report({ level: "info", title: "UI state migrated", body: tx`${removed} saved preferences imported into the application database.` });
          if (retained) this.report({ level: "warning", title: "Some legacy UI state was retained", body: tx`${retained} browser values changed during migration or differed from the acknowledged database snapshot. They were retained for recovery.` });
        }
        for (const key of Object.keys(BOOT_MIRRORS)) this.updateMirror(key, this.getItem(key));
        this.status = snapshot.persistent ? "durable" : "memory";
        hydrated = true;
        for (const event of queued) if (event.storeId === this.storeId) for (const entry of event.entries) this.apply(entry, event.revision);
        if (!snapshot.persistent) this.report({ level: "warning", title: "UI state is temporary", body: "The application database is unavailable. Changes are kept in this window's memory only; existing browser data has been retained." });
        if (this.pending.size) this.schedule();
      } catch (error) {
        if (generation !== this.generation) return;
        const unavailable = options.remote && typeof error === "object" && error !== null && "kind" in error && error.kind === "unavailable";
        this.status = unavailable ? "memory" : "failed";
        if (!options.remote && options.legacy) {
          // Preserve the user's current preferences for this session; the source is not deleted.
          for (let i = 0; i < options.legacy.length; i++) {
            const key = options.legacy.key(i);
            if (key?.startsWith("thoughtworks.") && !this.pending.has(key)) {
              const value = options.legacy.getItem(key);
              if (value !== null) this.values.set(key, value);
            }
          }
        }
        this.report({ level: unavailable ? "warning" : "error", title: unavailable ? "Remote UI state is temporary" : "UI state could not be loaded", body: unavailable
          ? "This remote server does not support persistent UI state. Preferences stay in memory for this session. Update the remote server to save them."
          : `${String(error)}. Existing preferences and unsaved changes have been retained. Retry saving before closing this window.` });
      }
    })().finally(() => { this.booting = null; });
    return this.booting;
  }

  async flush(): Promise<void> {
    await this.booting;
    if (this.writing) {
      await this.writing;
      if (this.pending.size) return this.flush();
      return;
    }
    if (!this.pending.size || this.status === "memory" || this.status === "uninitialized") return;
    if (this.status !== "durable" || !this.transport) throw new Error("UI state has not been loaded; unsaved changes remain in this window.");
    clearTimeout(this.timer);
    this.timer = undefined;
    const batch = new Map(this.pending);
    this.writing = (async () => {
      try {
        const snapshot = await this.transport!.write([...batch.values()], this.origin);
        if (!snapshot.persistent) throw new Error("The backend did not durably save UI state");
        for (const [key, entry] of batch) {
          this.versions.set(key, snapshot.revision);
          if (this.pending.get(key) === entry) {
            this.pending.delete(key);
            const deferred = this.deferred.get(key);
            this.deferred.delete(key);
            if (deferred) this.apply(deferred.entry, deferred.revision);
          }
        }
      } catch (error) {
        this.report({ level: "error", title: "UI state could not be saved", body: `${String(error)}. Your changes remain in memory. Retry saving before closing this window.` });
        throw error;
      } finally { this.writing = null; }
    })();
    await this.writing;
    if (this.pending.size) return this.flush();
  }

  suspend(): void {
    this.generation++;
    this.unsubscribe?.();
    this.unsubscribe = null;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.transport = null;
    if (this.status !== "memory") this.status = "suspended";
    if (this.hasPending) this.report({ level: "error", title: "Remote UI state is waiting to be saved", body: "Unsaved changes remain attached to the previous host. Reconnect to that host to save them before closing." });
  }

  /** Called only after flushing the old host, before a new host becomes active. */
  reset(): void {
    this.generation++;
    this.unsubscribe?.();
    this.unsubscribe = null;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.values.clear();
    this.pending.clear();
    this.versions.clear();
    this.deferred.clear();
    this.floor = 0;
    this.storeId = "";
    this.transport = null;
    this.status = "uninitialized";
    this.booting = null;
  }
}

/** Globals belong to this client; project/repository/file state belongs to its active host.
 * Retired host caches keep late writes so a transition never sends them to another host. */
export class PersistentStateRouter implements Storage {
  readonly local = new PersistentStateCache();
  private hosts = new Map<string, PersistentStateCache>();
  private active = this.local;
  private listeners = new Set<(event: PersistentStateChange) => void>();
  context = "local";
  remote = false;

  constructor() {
    this.local.subscribe((event) => {
      if (!this.remote || event.key === null || persistentScope(event.key) === "global") this.emit(event);
    });
  }
  private emit(event: PersistentStateChange) { for (const listener of this.listeners) listener(event); }
  private cache(key: string) { return persistentScope(key) === "global" ? this.local : this.active; }
  private keys() {
    const keys: string[] = [];
    for (let index = 0; index < this.local.length; index++) {
      const key = this.local.key(index)!;
      if (!this.remote || persistentScope(key) === "global") keys.push(key);
    }
    if (this.remote) for (let index = 0; index < this.active.length; index++) {
      const key = this.active.key(index)!;
      if (persistentScope(key) !== "global") keys.push(key);
    }
    return keys;
  }
  get mode() { return this.active.mode; }
  get length() { return this.keys().length; }
  key(index: number) { return this.keys()[index] ?? null; }
  getItem(key: string) { return this.cache(key).getItem(key); }
  setItem(key: string, value: string) { this.cache(key).setItem(key, value); }
  removeItem(key: string) { this.cache(key).removeItem(key); }
  clear() { for (const key of this.keys()) this.removeItem(key); }
  subscribe(listener: (event: PersistentStateChange) => void) {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  select(context: string, remote: boolean): PersistentStateCache {
    if (this.context === context && this.remote === remote) return this.active;
    if (this.active !== this.local) this.active.suspend();
    this.context = context;
    this.remote = remote;
    if (!remote) this.active = this.local;
    else {
      let cache = this.hosts.get(context);
      if (!cache) {
        cache = new PersistentStateCache();
        const owner = cache;
        cache.subscribe((event) => { if (this.active === owner) this.emit(event); });
        this.hosts.set(context, cache);
      }
      this.active = cache;
    }
    return this.active;
  }

  async prepareTransition(): Promise<void> {
    await this.local.flush();
    if (this.active !== this.local) {
      await this.active.flush();
      this.active.suspend();
    }
  }

  async flush(): Promise<void> {
    await this.local.flush();
    if (this.active !== this.local) await this.active.flush();
    if ([...this.hosts.values()].some((cache) => cache !== this.active && cache.hasPending)) {
      const error = new Error("A previous remote connection has unsaved UI state. Reconnect to that host to save it before closing.");
      reportNotice({ level: "error", title: "Remote UI state is waiting to be saved", body: error.message });
      throw error;
    }
  }
}

export const persistentState = new PersistentStateRouter();
export const onPersistentStateChange = (listener: (event: PersistentStateChange) => void) => persistentState.subscribe(listener);
export const flushPersistentState = () => persistentState.flush();
export const preparePersistentStateTransition = () => persistentState.prepareTransition();
export const selectPersistentStateContext = (context: string, remote: boolean) => { persistentState.select(context, remote); };

let pendingNotices: PersistenceNotice[] = [];
let notifier: ((notice: PersistenceNotice) => void) | null = null;
export function installPersistentStateNotifications(report: (notice: PersistenceNotice) => void): void {
  notifier = report;
  for (const notice of pendingNotices) report(notice);
  pendingNotices = [];
}
function reportNotice(notice: PersistenceNotice) {
  if (notifier) notifier(notice);
  else pendingNotices.push(notice);
}

async function subscribeState(listener: (event: UiStateChanged) => void): Promise<() => void> {
  const stop = onIdeEvent("uiStateChanged", listener);
  await ideEventsReady();
  return stop;
}

function stateTransport(local: boolean): StateTransport | null {
  if (!isTauri()) return null;
  const request = local ? invokeLocal : invoke;
  return {
    read: () => request<UiStateSnapshot>("ui_state_read"),
    write: (entries, origin) => request<UiStateSnapshot>("ui_state_write", { entries, origin }),
    import: (entries, origin) => request<UiStateSnapshot>("ui_state_import", { entries, origin }),
    subscribe: subscribeState,
  };
}

/** Always initialize client globals locally. Remote scoped state never falls back here. */
export async function bootstrapPersistentState(options: { context?: string; remote?: boolean; transport?: StateTransport | null } = {}): Promise<void> {
  let legacy: Storage | undefined;
  try { legacy = globalThis.localStorage; } catch { /* The browser may deny storage; the database stays authoritative. */ }
  if (persistentState.local.mode === "uninitialized" || persistentState.local.mode === "failed") {
    await persistentState.local.bootstrap({ transport: stateTransport(true), legacy, notify: reportNotice });
  }
  const next = options.context ?? "local";
  const cache = persistentState.select(next, options.remote ?? false);
  if (!options.remote) return;
  if (cache.mode === "durable" || cache.mode === "loading") return;
  const source = options.transport === undefined ? stateTransport(false) : options.transport;
  const transport: StateTransport | null = source ? {
    ...source,
    read: async () => {
      const snapshot = await source.read();
      return { ...snapshot, entries: snapshot.entries.filter((entry) => entry.scope !== "global") };
    },
    subscribe: (listener) => source.subscribe((event) => listener({ ...event, entries: event.entries.filter((entry) => entry.scope !== "global") })),
  } : null;
  await cache.bootstrap({ transport, remote: true, notify: reportNotice });
}

export async function resetPersistentStateContext(next: string, remote: boolean): Promise<void> {
  persistentState.select(next, remote);
  await bootstrapPersistentState({ context: next, remote });
}

export async function retryPersistentState(): Promise<void> {
  await bootstrapPersistentState({ context: persistentState.context, remote: persistentState.remote });
  await flushPersistentState();
}

/** Select the retained remote connection before any feature can read cached state. */
export async function bootstrapInitialPersistentState(): Promise<void> {
  if (!isTauri()) return bootstrapPersistentState();
  const session = await invokeLocal<RemoteSession | null>("remote_current");
  if (!session) return bootstrapPersistentState();
  const request = async (command: string, args?: { entries: UiStateEntry[]; origin: string }) => {
    if (!session.commands.includes(command)) throw { kind: "unavailable", message: "Remote UI state is unsupported" };
    const json = await invokeLocal<string>("remote_invoke", { cmd: command, args: JSON.stringify(args ?? {}), onChannel: new Channel() });
    return JSON.parse(json) as UiStateSnapshot;
  };
  await bootstrapPersistentState({ context: JSON.stringify([session.target, session.root]), remote: true, transport: {
    read: () => request("ui_state_read"),
    write: (entries, origin) => request("ui_state_write", { entries, origin }),
    import: (entries, origin) => request("ui_state_import", { entries, origin }),
    subscribe: subscribeState,
  } });
}
