# shellcheck shell=bash
# scripts/common.sh — shared configuration for host-side device helpers.
#
# Source this from any script that talks to the speaker over SSH:
#
#     SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
#     . "$SCRIPT_DIR/../common.sh"    # from scripts/device/*.sh
#     . "$SCRIPT_DIR/../common.sh"    # from scripts/kexec/*.sh
#
# After sourcing you have:
#
#     $JOYEUSE_DEVICE_IP   — target speaker (default 192.168.43.1, the AP)
#     $JOYEUSE_SSH_PASS    — dropbear password (default ridiculous)
#     $JOYEUSE_SSH_OPTS    — ssh options for the legacy ssh-rsa algorithms
#     $JOYEUSE_SSH         — prebuilt `sshpass ... ssh root@$JOYEUSE_DEVICE_IP`
#     $JOYEUSE_SCP         — prebuilt `sshpass ... scp` (caller appends paths)
#
# To override the device IP per machine, drop a .joyeuse-env file at the
# repo root (gitignored, see .joyeuse-env.example) or export
# JOYEUSE_DEVICE_IP in your shell before running a script. Most scripts
# also accept a positional IP as `$1` for one-off overrides.

# Load optional user-local overrides from the repo root.
_joyeuse_repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ -f "$_joyeuse_repo_root/.joyeuse-env" ]; then
    # shellcheck disable=SC1091
    . "$_joyeuse_repo_root/.joyeuse-env"
fi
unset _joyeuse_repo_root

# Defaults. The AP IP is what every speaker serves on first boot before
# it's joined your WiFi. After it's on your LAN, override via .joyeuse-env
# (e.g. JOYEUSE_DEVICE_IP=joyeuse.local or your DHCP-assigned address).
: "${JOYEUSE_DEVICE_IP:=192.168.43.1}"
: "${JOYEUSE_SSH_PASS:=ridiculous}"

JOYEUSE_SSH_OPTS="-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedKeyTypes=+ssh-rsa -o StrictHostKeyChecking=no"
JOYEUSE_SSH="sshpass -p $JOYEUSE_SSH_PASS ssh $JOYEUSE_SSH_OPTS root@$JOYEUSE_DEVICE_IP"
JOYEUSE_SCP="sshpass -p $JOYEUSE_SSH_PASS scp $JOYEUSE_SSH_OPTS"

export JOYEUSE_DEVICE_IP JOYEUSE_SSH_PASS JOYEUSE_SSH_OPTS JOYEUSE_SSH JOYEUSE_SCP
