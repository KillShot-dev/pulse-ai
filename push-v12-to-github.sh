#!/bin/bash
# Pulse AI — one-time clean push of the canonical ~/pulse-core tree to
# KillShot-dev/pulse-ai, replacing the Nov 7 Swift snapshot contents.
# Run in your own Terminal (needs your keychain-backed gh login):
#   bash ~/pulse-core/push-v12-to-github.sh
set -euo pipefail
export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"
cd "$HOME/pulse-core"

echo "==> Checking GitHub login..."
gh auth status

cat > .gitignore <<'EOF'
/target/
**/target/
backups-*/
crates-backup-*/
icon-backup-*/
*.app/
evidence/
telemetryd.log
.DS_Store
EOF

[ -d .git ] || git init -b main
git config user.name >/dev/null 2>&1 || git config user.name "KillShot-dev"
git config user.email >/dev/null 2>&1 || git config user.email "KillShot-dev@users.noreply.github.com"
git remote remove origin >/dev/null 2>&1 || true
git remote add origin https://github.com/KillShot-dev/pulse-ai.git
gh auth setup-git

echo "==> Fetching the existing repo..."
git fetch origin
BRANCH=$(git remote show origin | sed -n 's/.*HEAD branch: //p')
echo "Remote default branch: $BRANCH"

# Adopt the repo history without touching the working tree, then stage the
# current tree over it: Swift files become deletions, the Rust tree additions.
git reset --mixed "origin/$BRANCH"
git add -A
echo "--- Files staged: $(git diff --cached --name-only | wc -l | tr -d ' ') ---"
git diff --cached --stat | tail -3

git commit -m "Pulse AI v1.2 (build 4) — unified Rust/Tauri macOS + Windows source" -m "Replaces the Nov 7 Swift snapshot. Includes the Friendly Wave icon, the fixed build-msix.ps1 kit, and the Dec 18 macOS/Windows updates."
git push -u origin "HEAD:$BRANCH"
echo "PUSH_DONE"
