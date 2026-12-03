#!/bin/bash
set -euo pipefail
. "$(dirname "$0")/../common.sh"
DEVICE_IP="${1:-$JOYEUSE_DEVICE_IP}"
SSH="sshpass -p $JOYEUSE_SSH_PASS ssh $JOYEUSE_SSH_OPTS -o ConnectTimeout=10 root@$DEVICE_IP"
REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BINARY="$REPO_ROOT/joyeuse/target/armv7-unknown-linux-musleabihf/release/joyeuse-firmware"
echo "=== Uploading joyeuse binary ($(wc -c < $BINARY) bytes) ==="
cat "$BINARY" | $SSH 'cat > /run/joyeuse_next'
echo "=== Staging as joyeuse_next ==="
$SSH 'rm -f /lsync/joyeuse/joyeuse_next; cp /run/joyeuse_next /lsync/joyeuse/joyeuse_next && sync && ls -la /lsync/joyeuse/joyeuse_next'
echo "=== Rebooting ==="
$SSH 'reboot' || true
echo "Done. Device will boot with new binary."
