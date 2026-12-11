# Nova HTTP Server

Third-party partner plugin (`partner/envision`, v0.1.1) for ThoughtWorks IDE that enables **Nova HTTP Server (`esc-agent-os`)** support for custom agents.

This plugin is **not bundled or installed by default**. When not installed or disabled, Nova HTTP Server mode and controls do not appear in Settings › Agents.

## Capabilities

When **installed and enabled**, Settings › Agents unlocks:

- **Nova HTTP Server (esc-agent-os)** protocol option in **Add Custom Agent** and **Agent Setup**
- Long-lived **Nova Server** Start / Stop lifecycle controls
- **User Key (Token)** configuration (`Authorization: Bearer` + `X-Tenant-ID`)
- **Independent Per-Agent Proxy Configuration** (`Inherit global proxy`, `Direct (no proxy)`, or `Custom proxy` with `Proxy URL` & `No proxy`):
  - Applied to the spawned local `nova serve` daemon (`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`) with automatic daemon isolation and restart when proxy settings change
  - Applied to outbound HTTP/SSE connections when connecting to an external `NOVA_BASE_URL`
- **Built-in ThoughtWorks MCP Auto-Injection**:
  - When ThoughtWorks's built-in IDE MCP Server is enabled (and not disabled on the Nova agent), local managed `nova serve` processes automatically start with `-s mcp_servers.thoughtworks.url=<endpoint>`, `-s mcp_servers.thoughtworks.transport=streamable`, `-s mcp_servers.thoughtworks.timeout=180`, `-s mcp_servers.thoughtworks.concurrent_safe=true`, and `-s mcp_servers.thoughtworks.headers.Authorization="Bearer <token>"` (plus `X-ThoughtWorks-Disabled-Tools` when per-agent tool exclusions are configured)
  - Automatically restarts idle managed `nova serve` daemons if the IDE MCP Server endpoint, Bearer token, or tool/MCP exclusion settings change

## Supported A2UI Modes

Nova HTTP Server agents render standard A2UI surfaces through `dishui/a2ui` across **A2UI `v1.0`**, **`v0.9.1` / `v0.9`**, and **`v0.8`** (auto-normalized to `v1.0`):

1. **Interactive Approval (`approval.request` SSE event)**:
   - Captures SSE `approval.request` frames (via JSON `event`/`type` or SSE `event:` header)
   - Parses and validates the returned JSON `schema` field as standard A2UI content (JSONL envelopes, JSON envelope array, `{ messages: [...] }` wrapper, single envelope, or bundled `{ surfaceId, components, dataModel }` surface document)
   - Renders an interactive A2UI approval card and submits the user's `a2uiAction` to `POST /api/v1/runs/{run_id}/approval`
2. **Interactive User Input (`interaction.request` SSE event)**:
   - Captures SSE `interaction.request` frames and parses/validates `schema` as standard A2UI content
   - Renders an interactive A2UI surface card pinned above the composer and submits the resulting `a2uiAction` to `POST /api/v1/runs/{run_id}/interaction`
3. **Inline Surface Streaming**:
   - Captures SSE `a2ui` / `a2ui.surface` / `a2ui.update` / `surface.update` / `ui.surface` events and fenced ```` ```a2ui ```` blocks in assistant responses
