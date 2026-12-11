/** Find in Files (OpenIDEA `src-tauri/src/commands/search.rs`, `ide-host/src/ops/search.rs`). */
import type { Channel } from "../runtime/channel.ts";
import { domain } from "../runtime/define.ts";
import type { RequestId } from "../types/core.ts";
import type { SearchEvent, SearchQuery } from "../types/search.ts";

const { fallible } = domain("search");

export const searchCommands = {
  /**
   * Find in Files. Results stream through `on_event`; ends with `Done`.
   * Cancel with `cancel_request(request)`.
   */
  searchStart: fallible<[request: RequestId, query: SearchQuery, onEvent: Channel<SearchEvent>], null>(
    "search_start",
    ["request", "query", "onEvent"],
    { channels: ["onEvent"] },
  ),
};
