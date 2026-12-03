#!/bin/bash
# remove_joyeuse_next.sh — Remove staged joyeuse_next from device if present
#
# joyeuse_next is the OTA staging slot — the supervisor runs it in preference
# to /lsync/joyeuse/joyeuse. Removing it forces the supervisor back to the
# regular binary (or /usr/bin/joyeuse as fallback).
#
# Usage (from WSL):
#   bash scripts/device/remove_joyeuse_next.sh [ip]

. "$(dirname "$0")/../common.sh"
IP="${1:-$JOYEUSE_DEVICE_IP}"
SSH_OPTS="$JOYEUSE_SSH_OPTS -o ConnectTimeout=5"

echo "=== Remove joyeuse_next ==="
echo "Target: $IP"
echo ""

CMD='
if [ -f /lsync/joyeuse/joyeuse_next ]; then
    SIZE=$(wc -c < /lsync/joyeuse/joyeuse_next)
    rm -f /lsync/joyeuse/joyeuse_next
    echo "REMOVED:${SIZE}"
else
    echo "NOT_FOUND"
fi
'

RESULT=$(sshpass -p $JOYEUSE_SSH_PASS ssh $SSH_OPTS root@"$IP" "$CMD" 2>&1)
RC=$?

if [ $RC -ne 0 ]; then
    echo "ERROR: SSH failed (rc=$RC)"
    echo "$RESULT"
    exit 1
fi

case "$RESULT" in
    NOT_FOUND)
        echo "joyeuse_next not present — nothing to do."
        ;;
    REMOVED:*)
        SIZE="${RESULT#REMOVED:}"
        echo "Removed joyeuse_next (${SIZE} bytes)."
        echo "Supervisor will now use /lsync/joyeuse/joyeuse or /usr/bin/joyeuse on next run."
        ;;
    *)
        echo "Unexpected response: $RESULT"
        exit 1
        ;;
esac
