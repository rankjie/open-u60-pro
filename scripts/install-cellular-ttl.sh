#!/bin/sh
# Sets the IPv4 TTL and IPv6 hop limit of everything leaving over cellular to 64, the router's
# own value, so forwarded LAN traffic no longer arrives one hop lower. Run on the router as root;
# safe to run again. See docs/cellular-ttl.md.
set -eu

BEGIN='# openu60-ttl begin'
END='# openu60-ttl end'
FILE=/etc/firewall.user
BACKUP=/data/openu60-ttl-backup

grep -q '^TTL$' /proc/net/ip_tables_targets || { echo "MISSING: iptables TTL target" >&2; exit 1; }
grep -q '^HL$' /proc/net/ip6_tables_targets || { echo "MISSING: ip6tables HL target" >&2; exit 1; }

if [ ! -e "$BACKUP/firewall.user" ]; then
  mkdir -p -m 700 "$BACKUP"
  cp -p "$FILE" "$BACKUP/firewall.user"
fi

# Replaces this script's block in a file, leaving everything else untouched.
put_block() {
  file=$1 body=$2
  staged=$(mktemp "$file.openu60.XXXXXX")
  awk -v b="$BEGIN" -v e="$END" '$0 == b {skip=1} !skip {print} $0 == e {skip=0}' "$file" > "$staged"
  printf '%s\n%s%s\n' "$BEGIN" "$body" "$END" >> "$staged"
  chmod "$(stat -c '%a' "$file")" "$staged"
  mv "$staged" "$file"
}

# rmnet_data+ covers every cellular data interface; the Wi-Fi uplink has its own TTL option.
rules='iptables -t mangle -C POSTROUTING -o rmnet_data+ -j TTL --ttl-set 64 2>/dev/null || iptables -t mangle -I POSTROUTING 1 -o rmnet_data+ -j TTL --ttl-set 64
ip6tables -t mangle -C POSTROUTING -o rmnet_data+ -j HL --hl-set 64 2>/dev/null || ip6tables -t mangle -I POSTROUTING 1 -o rmnet_data+ -j HL --hl-set 64
'
put_block "$FILE" "$rules"
sh -c "$rules"
sync
echo CELLULAR_TTL_INSTALLED
