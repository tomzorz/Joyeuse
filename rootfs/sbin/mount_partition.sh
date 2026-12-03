#!/bin/sh

# Joyeuse boot with instant fallback.
#
# Joyeuse (single Rust binary) replaces all stock services. The supervisor
# manages a fallback chain:
#
#   1. Promote joyeuse_next → joyeuse (if staged OTA exists)
#   2. Clean stale OTA if rootfs binary is newer (rootfs flash = new intended version)
#   3. Run primary binary (/lsync/joyeuse/joyeuse or /usr/bin/joyeuse)
#   4. If primary crashes fast (< 5 min): quarantine it, try fallback (/usr/bin/joyeuse)
#   5. If fallback also crashes fast: safe mode (SSH recovery)
#
# The rootfs-baked /usr/bin/joyeuse is the ultimate safety net — it can only
# be changed by a full firmware flash, so it's always the last known-good.
#
# Safety mechanisms:
#   - Manual disable: touch /lsync/joyeuse/disabled
#   - OTA binary: upload to /lsync/joyeuse/joyeuse_next, promoted at next boot

# ── 1. Immediate amp mute (prevent boot pop) ──
/usr/bin/i2c_mute 2>/dev/null && echo "mount_partition: amp muted" || echo "mount_partition: mute failed"

# ── 2. Mount filesystems ──
mount -t yaffs2 /dev/block/mtdblock4 /factory_setting
mount -t yaffs2 /dev/block/mtdblock11 /lsync

# ── 2a. One-time migration of the data folder to /lsync/joyeuse ──
# Joyeuse is a fork of Encore, which kept its data in /lsync/encore (and, under
# its first name, in /lsync/halo). Move whichever is there, then leave
# /lsync/encore as a link to the new folder, so an Encore rootfs flashed back
# onto the speaker still finds its config, keys and Spotify login. A Joyeuse
# binary running on an Encore rootfs makes the same move itself (main.rs,
# migrate_data_dir), so the folder may already be moved and linked.
for old in encore halo; do
    if [ -d /lsync/$old ] && [ ! -L /lsync/$old ] && [ ! -e /lsync/joyeuse ]; then
        mv /lsync/$old /lsync/joyeuse
        logger -t init "Migrated /lsync/$old to /lsync/joyeuse"
    fi
done
mkdir -p /lsync/joyeuse
[ -e /lsync/encore ] || [ -L /lsync/encore ] || ln -s joyeuse /lsync/encore
# Binaries under Encore's names are older than this rootfs's own: drop them, so
# the supervisor runs /usr/bin/joyeuse. The log keeps its history under the new
# name.
rm -f /lsync/joyeuse/encore /lsync/joyeuse/encore_next /lsync/joyeuse/encore.bad
for log in log log.prev; do
    [ -f /lsync/joyeuse/encore.$log ] && [ ! -e /lsync/joyeuse/joyeuse.$log ] && mv /lsync/joyeuse/encore.$log /lsync/joyeuse/joyeuse.$log
done

