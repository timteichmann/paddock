# Configuration

## Files

Shipped defaults live in the data directory (`share/` in the repository):

```
share/
  config                      default limits and relabel flag
  domains.txt                 domains every instance may reach (empty by default)
  Containerfile.proxy
  Containerfile.base          shared base of all agent images
  PADDOCK.md                  sandbox notes for the agent, built into the base image
  tools/<tool>/
    tool.conf                 command, yolo_args, npm_package, protect_paths
    Containerfile             FROM paddock-base; installs the tool (build arg TOOL_VERSION)
    domains.txt               domains every instance of this tool may reach
    env                       environment set in the agent container (KEY=VALUE)
    settings/<setting>.env    environment changes of a setting (see below)
```

Your own files live in the config directory. A file there at the same relative
path as a data file replaces it, e.g. `~/.config/paddock/domains.txt` or
`~/.config/paddock/tools/claude/Containerfile`. `config` is the exception: its
keys are merged over the defaults, so it only needs the settings you change. A
new directory `~/.config/paddock/tools/<tool>/` with a `tool.conf` and a
`Containerfile` adds a tool.

```
~/.config/paddock/            (mode 0700, never mounted into the agent)
  config                      optional: settings that differ from share/config
  images                      written by `paddock build`: built version per tool
  build/                      optional extra build-context files (e.g. a corporate CA)
  squid-extra.conf            optional, included at the end of every squid.conf (e.g. cache_peer; tunnels
                              still go through the check of the TLS name first)
  ...                         optional overrides of data files (see above)
  instances/<name>/
    tool                      the instance's tool
    workspace                 absolute host path
    domains.txt               per-instance extra domains
    packages.txt              per-instance extra pacman packages (see below)
    settings.txt              tool settings that are on for this instance (see below)
    proxy/                    generated: squid.conf, allowlist.txt, tls.pem (mounted read-only into the proxy)
    session.lock              held by running attach/shell sessions
    keep-running              present while an instance started with `paddock start` runs
```

An instance's allowlist is `domains.txt` + `tools/<tool>/domains.txt` +
`instances/<name>/domains.txt`; `paddock domains <name> list` shows each entry's
source.

Domains are `example.com` (exact) or `.example.com` (with all subdomains). IPs, URLs,
ports, globs and bare TLDs are rejected. Overlapping entries are merged, because Squid
treats them as fatal.

## `config`

