# Cellular TTL

Packets that devices on the LAN send over cellular leave the router one hop lower than the
router's own (IPv4 TTL 63 or 127 instead of 64). Carriers can use this difference to detect
that a connection is shared. `scripts/install-cellular-ttl.sh` sets the IPv4 TTL and IPv6 hop
limit of every packet leaving through `rmnet_data+` to 64. Nothing changes for the router's
own traffic, which already uses 64.

This does not hide that the SIM is in a router: the IMEI identifies the device model. It also
does not change other traffic characteristics, such as the operating systems of the devices
on the LAN. The Wi-Fi uplink has its own TTL option (see [Wi-Fi uplink](wifi-uplink.md)).

## Install

```sh
adb push scripts/install-cellular-ttl.sh /tmp/ && adb shell sh /tmp/install-cellular-ttl.sh
```

The script adds a marked block to `/etc/firewall.user`, which the firewall runs on every
start and reload, and applies the rules immediately. The pre-install copy of
`/etc/firewall.user` is in `/data/openu60-ttl-backup/`.

## Open question

The SDX75 forwards established LAN connections in hardware (IPA). Whether the rules reach
packets that IPA forwards has not been checked on cellular. Capture traffic on the cellular
side to confirm the TTL.

## Undo

Delete the `# openu60-ttl` block from `/etc/firewall.user`, then:

```sh
iptables -t mangle -D POSTROUTING -o rmnet_data+ -j TTL --ttl-set 64
ip6tables -t mangle -D POSTROUTING -o rmnet_data+ -j HL --hl-set 64
```
