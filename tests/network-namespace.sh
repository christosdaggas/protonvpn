#!/usr/bin/env bash
# Linux integration tests. Each run has private NetworkManager, D-Bus, route
# tables and settings. Live tests pass the signed-in session through a pipe.
set -euo pipefail

if [[ ${1:-} != --inside ]]; then
    cd "$(dirname "$0")/.."
    case "${1:-guard}" in
        guard) test_name=private_namespace_kill_switch; export PVR_TEST_RESTART_NM=1 ;;
        auth) test_name=private_namespace_session ;;
        tunnel) test_name=private_namespace_full_tunnel ;;
        custom) test_name=private_namespace_full_tunnel; export PVR_TEST_CUSTOM=1 ;;
        split) test_name=private_namespace_split ;;
        gtk) test_name=private_namespace_connect_button ;;
        *) echo "Usage: bash tests/network-namespace.sh [guard|auth|tunnel|custom|split|gtk]" >&2; exit 2 ;;
    esac
    binary=$(cargo test --locked --offline --no-run --message-format=json |
        python3 -c 'import json,sys; print([m["executable"] for line in sys.stdin if (m:=json.loads(line)).get("executable")][-1])')
    export PVR_HOST_NET=$(readlink /proc/self/ns/net)
    export PVR_HOST_MNT=$(readlink /proc/self/ns/mnt)
    script=$(realpath ./tests/network-namespace.sh)
    if [[ $test_name == private_namespace_session ]]; then
        exec unshare --user --map-auto --map-root-user -nmpf --mount-proc bash "$script" --inside "$binary" "$test_name"
    elif [[ $test_name == private_namespace_kill_switch ]]; then
        exec unshare -rnmpf --mount-proc bash "$script" --inside "$binary" "$test_name"
    fi
    : "${PROTON_TEST_SERVER:?Set PROTON_TEST_SERVER to an available paid server}"
    config="${XDG_CONFIG_HOME:-$HOME/.config}"
    session() {
        if [[ -f $config/daggas/protonvpn/session.json ]]; then
            cat "$config/daggas/protonvpn/session.json"
        elif [[ -f $config/proton-vpn-rs/session.json ]]; then
            cat "$config/proton-vpn-rs/session.json"
        else
            secret-tool lookup application com.chrisdaggas.protonvpn purpose account-session ||
                secret-tool lookup application com.protonvpn.rust purpose account-session
        fi
    }
    runner=(pasta)
    if [[ ${PROTON_TEST_PROTOCOL:-} =~ ^(tcp|udp)$ ]]; then
        # NM-openvpn resets supplementary groups even when the profile owner
        # is root. The default single-ID pasta namespace disallows setgroups.
        runner=(unshare --user --map-auto --map-root-user pasta --netns-only --runas 0)
    fi
    session | "${runner[@]}" --config-net -I pvr-tap -4 -t none -u none -T none -U none -- \
        unshare -mpf --mount-proc bash "$script" --inside "$binary" "$test_name"
    exit
fi

[[ ${PVR_HOST_NET:?} != "$(readlink /proc/self/ns/net)" && ${PVR_HOST_MNT:?} != "$(readlink /proc/self/ns/mnt)" ]]
mount --make-rprivate /
mount -t sysfs -o ro sysfs /sys
for path in /run /etc/NetworkManager /var/lib/NetworkManager; do mount -t tmpfs tmpfs "$path"; done
umask 077
export HOME=/run/home XDG_RUNTIME_DIR=/run/runtime XDG_CONFIG_HOME=/run/config
export XDG_DATA_HOME=/run/data XDG_CACHE_HOME=/run/cache
mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME/daggas/protonvpn" /etc/NetworkManager/system-connections
cat > /etc/NetworkManager/NetworkManager.conf <<'EOF'
[main]
plugins=keyfile
dns=none
rc-manager=unmanaged
auth-polkit=false
[connectivity]
enabled=false
[keyfile]
unmanaged-devices=interface-name:uplink
[device-private]
match-device=interface-name:pvr-tap
managed=1
EOF
if [[ $3 == private_namespace_kill_switch ]]; then
    ip link set lo up
    ip link add uplink type dummy
    ip link set uplink up
    ip addr add 10.77.0.2/24 dev uplink
    ip route add default via 10.77.0.1
    ip -6 addr add fd77::2/64 dev uplink nodad
    ip -6 route add default via fd77::1
elif [[ $3 == private_namespace_session ]]; then
    ip link set lo up
else
    cat > "$XDG_CONFIG_HOME/daggas/protonvpn/session.json"
fi
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/pvr-test-bus
export DBUS_SESSION_BUS_ADDRESS=$DBUS_SYSTEM_BUS_ADDRESS
bus=$(dbus-daemon --session --fork --address="$DBUS_SYSTEM_BUS_ADDRESS" --print-pid)
mkdir -p /run/dbus
ln -s /run/pvr-test-bus /run/dbus/system_bus_socket
if [[ $3 == private_namespace_session ]]; then
    printf 'fixture' | gnome-keyring-daemon --unlock --components=secrets >/dev/null
    gnome-keyring-daemon --start --components=secrets >/dev/null
    gdbus wait --session --timeout 5 org.freedesktop.secrets
    python3 tests/session-api.py >/run/session-api.log 2>&1 &
    for _ in {1..50}; do
        curl --silent --noproxy '*' http://127.0.0.1:18443/ready >/dev/null && break
        sleep .1
    done
    exec "$2" --ignored "$3" --nocapture
