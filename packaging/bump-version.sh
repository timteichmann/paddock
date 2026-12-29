#!/usr/bin/env bash
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Raises the last number of the version (x.y.Z) in Cargo.toml and Cargo.lock on
# main and pushes that as a commit. .github/workflows/version.yml runs it after
# each merge; it throws away local changes, so do not run it in your checkout.
#
#   packaging/bump-version.sh BEFORE AFTER    commits of main before and after the merge
#
# Does nothing if the merge changed the version itself: x.y is raised by hand.
set -euo pipefail

version() { sed -n 's/^version = "\(.*\)"$/\1/p' | head -n1; }

[[ ${GITHUB_ACTIONS-} == true ]] || { echo "only for GitHub Actions" >&2; exit 2; }
before=$(git show "${1:?}:Cargo.toml" | version)
after=$(git show "${2:?}:Cargo.toml" | version)
if [[ $before != "$after" ]]; then
  echo "the merge changed the version from $before to $after"
  exit 0
fi

# Another merge can get in between: then start again from the new main.
for _ in 1 2 3 4 5; do
  git fetch -q origin main
  git checkout -q --detach -f origin/main
  old=$(version <Cargo.toml)
  [[ $old =~ ^([0-9]+\.[0-9]+)\.([0-9]+)$ ]] || { echo "version '$old' is not x.y.z" >&2; exit 1; }
  new=${BASH_REMATCH[1]}.$((BASH_REMATCH[2] + 1))
  sed -i "0,/^version = /s/^version = .*/version = \"$new\"/" Cargo.toml
  sed -i "/^name = \"paddock\"\$/{n;s/^version = .*/version = \"$new\"/}" Cargo.lock
  git commit -q -m "Version $new" Cargo.toml Cargo.lock
  if git push -q origin HEAD:main; then
    echo "$old -> $new"
    exit 0
  fi
done
echo "could not push to main" >&2
exit 1
