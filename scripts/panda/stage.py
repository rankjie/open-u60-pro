#!/usr/bin/env python3
"""Stage the pinned RouterPanda runtime and its unchanged embedded web app."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import io

ROOT = Path(__file__).resolve().parents[2]
ROUTER_REF = "120ea7d00970ce6461d84aedf1c0a57b322e1fce"
CORE_REF = "5bb42bfbdd9595778d73f00d74337786df60f593"


def replace_once(text, before, after):
    if text.count(before) != 1:
        raise RuntimeError(f"Pinned RouterPanda source changed: {before[:60]}")
    return text.replace(before, after, 1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--routerpanda", type=Path, default=ROOT.parent / "PandaFan/RouterPanda")
    parser.add_argument("--core", type=Path, required=True)
    parser.add_argument("--ucode", type=Path, required=True)
    parser.add_argument("--web", type=Path, required=True, help="Generated web directory from the pinned source")
    args = parser.parse_args()
    source = args.routerpanda.resolve()
    ref = subprocess.check_output(["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
    if ref != ROUTER_REF:
        raise RuntimeError("Use the pinned RouterPanda revision; review the adapter before updating it")
    snapshot = ROOT / "target/panda/source"
    if snapshot.exists():
        shutil.rmtree(snapshot)
    snapshot.mkdir(parents=True)
    archive = subprocess.check_output(["git", "-C", str(source), "archive", ROUTER_REF, "files/usr/share", "merlin/ucode"])
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        tar.extractall(snapshot, filter="data")
    source = snapshot
    out = ROOT / "target/panda/app"
    if out.exists():
        shutil.rmtree(out)
    shutil.copytree(source / "files/usr/share", out / "usr/share")
    modules = out / "usr/share/ucode/pandafan"
    shutil.copy(source / "merlin/ucode/pandafan/httpd.uc", modules / "httpd.uc")
    platform = (source / "merlin/ucode/pandafan/platform.uc").read_text()
    platform = replace_once(platform, "export const NAME = stat('/koolshare') ? 'koolcenter' : 'merlin';", "export const NAME = 'u60pro';")
    start = platform.index("function nvram(key) {")
    end = platform.index("function mono_s()", start)
    platform = platform[:start] + """function lan_info() {
    let reply = sh('ip -4 -o addr show dev br-lan');
    let address = match(reply.out, / inet ([0-9.]+)\\//)?.[1];
    if (reply.rc || !address) die('U60 LAN has no IPv4 address');
    return { device: 'br-lan', address };
}

""" + platform[end:]
    start = platform.index("export function board() {")
    end = platform.index("// Pages sign in", start)
    platform = platform[:start] + "export function board() { return { model: 'ZTE U60 Pro', release: 'OpenU60' }; };\n\n" + platform[end:]
    start = platform.index("let names_cache = null;")
    end = platform.index("const BYPASS_MARK", start)
    platform = platform[:start] + "export function client_names() { return {}; };\n\n" + platform[end:]
    platform = platform.replace("{ device: nvram('lan_ifname'), address: nvram('lan_ipaddr') }", "lan_info()")
    start = platform.index("\t// /etc is tmpfs: the store")
    end = platform.index("\tif (!stat(RUN_DIR))", start)
    platform = platform[:start] + platform[end:]
    start = platform.index("function admin_url() {")
    end = platform.index("// The page and its /ubus", start)
    platform = platform[:start] + "function admin_url() { return 'http://127.0.0.1/'; }\n\n" + platform[end:]
    platform = replace_once(platform, "listen: [ { address: lan.address, port: HTTP_PORT }, { address: '127.0.0.1', port: HTTP_PORT } ]", "listen: [ { address: '127.0.0.1', port: HTTP_PORT } ]")
    platform = replace_once(platform, "function apply_bypass() {", """function apply_forward() {
    let r = sh(chain_script('iptables', 'filter', 'PANDAFAN_FWD', 'FORWARD', [
        'iptables -t filter -A PANDAFAN_FWD -i br-lan -o pandafan0 -j ACCEPT',
        'iptables -t filter -A PANDAFAN_FWD -i pandafan0 -o br-lan -j ACCEPT',
    ]));
    if (r.rc) die('U60 TUN forwarding rule failed');
}

function apply_bypass() {
    apply_forward();""")
    platform = replace_once(platform, "export function clear_inbound_bypass() {", "export function clear_inbound_bypass() {\n    sh(remove_script('iptables', 'filter', 'PANDAFAN_FWD', 'FORWARD'));")
    platform = replace_once(platform, "function bypass_present() {", "function bypass_present() {\n    if (sh('iptables -t filter -C FORWARD -j PANDAFAN_FWD && iptables -t filter -C PANDAFAN_FWD -i br-lan -o pandafan0 -j ACCEPT').rc) return false;")
    # Firmware package installers do not apply to the private U60 bundle.
    start = platform.index("export function start_installer(")
    end = platform.index("export const SUPPORT_READ", start)
    platform = platform[:start] + "export function start_installer() { die('Update OpenU60 to update PandaFan'); };\n\n" + platform[end:]
    # The Merlin diagnostics enumerate NVRAM. The U60 adapter must never
    # inspect a firmware credential store, even when support logs are requested.
    start = platform.index("export const SUPPORT_READ")
    platform = platform[:start] + """export const SUPPORT_READ = {
    files: [],
    dirs: [ '/tmp/pandafan/', `${PREFIX}/usr/share/pandafan/` ],
    deny: [ '/tmp/openu60-panda/local-token', '/tmp/openu60-panda/sessions.json', '/tmp/openu60-panda/config.json' ],
};
export function diag_tasks(ctx) {
    return [ { id: 'u60.route', sh: 'ip -4 rule; ip -4 route show table 2022' },
        { id: 'u60.forward', sh: 'iptables -t filter -S PANDAFAN_FWD' } ];
};
export function diag_secret_tasks() { return []; };
export function diag_secret_values(R, lib) { return []; };
export function diag_analyze(R, ctx, add, lib) {
    add('system.firmware', 'INFO', 'ZTE U60 Pro / OpenU60', []);
};
"""
    (modules / "platform.uc").write_text(platform)
    daemon = out / "usr/share/pandafan/pandafand.uc"
    text = daemon.read_text()
    extra = (ROOT / "native/panda/methods.uc.inc").read_text()
    text = replace_once(text, "const methods = {", "const methods = {\n" + extra)
    daemon.write_text(text)
    for path in (out / "usr/share").rglob("*"):
        if path.is_file() and path.suffix in (".uc", ".sh"):
            text = path.read_text().replace("/etc/pandafan", "/data/openu60-panda/state").replace("/var/run/pandafan", "/tmp/openu60-panda")
            path.write_text(text)
    for name, binary in (("pandacore", args.core), ("ucode", args.ucode)):
        data = binary.read_bytes()
        if data[:6] != b"\x7fELF\x02\x01" or int.from_bytes(data[18:20], "little") != 183:
            raise RuntimeError(f"Expected AArch64 ELF: {name}")
        dest = out / "usr/bin" / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        dest.chmod(0o755)
    shutil.copytree(args.web, out / "www/pandafan")
    assets = ROOT / "mobile/ios/OpenU60/Resources/RouterPanda"
    if assets.exists():
        shutil.rmtree(assets)
    shutil.copytree(args.web, assets)
    manifest = {"routerpanda": ROUTER_REF, "core": CORE_REF, "files": {
        str(p.relative_to(out)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(out.rglob("*")) if p.is_file()}}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"Staged RouterPanda {ROUTER_REF[:12]}, core {CORE_REF[:12]} and embedded iOS assets")


if __name__ == "__main__":
    main()
