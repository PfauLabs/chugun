#!/usr/bin/env bash
# Writes Formula/chugun.rb in the Homebrew tap. TAP_DEPLOY_KEY is a write deploy key of the tap.
# usage: update-tap.sh <version> <file with the checksums of the archives>
set -euo pipefail

version=${1:?version}
sums=${2:?checksums}
archive() {
  local file="chugun-$version-$1.tar.gz" sha
  sha=$(awk -v file="$file" '$2 == file { print $1 }' "$sums")
  [ -n "$sha" ] || { echo "no checksum for $file" >&2; exit 1; }
  echo "url \"https://github.com/PfauLabs/chugun/releases/download/v$version/$file\""
  echo "      sha256 \"$sha\""
}
macos=$(archive aarch64-apple-darwin)
linux_x86=$(archive x86_64-unknown-linux-gnu)
linux_arm=$(archive aarch64-unknown-linux-gnu)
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
  version "$version"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    depends_on arch: :arm64
    on_arm do
      $macos
    end
  end

  on_linux do
    on_intel do
      $linux_x86
    end
    on_arm do
      $linux_arm
    end
  end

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