fi
if [[ -n ${PVR_PROTUN_BINARY:-} ]]; then
    [[ -x $PVR_PROTUN_BINARY ]]
    mount -t tmpfs tmpfs /usr/lib/NetworkManager/VPN
    cat > /usr/lib/NetworkManager/VPN/nm-protun.name <<EOF
[VPN Connection]
name=protun
service=org.freedesktop.NetworkManager.protun
program=$PVR_PROTUN_BINARY
supports-multiple-connections=false
supports-safe-private-file-access=true
EOF
elif [[ ${PROTON_TEST_PROTOCOL:-} =~ ^(tcp|udp)$ ]]; then
    cp /usr/lib/NetworkManager/VPN/nm-openvpn-service.name /run/openvpn.name
    mount -t tmpfs tmpfs /usr/lib/NetworkManager/VPN
    cp /run/openvpn.name /usr/lib/NetworkManager/VPN/nm-openvpn-service.name
    # The plugin's usual nm-openvpn UID is not mapped in this user namespace.
    export NM_OPENVPN_USER=root NM_OPENVPN_GROUP=root NM_OPENVPN_CHROOT=
    # Kernel OpenVPN DCO requires privileges in the initial user namespace.
    # Exercise the userspace data channel without changing the host's binary.
    if [[ $(/usr/sbin/openvpn --help) == *--disable-dco* ]]; then
        cp /usr/sbin/openvpn /run/openvpn-bin
        cat > /run/openvpn-userspace <<'EOF'
#!/bin/sh
exec /run/openvpn-bin "$@" --disable-dco
EOF
        chmod 755 /run/openvpn-userspace
        mount --bind /run/openvpn-userspace /usr/sbin/openvpn
    fi
fi
/usr/sbin/NetworkManager --no-daemon >/run/nm.log 2>&1 &
nm=$!
trap 'kill "$nm" "$bus" ${display:+"$display"} 2>/dev/null || true' EXIT
gdbus wait --system --timeout 8 org.freedesktop.NetworkManager
if [[ -n ${PVR_PROTUN_BINARY:-} || ${PROTON_TEST_PROTOCOL:-} =~ ^(tcp|udp)$ ]]; then
    uplink=$(ip -4 route show default | awk 'NR==1 {print $5}')
    # pasta supplies a TAP device. Register its existing uplink parameters
    # with NM so a VPN plugin has an active parent connection, as on a desktop.
    address=$(ip -4 -o addr show dev "$uplink" | awk 'NR==1 {print $4}')
    gateway=$(ip -4 route show default dev "$uplink" | awk 'NR==1 {print $3}')
    nmcli con add type tun mode tap ifname "$uplink" con-name private-uplink \
        ipv4.method manual ipv4.addresses "$address" ipv4.gateway "$gateway" ipv6.method disabled >/dev/null
    nmcli dev set "$uplink" managed yes
    nmcli --wait 10 con up private-uplink >/dev/null
fi
if [[ $3 == private_namespace_connect_button ]]; then
    export GDK_BACKEND=broadway BROADWAY_DISPLAY=:17 GTK_A11Y=none
    gtk4-broadwayd :17 >/run/display.log 2>&1 &
    display=$!
fi
if ! "$2" --ignored "$3" --nocapture; then
    nmcli -t -f NAME,TYPE con show --active
    ip route get 1.1.1.1 || true
    ip -6 route get 2606:4700:4700::1111 || true
    grep -Ei 'failed|error|warn' /run/nm.log | grep -viE 'zbus|secret|password|token|key material' | tail -12
    exit 1
fi
if [[ $3 == private_namespace_connect_button ]]; then
    PVR_TEST_REOPEN=1 "$2" --ignored "$3" --nocapture
fi
if [[ $3 == private_namespace_kill_switch ]]; then
    kill "$nm"
    wait "$nm"
    ip link del pvr-permanent 2>/dev/null || true
    /usr/sbin/NetworkManager --no-daemon >/run/nm-restart.log 2>&1 &
    nm=$!
    gdbus wait --system --timeout 8 org.freedesktop.NetworkManager
    nmcli --wait 10 general status >/dev/null
    for _ in {1..50}; do
        nmcli -g GENERAL.STATE device show pvr-permanent 2>/dev/null | grep -q '^100 ' && break
        sleep .1
    done
    nmcli -g GENERAL.STATE device show pvr-permanent | grep -q '^100 '
    if ip route get 203.0.113.1 2>/dev/null || ip -6 route get 2001:db8::1 2>/dev/null; then exit 1; fi
    nmcli connection delete 'Proton VPN Rust kill switch' >/dev/null
    ip route get 203.0.113.1 | grep -q 'dev uplink'
    echo 'Advanced kill switch restored after NetworkManager restart; uplink restored on disable.'
fi
