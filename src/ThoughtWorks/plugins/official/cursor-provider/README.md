# Cursor Provider (`thoughtworks.cursor-provider`)

Official ThoughtWorks plugin that adds **Cursor Provider** support to **Model Gateway**.

## Capabilities

- **Single Cursor Provider Binding**: Sign in with a Cursor account via browser OAuth (or API key) from **Settings › Agents › Model Gateway › Providers** and store its authorization credential securely in the OS Keychain.
- **Unbind Before Re-binding**: Because Cursor CLI shares a single active login session per machine, only one Cursor provider may be bound at a time. To switch accounts, unbind the existing Cursor provider first and then sign in with the new account.
- **OpenAI & Anthropic Compatibility**: Route Codex, ThoughtWorker, Claude Code, or external OpenAI/Anthropic clients through your bound Cursor provider.
