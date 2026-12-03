#!/bin/bash
# scripts/build/build_soloist_root.sh - Build the userspace Spotify Soloist runs in.
#
# Soloist (Spotify's headless Connect client, linux/arm build) needs glibc 2.38
# and plays through PulseAudio; the speaker has glibc 2.23 and no PulseAudio.
# This builds a minimal Debian Trixie armhf tree with what it needs, which the
# firmware runs it in as a chroot at /usr/lib/joyeuse/soloist-root:
#
#   glibc, libatomic   Soloist's own NEEDED libraries
#   PulseAudio         a null sink Joyeuse reads from (parec), Soloist's output
#   curl               downloads Soloist from Spotify's CDN on the speaker
#   CA certificates    for both
#
# Soloist itself is never in the tree or the image: Spotify forbids
# redistributing it, so the speaker downloads it (see spotify/ in the firmware).
#
#   Usage:   build_soloist_root.sh <output dir>
#   Needs:   mmdebstrap and binutils (readelf), network access to deb.debian.org.
#            mmdebstrap runs as root, or unprivileged where user namespaces work.
#
# mmdebstrap's extract variant only unpacks packages, so no armhf code runs on
# the build host. It also skips package scripts and mmdebstrap's own hooks, so
# what those would make (the merged-/usr links, the CA bundle, users) is made
# here.
set -euo pipefail

OUT="${1:?usage: build_soloist_root.sh <output dir>}"
SUITE="${SOLOIST_ROOT_SUITE:-trixie}"
MIRROR="${SOLOIST_ROOT_MIRROR:-http://deb.debian.org/debian}"

for tool in mmdebstrap readelf; do
    command -v "$tool" >/dev/null 2>&1 || { echo "ERROR: $tool is required (apt install mmdebstrap binutils)" >&2; exit 1; }
done

rm -rf "$OUT"
# The downloaded packages stay until their names are recorded below.
mmdebstrap --quiet --variant=extract --arch=armhf \
    --include=libc6,libatomic1,ca-certificates,pulseaudio,pulseaudio-utils,curl \
    --skip=cleanup/apt/cache \
    "$SUITE" "$OUT" "$MIRROR"
cd "$OUT"
echo "  Extracted: $(du -sh . | cut -f1)"

# Which package versions went in: the source of each is in Debian's archive
# under that version (see LEGAL.md).
mkdir -p usr/share/joyeuse
ls var/cache/apt/archives | sed -n 's/\.deb$//p' | sort > usr/share/joyeuse/soloist-root.packages
rm -rf var/cache/apt
echo "  Packages: $(wc -l < usr/share/joyeuse/soloist-root.packages)"

# Trixie's pulseaudio hard-depends on libasound2-plugins, which pulls in
# libavcodec and its codec tree (about 120 MB) that nothing here loads. Keep
# only the shared libraries reachable through NEEDED from what runs: Soloist's
# needs (glibc, libatomic, and libpulse, which it dlopens), the PulseAudio
# daemon and the two modules Joyeuse loads, pacat (parec) and pactl, and curl.
L=usr/lib/arm-linux-gnueabihf
P=$(ls -d usr/lib/pulse-*)
queue="$L/libc.so.6 $L/libm.so.6 $L/libpthread.so.0 $L/libdl.so.2 $L/librt.so.1
    $L/ld-linux-armhf.so.3 $L/libatomic.so.1 $L/libpulse.so.0
    $L/libnss_files.so.2 $L/libnss_dns.so.2 $L/libresolv.so.2
    usr/bin/pulseaudio usr/bin/pacat usr/bin/pactl usr/bin/curl
    $P/modules/module-null-sink.so $P/modules/module-native-protocol-unix.so"
keep=$(mktemp)
while [ -n "$(echo $queue)" ]; do
    next=""
    for f in $queue; do
        grep -qxF "$f" "$keep" && continue
        real=$(realpath --relative-to=. "$f")
        printf '%s\n%s\n' "$f" "$real" >> "$keep"
        for n in $(readelf -d "$real" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do
            for d in $L $L/pulseaudio $P $P/modules; do
                if [ -e "$d/$n" ]; then next="$next $d/$n"; break; fi
            done
        done
    done
    queue=$next
done
find "$L" "$P" -name '*.so*' \( -type f -o -type l \) | while read -r f; do
    grep -qxF "$f" "$keep" || rm -f "$f"
done
rm -f "$keep"
# Each package's copyright file stays: it carries the license the binaries
# are distributed under. The rest of the documentation goes.
find usr/share/doc -type f ! -name copyright -delete
find usr/share/doc -type l -delete
rm -rf "$L"/gstreamer-1.0 "$L"/alsa-lib "$L"/gio "$L"/gdk-pixbuf-2.0 \
    usr/share/man usr/share/locale usr/share/info usr/share/icons \
    usr/share/lintian usr/share/fonts usr/share/mime usr/share/iso-codes \
    usr/share/xml usr/share/X11 usr/share/libthai usr/share/perl5 usr/share/alsa \
    usr/share/gcc usr/share/zsh usr/share/bash-completion usr/bin/openssl \
    etc/X11 etc/apt etc/rc?.d etc/init.d etc/systemd etc/pam.d

# Merged /usr: without /lib the ELF interpreter /lib/ld-linux-armhf.so.3 is
# missing and every binary fails with "No such file or directory".
for d in lib bin sbin; do [ -e "$d" ] || ln -s "usr/$d" "$d"; done

# Mount points the firmware fills at runtime: the kernel filesystems, tmpfs
# for PulseAudio's socket and for Soloist's cache, and /lsync/joyeuse/soloist
# (data dir and downloaded binary) on /var/lib/soloist.
mkdir -p proc dev sys tmp var/lib/soloist var/cache/soloist

# mmdebstrap copies the build host's resolv.conf in. The firmware bind-mounts
# the speaker's own over this empty file.
rm -f etc/resolv.conf
: > etc/resolv.conf
printf '127.0.0.1 localhost\n::1 localhost\n' > etc/hosts
cat usr/share/ca-certificates/mozilla/*.crt > etc/ssl/certs/ca-certificates.crt
printf 'root:x:0:0:root:/var/lib/soloist:/bin/false\n' > etc/passwd
printf 'root:x:0:\naudio:x:29:\n' > etc/group
printf 'passwd: files\ngroup: files\nhosts: files dns\n' > etc/nsswitch.conf

# PulseAudio's whole configuration: the socket Soloist, parec and pactl use,
# and one null sink in the mixer's own format (S32_LE, 48 kHz, stereo), so
# PulseAudio resamples Soloist's 44.1 kHz and parec hands Joyeuse what it plays.
cat > etc/pulse/joyeuse.pa <<'EOF'
load-module module-native-protocol-unix auth-anonymous=1 socket=/tmp/pulse/native
load-module module-null-sink sink_name=soloist format=s32le rate=48000 channels=2 sink_properties=device.description=Soloist
set-default-sink soloist
EOF

echo "  Soloist root: $(du -sh . | cut -f1)"
