# Development

## Tests

```bash
cargo fmt --check && cargo clippy --all-targets && cargo test
shellcheck install.sh packaging/bump-version.sh completions/paddock.bash tests/*.sh tests/podman-stub
cargo build --release        # the scripts below test target/release/paddock
tests/scenarios.sh           # commands against a fake podman, in seconds
tests/tui.py                 # the TUI on a pseudo-terminal, against the same stub; needs tmux for `split`
tests/proxy.py               # the generated squid.conf in a real Squid; needs squid (with OpenSSL), openssl, curl
tests/distro.sh              # install tests in fresh ubuntu and arch containers
tests/distro.sh arch-pkg     # build, namcap, install and remove the Arch package
tests/acceptance.sh          # real containers on this host, after `paddock build claude`
```

Tests must not depend on time: no `sleep` and no "nothing came for 0.3 s". Wait for
what shows that something happened, such as output, a line in a log or the end of a
process, and to show that nothing happens, for the result of something later. Time
limits are only there to end a test that would hang.

Nor may they depend on the machine: no startup files of its shells, and no order that
nothing promises, such as that of `find`. Before typing into a shell, wait for its prompt.

Each thing is tested once, where that is cheapest: functions in the unit tests, what
paddock decides, prints and passes to podman in `tests/scenarios.sh`, and only what needs
the real Podman, kernel, network or images in `tests/acceptance.sh`.

GitHub Actions (`.github/workflows/ci.yml`) runs all but the acceptance tests on
pushes to `main` and pull requests; start the workflow by hand with `acceptance`
checked to run those too.

`tests/scenarios.sh` runs paddock against `tests/podman-stub`, which only keeps
state, and compares output, exit statuses, podman commands and the files written
with `tests/expected`. After a change that is meant, run it with `--update` and
review the diff: it shows, for example, a hardening flag that got lost.

`tests/distro.sh [ubuntu] [debian] [arch] [fedora]` runs `tests/install-test.sh`
in a fresh container per distro (podman or docker). It installs the host
packages, checks the `paddock doctor` hints before and after, and runs
`install.sh` with a user, system, custom and `DESTDIR` prefix, a reinstall and an
uninstall. It does not start instances, because that would need nested
rootless Podman. Behind a proxy, pass
`PD_ENGINE_ARGS=--network=host` and `PD_TEST_CA=/path/ca.crt` (HTTP(S)_PROXY are
passed through). `arch-pkg` copies the checkout, runs `makepkg` in
`packaging/arch`, and installs, upgrades (after a test commit) and removes the package.

`tests/acceptance.sh` creates `t1`/`t2`/`t3` (workspaces `/tmp/pd-t1` to `/tmp/pd-t3`) and
cleans up. Overrides: `PD_TEST_DENIED` (domain toggled in
test 5, default `example.com`), `PD_TEST_DOMAIN2` (default `example.org`),
`PD_TEST_PUBLIC_DNS=0` (skip the nip.io private-IP check), `PD_TEST_KEEP=1`.

## Versions

The version `x.y.z` is in `Cargo.toml`. In each pull request to `main`, the job `bump` in
`.github/workflows/ci.yml` raises `z` once, pushes a commit "Version x.y.z" to the pull
request's branch and starts CI for it, so pull before you push to the branch again. For a
new `x` or `y`, change the version in `Cargo.toml` and run `cargo check`, which updates
`Cargo.lock`; a branch that changes the version itself is left as it is.

Two pull requests open at the same time get the same version. After the first is merged,
update the second from `main` ("Update branch"), and it gets the next one. Pull requests
from forks are not raised, as the workflow cannot push to them.

The ruleset of `main` can require the CI jobs and `bump`, together with "Require branches
to be up to date before merging". Then, forks aside, nothing is merged before its version is
raised, and no two merges get the same version.
