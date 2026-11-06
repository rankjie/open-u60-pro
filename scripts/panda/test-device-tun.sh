#!/bin/sh
# Credential-free E2E on U60: a namespace client traverses the real TUN.
set -eu
test "$(id -u)" = 0
test -z "$(pidof pandacore)"
namespace=openu60-panda-test
work=/tmp/openu60-panda-tun-test
test ! -e "$work"
mkdir -m 700 "$work"
core_pid=''
step=namespace
cleanup() {
    code=$?
    if test "$code" != 0; then printf 'U60 TUN E2E failed at %s (exit %s).\n' "$step" "$code"; fi
    if test -n "$core_pid"; then kill -TERM "$core_pid" 2>/dev/null || true; wait "$core_pid" 2>/dev/null || true; fi
    iptables -D FORWARD -i opanda-host -o opanda-test -j ACCEPT 2>/dev/null || true
    iptables -D FORWARD -i opanda-test -o opanda-host -j ACCEPT 2>/dev/null || true
    ip netns delete "$namespace" 2>/dev/null || true
    ip link delete opanda-host 2>/dev/null || true
    rm -rf "/etc/netns/$namespace"
    rm -rf "$work"
}
trap cleanup EXIT INT TERM
ip netns add "$namespace"
ip link add opanda-host type veth peer name opanda-client
ip link set opanda-client netns "$namespace"
ip addr add 10.203.60.1/30 dev opanda-host
ip link set opanda-host up
ip netns exec "$namespace" ip addr add 10.203.60.2/30 dev opanda-client
ip netns exec "$namespace" ip link set opanda-client up
ip netns exec "$namespace" ip link set lo up
ip netns exec "$namespace" ip route add default via 10.203.60.1
mkdir -p "/etc/netns/$namespace"
printf 'nameserver 1.1.1.1\n' > "/etc/netns/$namespace/resolv.conf"
cat > "$work/config.json" <<'JSON'
{"mixed-port":19080,"external-controller":"127.0.0.1:19090","allow-lan":false,"ipv6":false,"mode":"rule","log-level":"error","tun":{"enable":true,"device":"opanda-test","stack":"panda","auto-route":true,"auto-detect-interface":true,"include-interface":["opanda-host"],"dns-hijack":["any:53"],"mtu":1500},"dns":{"enable":true,"listen":"127.0.0.1:19053","enhanced-mode":"fake-ip","fake-ip-range":"198.18.0.1/16","nameserver":["1.1.1.1","8.8.8.8"]},"proxies":[],"rules":["MATCH,DIRECT"]}
JSON
/data/openu60-panda/app/usr/bin/pandacore -d "$work" -f "$work/config.json" > "$work/core.log" 2>&1 &
core_pid=$!
step=core-start
ready=0
for attempt in 1 2 3 4 5 6 7 8 9 10; do
    if curl --max-time 1 -sf http://127.0.0.1:19090/version >/dev/null; then ready=1; break; fi
    sleep 1
done
test "$ready" = 1
step=policy-route
iptables -I FORWARD -i opanda-host -o opanda-test -j ACCEPT
iptables -I FORWARD -i opanda-test -o opanda-host -j ACCEPT
ip -4 route get 1.1.1.1 from 10.203.60.2 iif opanda-host | grep -q 'dev opanda-test'
step=dns
ip netns exec "$namespace" nslookup example.com 1.1.1.1 > "$work/dns.txt"
grep -q '198.18.' "$work/dns.txt"
step=https
code=$(ip netns exec "$namespace" curl --max-time 20 -s -o /dev/null -w '%{http_code}' https://example.com)
test "$code" = 200
printf 'U60 TUN E2E passed: namespace LAN client, policy route, UDP DNS fake-IP, HTTPS 200.\n'
