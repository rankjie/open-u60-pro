#!/bin/bash
# Build the canonical RouterPanda page without including sibling worktree edits.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
source=${1:-$root/../PandaFan/RouterPanda}
build=$root/target/panda/web-build
test ! -e "$build" || { echo "Remove target/panda/web-build before rebuilding" >&2; exit 1; }
mkdir -p "$build"
git -C "$source" archive 120ea7d00970ce6461d84aedf1c0a57b322e1fce web | tar -x -C "$build" --strip-components=1
ln -s "$source/web/node_modules" "$build/node_modules"
cp "$root/scripts/panda/web/openu60-navigation.client.ts" "$build/app/plugins/"
python3 - "$build/nuxt.config.ts" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
text = path.read_text()
needle = '  plugins: [\n    // Electron-related and app-specific plugins preserved\n'
if text.count(needle) != 1:
    raise RuntimeError('Pinned RouterPanda plugin registration changed')
path.write_text(text.replace(needle, "  plugins: [\n    '~/plugins/openu60-navigation.client',\n    // Electron-related and app-specific plugins preserved\n"))
PY
python3 - "$build/app/router/entry.ts" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
text = path.read_text()
needle = '    await new Promise((resolve) => setTimeout(resolve, POLL_MS))\n'
if text.count(needle) != 1:
    raise RuntimeError('Pinned RouterPanda poll loop changed')
text = text.replace(needle, needle + '    await (window as any).openu60WaitUntilVisible?.()\n')
path.write_text(text)
PY
cd "$build"
GIT_COMMIT_SHA=120ea7d npx nuxi generate
find dist -name '*.map' -delete
