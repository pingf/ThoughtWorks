/**
 * `@thoughtworks/ide-api` — the frontend's typed access to the backend.
 *
 * Same surface as OpenIDEA's `platform/ipc.ts` (`commands`, `call`,
 * `IpcError`, `isCancelled`, `unavailableText`, `nextRequestId`,
 * `onIdeEvent`, `ideEventsReady`, `emitLocalIdeEvent`, `isTauri`, `Channel`),
 * over a pluggable transport (Tauri IPC, HTTP + WebSocket, in-memory).
 */
export type * from "./types/index.ts";
export { ERROR_KINDS, IDE_EVENT_TYPES } from "./types/index.ts";

export { commands, COMMANDS, COMMANDS_BY_CMD, type Commands, type CommandName, type CommandInfo } from "./domains/index.ts";

export {
  call,
  IpcError,
  isCancelled,
  unavailableText,
  isIdeError,
  ideError,
  toIdeError,
  typedError,
  type Result,
} from "./runtime/errors.ts";
export { nextRequestId, RequestRegistry, type RequestRegistryOptions } from "./runtime/requests.ts";
export { onIdeEvent, ideEventsReady, emitLocalIdeEvent } from "./runtime/events.ts";
export { isTauri } from "./runtime/env.ts";
export { Channel, isChannel, isChannelRef, encodeArgs, type ChannelLike, type ChannelRef, type EncodedArgs } from "./runtime/channel.ts";
export { IDE_EVENT, RECONNECTED_EVENT, WINDOW_HEADER, WINDOW_QUERY } from "./runtime/constants.ts";
export {
  invoke,
  setTransport,
  getTransport,
  hasTransport,
  resetTransport,
  setDefaultTransportFactory,
  setInvokeRoute,
  getInvokeRoute,
} from "./runtime/invoke.ts";
export {
  defineCommand,
  fallible,
  infallible,
  domain,
  commandMeta,
  type CommandMeta,
  type CommandOptions,
  type ParamNames,
} from "./runtime/define.ts";

export type { Transport, InvokeArgs, InvokeOptions, InvokeRoute, EventHandler, Unlisten } from "./transport/types.ts";
export { tauriTransport, type TauriTransportOptions } from "./transport/tauri.ts";
export {
  httpTransport,
  CLIENT_HEADER,
  CHANNEL_FRAMES_HEADER,
  type HttpTransport,
  type HttpTransportOptions,
  type WebSocketCtor,
  type WebSocketLike,
  type WsFrame,
} from "./transport/http.ts";
export {
  memoryTransport,
  type MemoryTransport,
  type MemoryTransportOptions,
  type MemoryHandlers,
  type MemoryHandler,
  type MemoryContext,
  type MemoryChannel,
} from "./transport/memory.ts";
export { autoTransport, unavailableTransport, type AutoTransportOptions } from "./transport/auto.ts";

export { DB_VENDORS, createDbVendors, vendorById, vendorOf, vendorPreset, jdbcUrl, type DbVendor } from "./helpers/dbVendors.ts";
export { logQuery, LOG_PAGE } from "./helpers/logQuery.ts";
