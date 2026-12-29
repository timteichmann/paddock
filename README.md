<p align="center">
  <img src="docs/paddock.svg" alt="paddock" width="320">
</p>

# paddock

Run coding agents in isolated containers on rootless Podman. Each instance sees one
directory of the host and reaches only the domains you allow.

- **Network allowlist.** The agent has no route to the internet and no DNS. Its only way
  out is a Squid proxy per instance, which you can reconfigure while the agent runs.
- **No access to the host.** No home directory, credentials or sockets. Containers run
  unprivileged, without capabilities, and with memory, CPU and process limits.
- **Protected workspace settings.** Git hooks, Git config and the agent's project
  settings are read-only in the container, as they run commands on the host.
- **Terminal UI and CLI.** Watch requests live, allow a blocked domain, and manage
  instances, packages and settings.

Claude Code is supported out of the box. Other agents can be added with a
[tool definition](docs/configuration.md#files).

## Requirements

- Linux with rootless [Podman](https://podman.io/docs/installation) ≥ 4.4 and netavark
- `newuidmap`/`newgidmap`, and subuid/subgid ranges for your user
- cgroup v2 with delegated controllers, for the resource limits
- curl, GNU coreutils and findutils
- Rust ≥ 1.89 to build

`paddock doctor` checks the host and suggests fixes. On hosts that enforce SELinux, such
as Fedora, set [`relabel`](docs/configuration.md#config).

## Installation

```bash
git clone https://github.com/timteichmann/paddock
cd paddock
./install.sh          # builds, and installs to ~/.local
```

On Arch Linux, build a package instead: `cd packaging/arch && makepkg -si`. For
system-wide installation, updates and removal, see
[Installation](docs/usage.md#installation).

## Quick start

```bash
paddock build claude                                    # build the images, once
paddock create claude web ~/src/web --domains pypi.org  # create an instance
paddock attach web                                      # run Claude Code in it
```

Log in with `/login` on first use. The login is stored in the instance's own volume and
survives restarts and updates.

Run `paddock` without arguments to open the terminal UI. Press `?` for its keys.

## Usage

| Command | Description |
| --- | --- |
| `create <tool> <name> <path>` | create an instance for a directory |
| `attach <name>` | run the agent; `--yolo` skips its permission prompts |
| `shell <name>` | open a shell in the container |
| `start`, `stop`, `recreate`, `rm <name>` | manage the containers |
| `list` | list instances |
| `domains <name> add\|rm <domain>` | change the allowlist; applies immediately |
| `packages <name> add\|rm <package>` | add Arch Linux packages to the instance |
| `settings <name> on\|off <setting>` | turn optional features of the agent on or off |
| `logs <name> -f` | follow allowed and denied requests |
| `check <name>` | check the workspace before using Git on the host |
| `build <tool>` | build or update the images |

`example.com` allows one host, `.example.com` also its subdomains. See the
[full reference](docs/usage.md) and [configuration](docs/configuration.md).

## How it works

```
             host (your user, rootless Podman)
 ┌──────────────────────────────────────────────────────┐
 │  internal network, no gateway, no DNS                │
 │  ┌─────────────┐   HTTP(S)_PROXY   ┌─────────────┐   │
 │  │ agent       │ ────────────────> │ proxy       │ ──┼──> allowed domains
 │  │ /workspace  │                   │ Squid       │   │
 │  └─────────────┘                   └─────────────┘   │
 └──────────────────────────────────────────────────────┘
```

Each instance has its own agent and proxy containers, networks and home volume. The proxy
denies by default, and it blocks private and loopback addresses even for allowed names.
TLS is not intercepted. See the [security model](docs/security.md).

## Git

Commit, branch and rebase work in the container. Fetch and push on the host: instances
have no Git credentials.

The agent can still write to most of `.git` and create nested repositories, which can make
Git on the host run commands. paddock warns about known cases on `start`, `stop` and
`check`. [Git](docs/security.md#git) in the security model explains the warnings.

## Limitations

- An agent can send data to any domain you allow. Keep the allowlist narrow.
- The agent can change every other file in the workspace. Review build files, scripts and
  tests before you run them on the host.
- Containers share the host's kernel. Use a virtual machine for untrusted code.

## Contributing

See [Development](docs/development.md) for the tests and versioning.

## License

Copyright (C) 2026 Tim Teichmann. Licensed under the GNU General Public License, version 2
or later ([GPL-2.0-or-later](LICENSE)).
