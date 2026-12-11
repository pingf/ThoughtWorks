# Agent gateway launch bindings

The host supplies the gateway URL, local token and route. `ide-agent` does not start
the gateway or manage its upstream credentials. Only the native provider ids
`claude` and `codex` accept bindings; ACP and custom provider ids remain unchanged.

```rust
use ide_agent::{AgentGatewayBinding, AgentManager};
use ide_core::IdeResult;
use std::collections::HashMap;

fn bind(manager: &AgentManager, base_url: String, token: String) -> IdeResult<()> {
    manager.set_gateway_bindings(HashMap::from([
        ("claude".into(), AgentGatewayBinding {
            base_url: base_url.clone(),
            token: token.clone(),
            route_id: "claude-route".into(),
        }),
        ("codex".into(), AgentGatewayBinding {
            base_url,
            token,
            route_id: "codex-route".into(),
        }),
    ]))
}
```

`base_url` is the host's HTTP(S) base, for example `http://127.0.0.1:47821`.
Trailing slashes are removed before adding the agent endpoint. The host is
responsible for choosing the address and authenticating requests to its service.

`set_gateway_bindings(&self, HashMap<String, AgentGatewayBinding>) -> IdeResult<()>`
is synchronous and replaces the entire map. Missing ids become unbound; an empty
map removes all bindings. Validation and connection conflicts leave the entire old
map intact. Bindings exist only in memory and must be supplied to every project
manager after construction, before probing or starting/resuming tasks.

A change to an affected provider returns `Unavailable` while a session is connected
**including idle sessions**, or while a connection/probe is starting. Identical
bindings and changes to other providers are allowed. The check reserves a launch
before reading its spec, so a concurrent launch cannot escape the check. It does
not stop or restart any task. The host can reject the settings change, ask the user
to close/archive affected sessions, and retry. `cancel` only stops a turn and does
not disconnect its session. Existing `archive` closes a session; `shutdown` closes
a project's sessions. Neither should be called implicitly on active work merely
to apply a binding change. Keep the old gateway route/token working until the
setter succeeds.

For a save spanning multiple projects, use
`prepare_gateway_bindings(&self, HashMap<String, AgentGatewayBinding>) -> IdeResult<PreparedGatewayBindings<'_>>`.
It performs the same input, native-driver and connected/starting-session checks,
then holds the provider read lock and gateway mutex. New connection reservations,
binding changes and provider reloads wait until the guard is consumed or dropped.
Preparation does not change bindings, probe caches, files or events. Dropping a
guard without committing only releases its locks.

The host's **synchronous** transaction must hold its global `gateway_control` and
manager-registry mutexes while it collects a guard for each distinct project
manager, saves the gateway configuration, and calls `guard.commit_deferred()` for
every prepared manager. A failed prepare or save drops the collected guards and
leaves all managers unchanged.

`commit_deferred(self) -> impl FnOnce() + 'a` performs no fallible validation or I/O:
it installs the map, invalidates affected probes and releases all of that manager's
locks before returning a notification closure. It does not invoke any subscriber.
Collect all returned closures, release the host mutexes, then invoke each closure
to emit `AgentEvent::Providers` if its binding changed. An unchanged binding returns
a no-op closure. Dropping a closure skips the notification but does not undo the
already completed commit. The closure borrows its manager, so keep the managers
alive until all notifications have run.

`commit(self) -> ()` is exactly `self.commit_deferred()()`: it still invokes the
subscriber synchronously and is appropriate when no host lock is held.
`set_gateway_bindings` remains prepare followed immediately by commit.

```rust
use ide_agent::{AgentGatewayBinding, AgentManager};
use ide_core::IdeResult;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

// The registry contains each project manager exactly once.
fn save_for_projects(
    gateway_control: &Mutex<()>,
    managers: &Mutex<Vec<Arc<AgentManager>>>,
    bindings: &HashMap<String, AgentGatewayBinding>,
    save: impl FnOnce() -> IdeResult<()>,
) -> IdeResult<()> {
    let control = gateway_control.lock();
    let registry = managers.lock();
    // Keep the managers alive after releasing the registry lock.
    let retained = registry.clone();
    let prepared = retained.iter()
        .map(|manager| manager.prepare_gateway_bindings(bindings.clone()))
        .collect::<IdeResult<Vec<_>>>()?;
    save()?; // Host gateway.save: failures drop every guard without applying bindings.
    let notifications: Vec<_> = prepared.into_iter()
        .map(|guard| guard.commit_deferred())
        .collect();
    drop(registry);
    drop(control);
    for notify in notifications {
        notify();
    }
    Ok(())
}
```

Project registration and launch initialization (`register`/`check_launch`) must
acquire the same host mutexes, read the current saved bindings, apply them with
prepare plus `commit_deferred`, and finish registration/launch checks before
releasing those mutexes. Invoke their returned notifications only after unlocking,
just as in the save path. This prevents a concurrent project or launch from missing
an update and permits synchronous subscribers to re-enter host/manager APIs.

Do not hold synchronous mutexes/prepare guards across `.await`; run the whole
transaction in a synchronous scope (or one blocking closure when called from async
code). Do not call back into a manager while its prepare guard is held. Multi-manager
commits run sequentially after a successful save; the host locks must gate all
registration/launch-initialization paths until every manager is committed.

Successful changes immediately invalidate affected probe caches. `commit` emits
`AgentEvent::Providers` immediately after unlocking; `commit_deferred` emits it only
when the returned closure is invoked.
`reload_providers()` and `providers()` preserve bindings and describe the original
launch configuration, without adding gateway arguments or credentials. A reload
that replaces a bound native driver with an incompatible driver prevents new
launches until the host removes the binding or restores the native driver.

Launch behavior:

- Claude receives `ANTHROPIC_BASE_URL={base}/agent/claude` and the local token in
  `ANTHROPIC_AUTH_TOKEN` and `ANTHROPIC_API_KEY`. Its model, default Haiku/Sonnet/Opus
  models, and small/fast model use the route. Gateway launches remove conflicting
  bearer/OAuth/custom authorization headers and alternative backend selectors
  from the child environment. The explicit launch model and model control requests
  also use the route, including resumed sessions. The version probe receives the
  same environment.
- Codex receives three TOML `-c` assignments before `app-server`: `model_provider`,
  the `model_providers.thoughtworks_gateway` inline table, and `model`. The table
  uses `{base}/agent/codex/v1`, `env_key="THOUGHTWORKS_GATEWAY_TOKEN"`,
  `wire_api="responses"`, and `requires_openai_auth=false`. TOML serialization
  escapes all dynamic values; no shell command is built. The token appears only
  in the child environment. Thread creation/resume/fork explicitly choose the
  gateway provider and route; turn requests use the route too.

While bound, model choices are restricted to the route, so persisted vendor model
choices cannot override it. Codex does not query the vendor model catalog for a
gateway route and does not advertise vendor-specific reasoning-effort choices.
The host changes the selected route by replacing the binding.

The binding API neither modifies the parent environment nor writes agent files,
`~/.claude`, `~/.codex`, or other external configuration. It does not persist tokens
in ThoughtWorks task/model files or put them in command arguments. Binding/spec
`Debug` output redacts credentials. The agents' existing transcript/history
behavior is unchanged; this is a launch override, not a filesystem sandbox for the
agent executable. The host must not serialize the public `token` field to the UI.

Tests use in-memory native/ACP peers and disposable directories, with no gateway
server or upstream credentials. Real vendor CLI/network compatibility remains an
integration check for the host's gateway service.
