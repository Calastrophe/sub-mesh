# sub-mesh

Pool Claude, Codex, Gemini, and Antigravity subscriptions across your machines over Tailscale.

- **`mesh-server`** runs on an always-on Linux host and serves the API and dashboard.
- **`mesh-daemon`** runs on each machine that has subscriptions.
- **`meshctl`** manages the local daemon.

Releases support x86_64 Linux and Windows. In the examples below, replace
`mesh-host` with your server's Tailscale name or IP address.

## Installation

### Server (Linux)

```sh
curl -fsSL https://raw.githubusercontent.com/Calastrophe/sub-mesh/main/install.sh | sh -s -- --server
sudo tailscale set --operator=mesh
```

### Daemon

Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/Calastrophe/sub-mesh/main/install.sh | sh -s -- --server-url http://mesh-host:7070
```

Windows (PowerShell):

```powershell
$env:MESH_SERVER_URL = 'http://mesh-host:7070'
irm https://raw.githubusercontent.com/Calastrophe/sub-mesh/main/install.ps1 | iex
```

## Usage

Connect the daemon to your server. Setup writes `daemon.toml` for you:

```sh
meshctl setup http://mesh-host:7070
```

For an `http://` URL, the daemon checks the server's Tailscale identity. If
the server runs under a different Tailscale login, or under an ACL tag, give
that identity with `--tailscale-peer you@example.com` or
`--tailscale-peer tag:mesh`. For an `https://` URL, the server's TLS
certificate identifies it, so you don't need `--tailscale-peer`.

Add the subscriptions this machine shares. Each login opens a browser. Add
`--manual` to paste the code instead, for example over SSH:

```sh
meshctl login claude
meshctl login codex
meshctl login gemini
meshctl login antigravity
```

A Gemini Workspace or Standard tier account also needs a Google Cloud
project. Set it for the login:

```sh
GOOGLE_CLOUD_PROJECT=my-project meshctl login gemini
```

Gemini has a daily quota, which the `weekly` reserve setting applies to.

Check the daemon and its accounts:

```sh
meshctl status
```

After you edit `daemon.toml` by hand, restart the daemon to load it:

```sh
meshctl reload
```

Run `meshctl help` to see the other commands, such as `pause`, `reserve` and
`models`.

## Configuration

| File          | Location                                                                    |
| ------------- | --------------------------------------------------------------------------- |
| `server.toml` | `/etc/mesh/server.toml`                                                     |
| `daemon.toml` | `~/.config/mesh/daemon.toml` (Linux), `%APPDATA%\mesh\daemon.toml` (Windows) |

### Server

```toml
[admins]                 # who may change settings in the dashboard
logins = ["you@example.com"]

[consumers]              # who may use the API and dashboard
logins = ["you@example.com"]

[daemons]                # who may connect daemons
logins = ["you@example.com"]
tags = ["tag:mesh"]
```

With empty lists, only the server's own tailnet login is trusted. Admins can
also edit the lists and approve access requests from the dashboard. Restart
the service after a change.

### Daemon

```toml
server_url = "http://mesh-host:7070"

[allowed_peers]          # the server's Tailscale login or tag
logins = ["you@example.com"]
```

`[allowed_peers]` applies only to `http://` URLs. Leave it empty when the
server uses the same Tailscale login as this machine. `https://` URLs identify
the server by its TLS certificate instead.

### Reverse proxy

To run the server behind a proxy that authenticates tailnet users and passes
the caller's login in a header, add this to `server.toml`:

```toml
[trusted_proxy]
addrs = ["10.0.0.5"]
header = "x-webauth-user" # the login header the proxy sets
only = true               # refuse direct callers; no tailscaled needed
```

Make sure only the proxy can reach the server. With `only`, set explicit
`logins` in `[consumers]` and `[daemons]`, and point daemons at the proxy's
`https://` URL.

## Clients

### Claude Code

```sh
export ANTHROPIC_BASE_URL=http://mesh-host:7070/claude
export ANTHROPIC_AUTH_TOKEN=mesh
export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1
```

### Codex CLI

Set `MESH_API_KEY` to any value and add this to `~/.codex/config.toml`:

```toml
model_provider = "mesh"

[model_providers.mesh]
name = "mesh"
base_url = "http://mesh-host:7070/codex"
model_catalog_url = "http://mesh-host:7070/codex/models"
wire_api = "responses"
env_key = "MESH_API_KEY"
supports_websockets = true
```

### Gemini CLI in T3 Code

In **Settings → Providers**, add **Gemini CLI** from the ACP registry.
Set these variables in the provider's **Environment** settings, replacing
`mesh-host` with your server's hostname.

```ini
GOOGLE_GENAI_USE_GCA=true
GOOGLE_CLOUD_ACCESS_TOKEN=mesh
GOOGLE_CLOUD_PROJECT=mesh-placeholder
CODE_ASSIST_ENDPOINT=http://mesh-host:7070/gemini
```

The token and project are placeholders. Gemini CLI needs a project when
Google omits it during setup. The daemon supplies the account's real token
and project when it forwards requests.

On the machine running the agent, merge this into `~/.gemini/settings.json`
so ACP uses **Log in with Google**. This setting also applies to other
Gemini CLI sessions for that user.

```json
{ "security": { "auth": { "selectedType": "oauth-personal" } } }
```

Start a new T3 Code thread with Gemini CLI, send a prompt, and check that
the request appears in the Mesh dashboard.

### Antigravity

The Antigravity route speaks the public Gemini API (`v1beta/models`), so any
Gemini API client works. Its models include the Gemini and Claude models
that Antigravity offers. With the Gemini CLI:

```sh
export GEMINI_API_KEY=mesh
export GOOGLE_GEMINI_BASE_URL=http://mesh-host:7070/antigravity
```

With the `google-genai` SDK, set `base_url` to
`http://mesh-host:7070/antigravity` and any API key.