# ── 2b. Self-heal /lsync if wiped ──
# /config → /lsync/misc/config, /data → /lsync/data1 (symlinks in stock rootfs).
# If these are missing, WiFi/AP won't start. Restore from factory defaults baked
# into the read-only rootfs at /usr/share/factory/.
if [ ! -d /lsync/misc/config ]; then
    echo "mount_partition: /lsync/misc/config missing — restoring factory defaults"
    mkdir -p /lsync/misc/config
    if [ -d /usr/share/factory/misc_config ]; then
        cp /usr/share/factory/misc_config/* /lsync/misc/config/
    fi
fi
if [ ! -d /lsync/data1 ]; then
    echo "mount_partition: /lsync/data1 missing — restoring factory defaults"
    mkdir -p /lsync/data1/wifi /lsync/data1/misc/bluedroid /lsync/data1/logs
    if [ -d /usr/share/factory/data1 ]; then
        cp /usr/share/factory/data1/* /lsync/data1/
    fi
fi
# Ensure directories exist even if /lsync wasn't fully wiped
mkdir -p /lsync/data1/wifi /lsync/joyeuse

# Root's SSH keys: /.ssh links to /lsync/joyeuse/ssh, so keys added to
# authorized_keys there survive rootfs flashes. Dropbear ignores the file unless
# the directory and the file are writable by their owner only.
mkdir -p /lsync/joyeuse/ssh
chmod 700 /lsync/joyeuse/ssh
[ -f /lsync/joyeuse/ssh/authorized_keys ] && chmod 600 /lsync/joyeuse/ssh/authorized_keys

# ── 3. Infrastructure services ──
# Load the WiFi driver (creates wlan0/p2p0). Joyeuse is the sole AP owner while
# running and brings the AP up itself, so we do NOT launch start_ap.sh here —
# that previously raced Joyeuse for the single radio. start_ap.sh remains only as
# the supervisor's crash/safe-mode fallback (joyeuse_supervisor.sh), where Joyeuse
# is not running and cannot race.
cd /sbin/ && ./wpa_supplicant_setup.sh & cd /
/sbin/auto_wifi_firewall.sh &
# USB RNDIS gadget: SSH/terminal/web over the USB cable, independent of WiFi.
# Backgrounded and fully non-fatal — never blocks boot or WiFi recovery.
# Run via `sh` so it works even if the +x bit didn't survive the overlay copy.
[ -f /sbin/usb_gadget.sh ] && sh /sbin/usb_gadget.sh &
mkdir -p /data/spotify /lsync/joyeuse

# Create TUN device node for VPN (kernel has CONFIG_TUN=y)
mkdir -p /dev/net
[ -e /dev/net/tun ] || mknod /dev/net/tun c 10 200

# ── 4. Determine Joyeuse binaries ──
# Priority: /lsync/joyeuse/joyeuse (OTA) > /usr/bin/joyeuse (rootfs-baked)
# Fallback is always the rootfs binary — last known-good release.

# 4a. Promote staged OTA immediately (supervisor can't — it blocks on the running daemon)
PROMOTED=0
if [ -f /lsync/joyeuse/joyeuse_next ]; then
    chmod +x /lsync/joyeuse/joyeuse_next
    mv /lsync/joyeuse/joyeuse_next /lsync/joyeuse/joyeuse
    PROMOTED=1
    echo "mount_partition: promoted joyeuse_next → joyeuse"
fi

# 4b. Clean stale OTA binary after rootfs flash.
# A new rootfs means /usr/bin/joyeuse is the intended version. Old OTA binaries
# on /lsync survive the flash and would shadow it. Remove them if rootfs is newer.
#
# CRITICAL: skip this when we just promoted a fresh OTA above. The device has no
# RTC and no internet until WiFi connects, so its clock can sit at 1970 — which
# makes a freshly-staged binary look OLDER than the 2026 rootfs build by mtime,
# and this check would delete the very update the user just flashed before it
# ever runs. The PROMOTED guard makes the mtime heuristic apply only to a binary
# left over from a previous boot, never to this boot's promotion. A bad promoted
# binary is still caught safely by the supervisor's fast-crash quarantine.
if [ "$PROMOTED" = "0" ] && [ -x /usr/bin/joyeuse ] && [ -f /lsync/joyeuse/joyeuse ] && [ /usr/bin/joyeuse -nt /lsync/joyeuse/joyeuse ]; then
    rm -f /lsync/joyeuse/joyeuse
    echo "mount_partition: removed stale OTA binary (rootfs is newer)"
fi

# 4c. Select primary and fallback
PRIMARY=""
FALLBACK=""

if [ -x /lsync/joyeuse/joyeuse ]; then
    PRIMARY=/lsync/joyeuse/joyeuse
    [ -x /usr/bin/joyeuse ] && FALLBACK=/usr/bin/joyeuse
elif [ -x /usr/bin/joyeuse ]; then
    PRIMARY=/usr/bin/joyeuse
fi

# ── 5. Manual disable check ──
if [ -f /lsync/joyeuse/disabled ]; then
    echo "mount_partition: Joyeuse disabled by /lsync/joyeuse/disabled"
    PRIMARY=""
fi

# ── 6. Start Joyeuse via supervisor, or enter recovery mode ──
if [ -n "$PRIMARY" ]; then
    echo "mount_partition: starting supervisor (primary=$PRIMARY fallback=${FALLBACK:-none})"
    /sbin/joyeuse_supervisor.sh "$PRIMARY" "$FALLBACK" >>/tmp/supervisor.log 2>&1 &
    echo "mount_partition: supervisor started (PID $!)"
else
    echo "mount_partition: no Joyeuse binary — device alive for SSH recovery"
    echo "mount_partition: upload binary to /lsync/joyeuse/joyeuse and reboot"
fi
