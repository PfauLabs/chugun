#!/usr/bin/env bash
# Writes Formula/chugun.rb in the Homebrew tap. TAP_DEPLOY_KEY is a write deploy key of the tap.
# usage: update-tap.sh <version> <sha256 of the macOS archive>
set -euo pipefail

version=${1:?version}
sha=${2:?sha256}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

(umask 077 && printf '%s\n' "${TAP_DEPLOY_KEY:?}" > "$work/key")
echo "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl" > "$work/known_hosts"
export GIT_SSH_COMMAND="ssh -i $work/key -o IdentitiesOnly=yes -o UserKnownHostsFile=$work/known_hosts"

git clone -q --depth 1 git@github.com:PfauLabs/homebrew-tap.git "$work/tap"
cat > "$work/tap/Formula/chugun.rb" <<EOF
class Chugun < Formula
  desc "One Rust build for all your git worktrees"
  homepage "https://github.com/PfauLabs/chugun"
  url "https://github.com/PfauLabs/chugun/releases/download/v$version/chugun-$version-aarch64-apple-darwin.tar.gz"
  version "$version"
  sha256 "$sha"
  license any_of: ["MIT", "Apache-2.0"]

  depends_on arch: :arm64
  depends_on :macos

  def install
    bin.install "chugun"
  end

  def caveats
    <<~TEXT
      Make Cargo use chugun:
        chugun init
      Before you uninstall chugun, take it out of the Cargo configuration, or Cargo stops working:
        chugun init --remove
    TEXT
  end

  test do
    assert_match "chugun #{version}", shell_output("#{bin}/chugun --version")
  end
end
EOF

cd "$work/tap"
git add Formula/chugun.rb
if git diff --cached --quiet; then
  echo "the formula is up to date"
  exit 0
fi
git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
  commit -qm "chugun v$version"
git pull -q --rebase
git push -q origin HEAD:main
