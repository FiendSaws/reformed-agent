# Privacy Policy

Reformed Agent (`reformed` and `reformed mcp serve`) runs locally on your machine.

## Local Data Storage

Configuration, session transcripts, memory entries, installed skills, and logs are stored locally under your configured home directory (`~/.hermes` by default, or the path set in `HERMES_HOME`). No cloud account is required to run Reformed Agent.

## Network Transmission

- **No default telemetry:** Reformed Agent does not send background telemetry, usage analytics, or crash reports by default.
- **User-configured endpoints only:** Prompts, conversation context, and tool outputs are sent only to model providers, messaging gateways, search backends, web tools, or remote MCP servers that you explicitly configure and invoke.
- **Third-party services:** When you connect an external provider or API, data sent to that endpoint is governed by that provider's own privacy policy.

## Credentials

API keys, OAuth tokens, and platform secrets are stored locally in your configured environment, credential files, or OS keyring and are never transmitted to any party other than the service you configured them for.

## Data Control and Deletion

You control all local data. You can inspect, back up, or permanently delete sessions, memory, and configuration at any time using the CLI or by removing files inside your configured home directory.
