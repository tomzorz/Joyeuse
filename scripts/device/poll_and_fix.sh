#!/bin/bash
# Poll for device AP, kill Joyeuse instantly, grab diagnostics
# Override with JOYEUSE_DEVICE_IP if you renamed the device or mDNS doesn't work
. "$(dirname "$0")/../common.sh"
IP="$JOYEUSE_DEVICE_IP"
SSH_OPTS="$JOYEUSE_SSH_OPTS -o ConnectTimeout=2"

echo "Polling $IP port 22 every 0.2s..."
for i in $(seq 1 1200); do
  if timeout 0.5 bash -c "echo >/dev/tcp/$IP/22" 2>/dev/null; then
    echo "PORT 22 OPEN (attempt $i at $(date)) — killing Joyeuse"
    sshpass -p $JOYEUSE_SSH_PASS ssh $SSH_OPTS root@$IP 'killall joyeuse 2>/dev/null; touch /lsync/joyeuse/disabled; echo KILLED' 2>&1
    if [ $? -eq 0 ]; then
      echo "SUCCESS — Joyeuse killed and disabled"
      break
    fi
    echo "SSH failed, retrying..."
  fi
  sleep 0.2
done

echo "Waiting 3s for AP to stabilize..."
sleep 3

echo "=== PROCESSES ==="
sshpass -p $JOYEUSE_SSH_PASS ssh $SSH_OPTS root@$IP 'ps | grep -E "joyeuse|hostapd|dnsmasq|python"' 2>&1

echo "=== JOYEUSE LOG (last 50 lines) ==="
sshpass -p $JOYEUSE_SSH_PASS ssh $SSH_OPTS root@$IP 'tail -50 /lsync/joyeuse/joyeuse.log 2>/dev/null' 2>&1

echo "=== CONFIG ==="
sshpass -p $JOYEUSE_SSH_PASS ssh $SSH_OPTS root@$IP 'cat /lsync/joyeuse/config.toml 2>/dev/null' 2>&1

echo "=== DONE ==="
