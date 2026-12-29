#!/usr/bin/env bash
# Copyright (C) 2026 Tim Teichmann
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Raises the last number of the version (x.y.Z) in Cargo.toml and Cargo.lock and
# pushes that as a commit to the branch of a pull request.
# .github/workflows/version.yml runs it on each push to a pull request.
#
#   packaging/bump-version.sh BRANCH    the pull request's branch, checked out
#
# Does nothing if the branch already changed the version since it left main, so
# a pull request gets one such commit, and none if x.y was raised by hand.
set -euo pipefail

version() { sed -n 's/^version = "\(.*\)"$/\1/p' | head -n1; }

[[ ${GITHUB_ACTIONS-} == true ]] || { echo "only for GitHub Actions" >&2; exit 2; }
branch=${1:?}
base=$(git merge-base origin/main HEAD)
old=$(git show "$base:Cargo.toml" | version)
now=$(version <Cargo.toml)
if [[ $now != "$old" ]]; then
  echo "the branch already changes the version from $old to $now"
  exit 0
fi

[[ $old =~ ^([0-9]+\.[0-9]+)\.([0-9]+)$ ]] || { echo "version '$old' is not x.y.z" >&2; exit 1; }
new=${BASH_REMATCH[1]}.$((BASH_REMATCH[2] + 1))
sed -i "0,/^version = /s/^version = .*/version = \"$new\"/" Cargo.toml
sed -i "/^name = \"paddock\"\$/{n;s/^version = .*/version = \"$new\"/}" Cargo.lock
git commit -q -m "Version $new" -- Cargo.toml Cargo.lock
# Refused if the branch got another push meanwhile; that push has its own run.
git push -q origin "HEAD:refs/heads/$branch"
echo "raised the version from $old to $new"
