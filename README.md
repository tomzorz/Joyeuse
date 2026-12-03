# Joyeuse

Community firmware for the Harman Kardon Invoke smart speaker, based on [Encore](https://github.com/ScottNorton/Encore).

The Invoke was a Cortana speaker. Microsoft retired Cortana in 2021 and a final update left it a basic Bluetooth speaker, but the hardware is still good: three drivers, seven microphones behind a SHARC DSP, and a dual-core ARM SoC. Encore, by Scott Norton, replaced the stock software with one open-source Rust binary and documented the hardware along the way. Joyeuse is a hard fork of Encore that changes whatever it takes to make more of the speaker work in daily use.

> By flashing this firmware you accept the risks and terms described in [LEGAL.md](LEGAL.md), which also covers trademarks, reverse engineering disclosures, and your rights as a device owner.

## Spotify through Soloist

Spotify Connect runs on [Spotify Soloist](https://developer.spotify.com/documentation/soloist), Spotify's own headless Connect client. Encore used librespot, which Spotify no longer plays for accounts created after a cutoff in 2024/2025. Soloist needs an API key, which a Spotify Premium account creates at developer.spotify.com/dashboard/soloist: paste it into the dashboard's Spotify settings, then pick the speaker in the Spotify app once. After that anyone on the network can play to it, Free accounts included.

Spotify does not allow Soloist to be redistributed, so the firmware leaves it out and the speaker downloads it from Spotify. A Soloist build stops working 90 days after it was made, so the speaker checks for a new one every day and installs it when nothing is playing. Soloist runs in a small Debian userspace (glibc, PulseAudio, curl) that the firmware build adds, because the stock system is too old for it.

## Other changes

- Wake words are detected on the speaker with openWakeWord models, fast enough for the Invoke's Cortex-A7, so the microphones stream to Home Assistant only for the turn after a wake word. Each word can start its own Assist pipeline, and the speaker can record what its detector hears, for training models on its own microphones. See [docs/wakeword.md](docs/wakeword.md).
- The volume ring, the dashboard and the Spotify app's slider stay in step without fighting each other.
- Tapping the top toggles play and pause and flashes the center LED; the center stays red while the microphones are muted.
- Writes to the DSP follow its flow-control handshake, so polling the DSP for events no longer takes the speaker down.
- Root's SSH keys live on the data partition and survive flashes, and every speaker makes SSH host keys of its own instead of sharing the stock one.
- No desktop or mobile app and no artwork: the speaker serves the dashboard to any browser, and the name is plain text.

## Plans

Joyeuse will keep moving away from Encore. Next:

- Rework the web app's architecture.
- Make the firmware more modular.
- Make the web interface leaner.

## Status

A hobby project running on two speakers. Spotify, the volume ring, the buttons and LEDs, and on-speaker wake words work on them. Bluetooth, multi-speaker groups, Home Assistant over MQTT, the Wyoming voice satellite and WireGuard come from Encore and have not been re-tested in Joyeuse; Encore itself called groups and WireGuard lightly tested, Home Assistant a proof of concept, and the Wyoming satellite not yet validated end to end.

## Getting started

You need an Invoke, a Linux or WSL2 machine, a USB-A to Mini-B cable for the first flash, and [Rust](https://rustup.rs/) with `cargo-zigbuild` and `wasm-pack`.

```bash
make download   # the stock firmware image the build starts from (~69 MB)
make joyeuse    # dashboard and ARM binary
make firmware   # full flashable image (Linux/WSL)
```

The first flash goes through USB boot mode with files from Harman's final OTA package, which this repository does not distribute; [docs/flashing.md](docs/flashing.md) says where to get them. Later updates go over the air from the dashboard. To go back to stock, flash Harman's `83_IMAGE` the same way: Joyeuse never touches the kernel or the bootloader.

On first boot, join the `Invoke-XXXX` WiFi network (password `ridiculous`), enter your WiFi details on the setup page that opens, and find the speaker at `http://joyeuse.local`. Root SSH has the same password on every speaker, so change it, or add your key to `/lsync/joyeuse/ssh/authorized_keys` (RSA or ECDSA; the speaker's Dropbear has no Ed25519).

Coming from Encore: flash a full Joyeuse image. On first boot it moves the speaker's data from `/lsync/encore` to `/lsync/joyeuse` and leaves a link in its place, so settings, keys and the Spotify login carry over. Home Assistant sees the speaker's entities as new ones, and Joyeuse speakers do not group with Encore speakers.

## Documentation

[docs/](docs/) holds the build guide, flashing and recovery, the configuration reference, wake words, Home Assistant, troubleshooting, and Encore's hardware research: the SoC, the MCU and DSP protocols, and the boot chain.

## Credits

Joyeuse is Encore with changes on top. Scott Norton's [Encore](https://github.com/ScottNorton/Encore) did the hard part: the reverse engineering, the Rust firmware and its recovery design, the dashboard, and the documentation, which together are most of this repository. Encore in turn built on [coggy9](https://github.com/coggy9)'s [HKHacking](https://github.com/coggy9/HKHacking) research and on Harman publishing the GPL kernel source. Wake word detection runs [openWakeWord](https://github.com/dscripka/openWakeWord)'s models through [tract](https://github.com/sonos/tract); the rest builds on [Tokio](https://tokio.rs/), [Axum](https://github.com/tokio-rs/axum), [boringtun](https://github.com/cloudflare/boringtun), [wasm-pack](https://rustwasm.github.io/wasm-pack/) and [Zig](https://ziglang.org/).

## Legal

This is an independent community project. It is not affiliated with, endorsed by, or associated with Harman International, Samsung, or Microsoft, and Encore's author has not endorsed it. No proprietary firmware is distributed in this repository; the build process requires the user's own copy of the stock firmware image. See [LEGAL.md](LEGAL.md) for trademark notices, reverse engineering disclosures, and third-party attribution.

## License

Copyright (C) 2026 Scott Norton and contributors. Joyeuse is a modified version of Encore, changed by its contributors since November 2026.

Joyeuse's code is free software: you can redistribute it and modify it under the terms of the [GNU General Public License](LICENSE) as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. It is distributed in the hope that it will be useful, but without any warranty. The documentation in `docs/` is licensed under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/).

The stock firmware itself (the kernel image, the bootloader, and the vendor's userland) is not in this repository. A few pieces from other projects are, each under its own license: the Bluetooth codecs, the dashboard font, the USB gadget kernel modules, and some Marvell WLAN configuration files. [LEGAL.md](LEGAL.md) lists them and says where their source is.
