#!/bin/bash
set -euo pipefail
. "$(dirname "$0")/../common.sh"
DEVICE_IP="${1:-$JOYEUSE_DEVICE_IP}"
SSH="sshpass -p $JOYEUSE_SSH_PASS ssh $JOYEUSE_SSH_OPTS -o ConnectTimeout=10 root@$DEVICE_IP"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

echo "=== Uploading dsp_init_stock.py ==="
$SSH 'mkdir -p /lsync/scripts'
sed 's/\r$//' "$SCRIPT_DIR/dsp_init_stock.py" | $SSH 'cat > /lsync/scripts/dsp_init_stock.py'
$SSH 'chmod +x /lsync/scripts/dsp_init_stock.py && ls -la /lsync/scripts/dsp_init_stock.py'

echo "=== Disabling Joyeuse ==="
$SSH 'touch /lsync/joyeuse/disabled && sync'

echo "=== Rebooting ==="
$SSH 'reboot' || true
echo "Device rebooting... wait ~30s for it to come back."
