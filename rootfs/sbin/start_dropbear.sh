#!/bin/sh

# Start Dropbear with this speaker's own host keys.
#
# The stock init.rc starts Dropbear with /etc/rsa_host_key, a single RSA key in
# the rootfs of every Invoke, so every speaker had the same SSH identity and
# its private half ships in every firmware image: anyone could impersonate any
# speaker. build_firmware.sh points init.rc's sshd service here instead.
#
# The keys are made on first boot and kept on /lsync, so they survive rootfs
# flashes, and a factory reset leaves them alone (like the HTTPS certificate).
# init.rc starts sshd in "on boot", after mount_partition.sh has mounted /lsync
# in "on fs".

KEYS=/lsync/joyeuse/dropbear
mkdir -p "$KEYS" && chmod 700 "$KEYS"

ARGS=""
for spec in "ecdsa 256" "rsa 2048"; do
    set -- $spec
    key="$KEYS/dropbear_$1_host_key"
    if [ ! -s "$key" ]; then
        # First boot has little entropy and the SoC exposes no hardware RNG.
        # Mix in what is unique to this speaker (its factory device key, which
        # never leaves it) and what varies between boots, so no two speakers
        # can draw the same key. Writing to urandom mixes without crediting.
        cat /factory_setting/lsc-device.key /proc/interrupts /proc/stat /proc/uptime \
            > /dev/urandom 2>/dev/null
        rm -f "$key.tmp"
        /usr/sbin/dropbearkey -t "$1" -s "$2" -f "$key.tmp" >/dev/null 2>&1 && mv "$key.tmp" "$key"
    fi
    [ -s "$key" ] && ARGS="$ARGS -r $key"
done

# No key of our own (no writable /lsync): fall back to the stock key rather
# than leave the speaker without SSH, which is its recovery path.
[ -n "$ARGS" ] || ARGS="-r /etc/rsa_host_key"

# The stock service's options: foreground for init, log to stderr (logwrapper),
# blank passwords allowed.
exec /usr/sbin/dropbear $ARGS -F -E -B
