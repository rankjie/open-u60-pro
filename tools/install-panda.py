#!/usr/bin/env python3
"""Install the U60 PandaFan bundle, preserving all existing credential sources."""
import argparse
import hashlib
import importlib.util
from pathlib import Path
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    args = parser.parse_args()
    adb = ["adb", "-s", args.serial]
    spec = importlib.util.spec_from_file_location("screen_install", ROOT / "tools/install-touchscreen.py")
    screen = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(screen)
    screen.SCREEN_BOOT_ENTRY = "/etc/init.d/openu60-panda start >/tmp/openu60-panda.boot.log 2>&1 &"
    app = ROOT / "target/panda/app"
    archive = ROOT / "target/panda/install.tar.gz"
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(app, arcname="app.new")
    artifacts = [(archive, "/tmp/openu60-panda.install.tar.gz"),
                 (ROOT / "target/aarch64-unknown-linux-musl/release/zte-agent", "/tmp/openu60-panda.agent"),
                 (ROOT / "scripts/openu60-panda.init", "/tmp/openu60-panda.init")]
    checks = []
    for path, remote in artifacts:
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        subprocess.run(adb + ["push", str(path), remote], check=True, capture_output=True, timeout=60)
        checks.append(f'test "$(sha256sum {remote} | cut -d " " -f1)" = {digest}')
    script = "\n".join(checks) + '''
test -x /data/local/tmp/start_zte_agent.sh
mkdir -p /data/openu60-panda
chmod 700 /data/openu60-panda
tar -xzf /tmp/openu60-panda.install.tar.gz -C /data/openu60-panda
if test -x /etc/init.d/openu60-panda; then /etc/init.d/openu60-panda stop; fi
if test -e /data/openu60-panda/app.previous; then rm -rf /data/openu60-panda/app.previous; fi
if test -e /data/openu60-panda/app; then mv /data/openu60-panda/app /data/openu60-panda/app.previous; fi
mv /data/openu60-panda/app.new /data/openu60-panda/app
cp /tmp/openu60-panda.init /etc/init.d/openu60-panda
chmod 755 /etc/init.d/openu60-panda
if test ! -e /data/zte-agent.before-panda; then cp -p /data/zte-agent /data/zte-agent.before-panda; fi
chmod 700 /tmp/openu60-panda.agent
cp -p /tmp/openu60-panda.agent /data/zte-agent.panda-new
mv /data/zte-agent.panda-new /data/zte-agent
if pidof zte-agent >/dev/null; then killall zte-agent; fi
sleep 1
/data/local/tmp/start_zte_agent.sh
/etc/init.d/openu60-panda start
sleep 2
pidof zte-agent >/dev/null
/data/zte-agent panda-status >/dev/null
'''
    screen.shell(adb, "set -eu\ntrap 'code=$?; printf \"\\nOPENU60_SCREEN_EXIT:%s\\n\" \"$code\"' EXIT\n" + script, 60)
    screen.configure_boot(adb, True)
    print("PandaFan runtime and agent installed; loopback service and native status verified. Boot entry registered.")


if __name__ == "__main__":
    main()
