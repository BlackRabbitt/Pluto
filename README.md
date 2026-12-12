# Pluto

Pluto is a local-first virtual assistant. It runs in an Alpine Linux VM on your machine, where it keeps chats and files, runs tools, and executes scheduled jobs. Connect from Terminal over SSH. Use a local model or configure a hosted model.

## Get started

1. On an Apple Silicon Mac with Lima installed, run `pluto/vm/vm install` from the repository root.
2. [Connect and configure a model](docs/deployment.md#2-connect-a-model).
3. [Start a chat from Terminal](docs/api.md#start-a-chat).

The default VM has no host mounts. Local commands and local MCP servers run as a separate user inside the guest. The guest has outbound networking, so your model and MCP configuration determines which services receive data. [VM boundaries](docs/architecture.md#sandbox)

| Need | Start here |
| --- | --- |
| Install, configure, update, or troubleshoot | [Deployment](docs/deployment.md) |
| Use chat, approvals, or scheduled jobs | [API](docs/api.md) |
| Understand execution, state, and memory | [Architecture](docs/architecture.md) |
| Change code or run checks | [Development](DEVELOPMENT.md) |
