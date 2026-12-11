# Kiro Provider (`thoughtworks.kiro-provider`)

Official ThoughtWorks plugin that adds **Kiro Provider** support to **Model Gateway**.

## Capabilities

- **Single Kiro Provider Binding**: Detect an active local `kiro-cli` login session or sign in with Kiro (Builder ID, IAM Identity Center, Google, or GitHub) from **Settings › Agents › Model Gateway › Providers**.
- **Unbind Before Re-binding**: Because `kiro-cli` maintains a single active login session per machine, only one Kiro provider may be bound at a time. Unbind the existing Kiro provider first before switching accounts.
- **Live Model Discovery & OpenAI/Anthropic Routing**: Discovers all models available to your Kiro account via `kiro-cli chat --list-models --format json` and routes Codex, ThoughtWorker, Claude Code, or external OpenAI/Anthropic clients through `kiro-cli chat --output-format stream-json`.
