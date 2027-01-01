# Security model

What paddock isolates, what it does not, and what to check before you run git or
other tools on a workspace the agent can write to.

## Isolation

- **Filesystem:** only the workspace is bind-mounted (`/workspace`), with
  `.git/config`, `.git/hooks`, `.git/info` and `.git/commondir` read-only (see [Git](#git)), and the tool's
  project settings read-only (see
  [Tool settings in the workspace](#tool-settings-in-the-workspace)). Home is a
  per-instance named volume, so one instance cannot plant hooks or settings in
  another. No host sockets, no `$HOME`, no host credentials.
- **Ownership:** `--userns=keep-id --user $UID:$GID`. Files created by the agent
  are owned by you on the host.
- **Network:** the agent is only on `pd-<n>-int` (`--internal`, no gateway, no
  default route, `--disable-dns`, `--dns=none`). It reaches the proxy through a
  static `/etc/hosts` entry, so DNS tunnelling is not available either. Programs
  that ignore `HTTPS_PROXY` simply fail. `NODE_USE_ENV_PROXY=1` is set so that
  Node's built-in `fetch` uses the proxy too.
- **Proxy:** Squid listens only on its internal-network address. Policy is
  default deny: source must be the instance's subnet; host must be allowlisted
  (`dstdomain -n`, no reverse DNS); `CONNECT` only to 443; plain HTTP only to
  port 80; destinations that resolve to loopback, RFC 1918, CGNAT, link-local,
  documentation/benchmark ranges, multicast, and IPv6 ULA/link-local/mapped/NAT64
  are denied even when the name is allowlisted. The name in the TLS connection has to be
  allowlisted too: Squid reads it and passes the connection on unchanged. No TLS
  interception; the certificate in `proxy/tls.pem` is only there because Squid
  demands one, and nothing trusts it.
- **Hardening:** both containers run with `--cap-drop=ALL`, `no-new-privileges`,
  pids/memory/cpu limits, no `--privileged`, no devices, and no host network,
  PID or IPC namespaces. The proxy runs as an unprivileged user on a read-only
  rootfs. The agent image has no sudo, and setuid bits are stripped.

## Known limitations

- Exfiltration to allowlisted domains is possible (non-goal). Allowlisting a broad
  domain such as `.githubusercontent.com` or `.amazonaws.com` widens it a lot.
- Many sites share the servers of a CDN. The proxy ends a TLS connection that asks an
  allowed host for a name (SNI) that is not allowed. It cannot see more without
  intercepting TLS: a connection that names no site or hides the name (ECH), or a
  `Host` header inside that names another one. Most CDNs refuse these, but not all.
- If the host has a **public** IP and an allowlisted name resolves to it, the
  proxy will connect to it. Private and host-internal addresses are blocked.
- Squid resolves a name once for the policy check and reuses that answer to
  connect, so DNS rebinding is limited to its ipcache behaviour.
- The agent can change any file in the workspace. Review its changes before
  you run them on the host: build files, scripts, tests, `.envrc`, editor
  settings and the like run with your full permissions there.
- The TUI can open a shell of the host next to the agent (`split_width`). The agent
  cannot reach it or its tmux, but what you type there runs with your permissions.
  The workspace is checked when you go to that shell, not while you stay in it: with a
  prompt that shows the git status, what the agent plants meanwhile (see
  [nested repositories](#git)) can run at the next prompt. Go back to the agent's
  pane when you are done, or set `split_width=` to have no such shell.
- The agent can see the host path of the workspace and of Podman's storage, and so your
  username, in `/proc/self/mountinfo`. The kernel shows it for every bind mount. It gives
  no access to these paths; if a directory name is confidential, keep the workspace elsewhere.
- Kernel and Podman escapes are out of scope; use a VM for untrusted code.

## Workspace paths

`create` refuses a workspace that is, contains or is inside:

- `/`, `$HOME` or a parent of `$HOME`
- a hidden directory of `$HOME` (`~/.config`, `~/.local`, `~/.ssh`, ...)
- the paddock config dir, the data dir or the directory of the `paddock`
  program (e.g. a checkout you run `target/release/paddock` from)
- `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_RUNTIME_DIR` and Podman's storage
- tmux's sockets, `tmux-<uid>` in `/tmp` and `$TMUX_TMPDIR`: with one, the agent could
  type into your shells. So `/tmp` itself is refused, but not a directory in it
- another instance's workspace (two instances may share the same
  workspace; on SELinux hosts this needs `relabel=z`)

All but Podman's storage is checked again before the containers are created or
started, and by `check` and the TUI's attach. So an instance of an older paddock whose
workspace is no longer allowed does not start: remove it and create it elsewhere.
Also, if the workspace now resolves to a different path, e.g. because a directory in the path
was replaced by a symlink, paddock refuses to start. Filesystems mounted below
the workspace are not visible in the instance. It also refuses if `.git`, or
another path in the workspace that is mounted on its own, was replaced by a
symlink. The agent of another instance with the same workspace could do that,
if that instance was created before the path existed or for another tool.

## Git

The workspace is a bind mount of a host directory, so do all remote git work
(fetch, pull, push, PRs) on the host. Instances get no git credentials and need
no access to GitHub or other forges; `git` in the image is for local commits,
diffs and history in `/workspace`.

git on the host runs commands configured in `.git/config` (e.g.
`core.fsmonitor`, `core.pager`, diff and filter drivers) and `.git/hooks`. So
that the agent cannot set these, paddock mounts `.git/config`, `.git/hooks`
and `.git/info` read-only in the instance if the workspace has a `.git`
directory when the containers are created. `.git/info` holds `exclude` (hides
files from `git status`), `grafts` (rewrites the history git shows) and
`attributes`. The agent can still commit, branch, merge, rebase and run
`gc`; commands that write `.git/config` (`git config`, `git remote add`,
setting an upstream) or `.git/info` (`git sparse-checkout`) fail inside the
instance. A `.git` file (worktree, submodule) is mounted read-only as a whole.

- If the repository is created after the instance (`git init` or `git clone`
  inside it), run `paddock recreate <name>`; `start` and `stop` remind you.
- `.git/commondir` makes git read config and hooks from another directory. So
  that the agent cannot create it, paddock creates it with the content `.`,
  which names `.git` itself and changes nothing for git, and mounts it
  read-only. `start` and `stop` warn if it names another directory. It stays
  after `paddock rm`; you can delete it then.
- Changes you make to `.git/config` on the host (e.g. `git remote add`) are
  visible in the instance after `paddock recreate <name>`.
- With `extensions.worktreeConfig` set, `.git/config.worktree` is mounted
  read-only as well (created empty if missing).

The rest of `.git` stays writable, because commits need it. What the agent
can do there, and what paddock checks at `start` and `stop`, and on demand
with `paddock check <name>` (exits 1 if it warns):

- **Hooks and config files in the workspace.** With `core.hooksPath` set to
  a directory in the workspace (Husky sets `.husky/_`), git on the host runs
  hooks the agent can write, and `include.path` can name a config file it can
  write. paddock warns while `.git/config` has such an entry. Check the files
  before you commit on the host, or skip the hooks with
  `git -c core.hooksPath=/dev/null commit`. Not checked: your own
  `~/.gitconfig`, the config a `.git` file (worktree, submodule) leads to, and
  programs in the workspace that hooks or filters run.
- **A planted rebase runs commands.** The agent can create
  `.git/rebase-merge/` by hand with `exec` lines in `git-rebase-todo`.
  `git status` on the host then shows a rebase in progress, and
  `git rebase --continue` (or an editor's Continue button) runs those lines
  with your permissions. paddock warns about `exec` lines; check them or run
  `git rebase --abort`.
- **Replace refs** (`refs/replace/*`) make `git log`, `git show` and
  `git diff` on the host show other content than the commits that are
  pushed. paddock warns when there are any; `git --no-replace-objects` or
  `core.useReplaceRefs=false` shows the real content. Not checked: a repository with
  the `reftable` format.
- **`objects/info/alternates`** makes git on the host read objects from other
  directories, including your other repositories; a push can then upload
  their content. It cannot be mounted read-only (the agent could rename
  `objects/info`, which `gc` writes to), so paddock records it when the
  containers are created and warns when it changes. If you change it
  yourself, run `paddock recreate <name>`.
- **`.git/remotes` and `.git/branches`** define remotes in an old way. git uses them for a
  remote that `.git/config` does not have, such as `origin` in a repository without one,
  and a push to a directory runs the hooks there. paddock warns when there are any.
- **Symlinked `objects`, `objects/info` or `refs`** make git on the host
  read and write elsewhere; paddock warns about them.
- **Refs and history are the agent's.** It can move any branch or tag, and
  also the remote-tracking refs (`origin/main`), so that `git status`
  ("ahead by 1") or `git log origin/main..` show fewer commits than a push
  sends. Run `git fetch` before you review (it resets the remote-tracking
  refs), and check what a push sends with `git push --dry-run` or
  `git log <remote>/<branch>..<branch>` after the fetch. Reflogs can be
  rewritten too.

Settings for git on the host (`~/.gitconfig`) that take away more of this:

```ini
[core]
    useReplaceRefs = false   # ignore refs/replace in log, show and diff
[safe]
    bareRepository = explicit # do not use a directory without .git as a repository
[log]
    mailmap = false          # the workspace's .mailmap cannot disguise authors
```

Left over: stale lock files (`index.lock` and the like) only block git on
the host; crafted objects or an index could only harm through a bug in git.

**Nested repositories are not protected.** The agent can create a repository
in a subdirectory (or change a submodule's `.git` file or `.git/modules/*`)
and set its `core.fsmonitor` or hooks. If the workspace's index lists it as a
submodule, which the agent can also arrange, `git status`, `git diff` or
`git add` in the workspace on the host runs git in it with that config. The
same applies to linked worktrees (`.git/worktrees/*`). A directory with `HEAD`,
`objects`, `refs` and `config` is a repository to git even without a `.git`:
running git in it, or entering it with a shell prompt that shows the git status,
uses its config. `safe.bareRepository=explicit` (above) turns that off. paddock cannot prevent
this without taking `.git` away from the agent, so `start` and `stop` warn
when the workspace has nested repositories, submodule repositories in
`.git/modules`, or a linked worktree whose `commondir` points elsewhere or is missing.
They also warn about directories that cannot be listed, as a repository could be hidden there.
When you see such a warning:

- remove nested repositories you did not create yourself, and check the
  config and hooks of the others (`<dir>/.git/config`, `<dir>/.git/hooks`)
  before running git in the workspace;
- `git -c diff.ignoreSubmodules=all status` and `... diff` do not run git in
  submodules; `git add` still does.

## Tool settings in the workspace

Coding agents read settings from the project, and some of them run commands:
Claude Code runs hooks from `.claude/settings.json` and
`.claude/settings.local.json`, and MCP servers from `.mcp.json`. If you also run
the tool on the host in the same directory, settings the agent wrote there
would run with your full permissions. So paddock mounts the tool's
`protect_paths` (from its `tool.conf`) read-only in the instance; for Claude
Code `.claude/` and `.mcp.json`.

- A directory entry (trailing `/`, e.g. `.claude/`) is created in the
  workspace if it is missing, so it is protected from the start. A file entry
  (e.g. `.mcp.json`) is only protected if it exists when the containers are
  created; if it appears later, `start` and `stop` warn until you check it and
  run `paddock recreate <name>`.
- The agent in the instance cannot change these settings either. Claude Code
  there stores permission rules you allow with "don't ask again" in
  `~/.claude/settings.json` in the instance's home volume. To change the
  project's settings, edit them on the host and run `paddock recreate <name>`.
- Entries are single names directly in the workspace. Instructions such as
  `CLAUDE.md` stay writable: they cannot run commands, but review changes to
  them like any other file.