| Key | Default | |
| --- | --- | --- |
| `agent_memory`, `agent_cpus`, `agent_pids_limit` | `4g`, `8`, `2048` | limits of the agent container; empty disables a limit |
| `proxy_memory`, `proxy_cpus`, `proxy_pids_limit` | `256m`, `0.5`, `256` | limits of the proxy container |
| `relabel` | empty | SELinux relabel flag for bind mounts: `Z`, or `z` if instances share a workspace |
| `stop_on_exit` | `yes` | stop an instance with its last session, see [Sessions](usage.md#sessions) |
| `mouse` | `yes` | use the mouse in the TUI |
| `bell` | `no` | ring the terminal's bell in the TUI when a request is denied |
| `mascot` | `yes` | show the horse in the TUI |
| `split_width` | `160` | columns from which attach in the TUI, in tmux, also shows a shell of the host, see [Usage](usage.md#a-shell-of-the-host-next-to-the-agent); empty: neither tmux nor the shell |

Changed limits and `env` files take effect with `paddock recreate <name>`.

## Packages

Packages that only one project needs, e.g. `godot` for a game, do not have to
go into the shared Containerfiles. Like `domains.txt`, each instance has its own
`packages.txt`:

```bash
paddock create claude game ~/src/game --packages godot
paddock packages game add blender      # builds localhost/paddock-inst:game
paddock recreate game                  # switches the instance to it
paddock packages game list|rm|edit
```

- For an instance with packages, paddock builds `localhost/paddock-inst:<name>`
  `FROM` the instance's tool image with
  `pacman -Syu --noconfirm --needed <packages>` (a full upgrade, because Arch
  does not support partial upgrades) and strips setuid bits again. Instances
  without packages use the tool image directly.
- The build runs on the host like `paddock build`, not through the instance's
  proxy, so the Arch mirrors do not need to be allowlisted. The agent cannot
  change the list; only you can.
- `add`, `rm` and `edit` build the new image first and save the list only if
  the build succeeds, so an unknown package changes nothing. The running
  containers keep their image until `paddock recreate <name>`; `start` and
  `attach` warn while the list and the containers differ.
- `recreate` rebuilds the image when it is out of date, e.g. after
  `paddock build <tool>` produced a new tool image. Without packages it
  removes the instance image. `rm` removes it as well.
- Names are official Arch repository packages or groups (`[A-Za-z0-9@._+-]`, not
  starting with `-` or `.`). For AUR packages or anything else, override the
  tool's Containerfile (see [Files](#files)); that applies to all instances of
  the tool.

## Tool settings

Some tool features need more than the defaults allow. A tool offers them as
settings, which are off unless you turn them on for an instance:

```bash
paddock settings web list               # settings of the instance's tool, on/off, description
paddock settings web on remote-control
paddock recreate web                    # the environment is set when containers are created
paddock settings web off remote-control
paddock create claude web ~/src/web --settings remote-control
```

- A setting is a file `tools/<tool>/settings/<setting>.env` with `KEY=VALUE`
  lines that are applied over `tools/<tool>/env`; an empty value removes the
  variable. Its first comment line is the description `list` shows. Add your
  own, or override a shipped one, in `~/.config/paddock/tools/<tool>/settings/`
  (see [Files](#files)).
- Changes take effect on `paddock recreate <name>`; `start` and `attach` warn
  while the settings and the containers differ. The agent cannot change them.

Claude Code settings:

- `remote-control`: lets you use `/remote-control`. Remote Control needs
  Claude Code's feature flags, which Claude Code turns off when
  `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `DISABLE_TELEMETRY` or
  `DO_NOT_TRACK` is set. The setting removes
  `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`; the other defaults above stay.
  Claude Code then also sends its telemetry. Requests to allowlisted hosts
  (`api.anthropic.com`) go through; others, e.g. to Datadog, are denied by the
  proxy and show up in `paddock logs`.
- `claude-ai-connectors`: loads the connectors of your claude.ai account
  (Gmail, Google Drive, Slack, ...). They run through the allowlisted API
  host, so the agent can read and send data through them whatever the
  instance's allowlist says. Connectors whose server is on another host also
  need that host allowlisted.

## Agent instructions

The base image contains `/etc/paddock/PADDOCK.md`. It tells the agent what the
sandbox looks like, and that it cannot widen it itself: when the proxy blocks a
domain or it needs a system package, it should stop and ask you, giving the
exact `paddock domains <instance> add ...` or `paddock packages <instance> add ...`
command.
The instance name comes from `$PADDOCK_INSTANCE`.

It also has the agent ask you a few questions in its first session in a
workspace: the commit message format, trailers and attribution, the author
identity, and anything else it should know. You decide whether the answers go
into the project's `AGENTS.md` (tracked, for every agent and contributor) or
only into the agent's own notes in the instance's home volume.

So that the agent reads it in every session, each tool's image also has it
where the tool looks for global instructions; for Claude Code that is
`/etc/claude-code/CLAUDE.md`, its managed instructions file. It is read in
addition to the project's own `CLAUDE.md`/`AGENTS.md`, owned by root and so
read-only for the agent, and nothing is written into your workspace.

`PADDOCK.md` can be overridden in the config dir. A changed `PADDOCK.md` takes
effect after `paddock build <tool>` and `paddock recreate <name>`; if you
override `Containerfile.base` or a tool's `Containerfile`, keep their
`COPY PADDOCK.md` lines.

Earlier versions wrote an `AGENTS.md` pointing to `/etc/paddock/PADDOCK.md`
into workspaces. paddock leaves such files alone; delete them if you no
longer want them. `create --no-agents-md` and the `agents_md` setting are
ignored with a warning.

## Images

All images are built from `archlinux:latest`, whatever distro the host runs:

- `paddock-proxy`: Squid only.
- `paddock-base`: bash, git, ripgrep, curl, python and nodejs/npm. No sudo is
  installed, and setuid bits are stripped.
- `paddock-<tool>:<version>`: `FROM paddock-base`, plus the tool at a pinned
  version (`paddock build <tool> --version X`; without `--version`, the latest
  version of the tool's npm package is resolved and pinned).
- `paddock-inst:<name>`: only for instances with
  [extra packages](#packages): the tool image plus those packages.

Claude Code runs with `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (no
telemetry, error reporting or update checks), so only the allowlisted API and
login hosts are contacted. `share/tools/claude/env` also turns off on their
own: updates (`DISABLE_AUTOUPDATER`, `DISABLE_UPDATES`; `claude update`
refuses too), error reporting, `/feedback` (it uploads the session) and the
feedback survey, claude.ai connectors (`ENABLE_CLAUDEAI_MCP_SERVERS=false`), Artifacts (they publish to claude.ai) and the official plugin
marketplace's automatic install. The `remote-control` and
`claude-ai-connectors` [settings](#tool-settings) relax this for one
instance.

Arch is rolling, but podman reuses cached layers until the `archlinux:latest`
image itself changes; `paddock build <tool> --refresh` rebuilds every layer
with current packages. Run `paddock recreate <name>` afterwards.
