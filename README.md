# Pluto

Pluto is a local-first virtual assistant. It runs in an Alpine Linux VM on your machine, where it keeps chats and files, runs tools, and executes scheduled jobs. Connect from Terminal over SSH. Use a local model or configure a hosted model.

## Get started

1. On an Apple Silicon Mac with Lima installed, [install the host CLI](docs/deployment.md#install-the-host-cli) with `./install.sh`.
2. Run `plutovm create pluto` to provision the guest.
3. [Connect and configure a model](docs/deployment.md#connect-a-model).
4. [Start a chat from Terminal](docs/api.md#start-a-chat).

The default VM has no host mounts. Local commands and local MCP servers run as a separate user inside the guest. The guest has outbound networking, so your model and MCP configuration determines which services receive data. [VM boundaries](docs/architecture.md#sandbox)

| Need | Start here |
| --- | --- |
| Install, configure, update, or troubleshoot | [Deployment](docs/deployment.md) |
| Use chat, approvals, or scheduled jobs | [API](docs/api.md) |
| Understand execution, state, and memory | [Architecture](docs/architecture.md) |
| Change code or run checks | [Development](DEVELOPMENT.md) |

Run [`plutovm web-ui`](docs/deployment.md#pluto-web) to open the guest's browser interface. Chat, tool approvals, jobs and schedules, settings, Memory Explorer, and live VM CPU/RAM/storage are available on desktop and phone. For private HTTPS access away from home, use Tailscale Serve on the Mac; Pluto does not open a LAN or internet listener.
