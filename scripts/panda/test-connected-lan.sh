#!/bin/sh
# Run after signing in and connecting in OpenU60. Uses the daemon's normal
# account/configuration without reading or copying either credential source.
set -eu
test "$(id -u)" = 0
test -n "$(pidof pandacore)"
ip link show pandafan0 >/dev/null
namespace=openu60-panda-lan-test
test ! -d "/var/run/netns/$namespace"
work=/tmp/openu60-panda-lan-test
test ! -e "$work"
mkdir -m 700 "$work"
cleanup() {
    code=$?
    if test "$code" != 0; then printf 'Connected U60 LAN test failed (exit %s).\n' "$code"; fi
    ip netns delete "$namespace" 2>/dev/null || true
    ip link delete opanda-lan 2>/dev/null || true
    rm -rf "/etc/netns/$namespace" "$work"
}
trap cleanup EXIT INT TERM
ip netns add "$namespace"
ip link add opanda-lan type veth peer name opanda-client
ip link set opanda-lan master br-lan
ip link set opanda-lan up
ip link set opanda-client netns "$namespace"
ip netns exec "$namespace" ip link set lo up
ip netns exec "$namespace" ip link set opanda-client up
cat > "$work/dhcp.sh" <<'SH'
#!/bin/sh
if test "$1" = bound || test "$1" = renew; then
    ip addr replace "$ip/24" dev "$interface"
    ip route replace default via "${router%% *}" dev "$interface"
fi
SH
chmod 700 "$work/dhcp.sh"
ip netns exec "$namespace" udhcpc -f -q -n -t 3 -T 2 -i opanda-client -s "$work/dhcp.sh" > "$work/dhcp.log" 2>&1
mkdir -p "/etc/netns/$namespace"
printf 'nameserver 192.168.0.1\n' > "/etc/netns/$namespace/resolv.conf"
ip netns exec "$namespace" nslookup example.com 192.168.0.1 > "$work/dns.txt"
grep -q '198.18.' "$work/dns.txt"
code=$(ip netns exec "$namespace" curl --max-time 25 -s -o /dev/null -w '%{http_code}' https://example.com)
test "$code" = 200
printf 'Connected U60 LAN E2E passed: DHCP client on br-lan, DNS takeover, Fake-IP, real-line HTTPS 200.\n'
