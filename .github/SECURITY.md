# Security

## Default Credentials

The following default credentials are **intentional** and documented:

- **SSH**: root / `ridiculous`
- **WiFi AP**: `Invoke-XXXX` / `ridiculous` (SSID is unique per device, derived from MAC)

The password is the same for all devices running Encore. The SSID varies per device. The device is designed for
use on trusted local networks. If you expose your Invoke to the internet,
change the root password via SSH (`passwd`).

SSH also accepts keys listed in `/lsync/encore/ssh/authorized_keys` (root's `~/.ssh` points there). They survive firmware updates, and a factory reset removes them.

Each speaker makes its own SSH host keys (ECDSA and RSA) on first boot and keeps them in `/lsync/encore/dropbear`, so no host key is shared between devices. The stock firmware's `/etc/rsa_host_key`, whose private half is in every image, is used only if a speaker cannot write its own.

## TLS Certificates

Each speaker makes its own HTTPS certificate at first boot, so no certificate or key is shared between devices. A spare certificate and key are created on your machine when you build the firmware (`build/tls/`, see the [build guide](../docs/build-guide.md#tls-fallback-pair)). The speaker uses them only if it cannot make its own. They are never committed or published. Browsers do not trust either one until you install the speaker's CA from `/ca.crt`.

## Reporting Vulnerabilities

If you find a security issue beyond the intentional defaults above, please
**do not open a public issue**. Instead, use GitHub's private vulnerability
reporting:

1. Go to the Security tab on this repository
2. Click "Report a vulnerability"
3. Describe the issue

You'll get a response within a few days.
