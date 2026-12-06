# lsc-ledstrip

Ambilight for a Raspberry Pi with the LSC Smart Connect "Battletron Monitor LED Strip" (110 cm) from Action.
A Rust daemon reads the edges of the screen and sends them as 16 colours to the strip over the local
Tuya "Razer Chroma" UDP protocol. No Windows, no app and no cloud while it runs.

Write-up: https://blog.hagebols.com/ (post about this strip). Protocol notes and measurements: [`RESEARCH.md`](RESEARCH.md).

The protocol was worked out by fu-raz in [signalrgb-tuya-razer](https://github.com/fu-raz/signalrgb-tuya-razer)
and [nodejs-tuya-razer](https://github.com/fu-raz/nodejs-tuya-razer); see also
[tinytuya #464](https://github.com/jasonacox/tinytuya/issues/464). `reference/razer.py` is a small Python port.

## Requirements

- Raspberry Pi with a 64-bit OS and a Wayland compositor that supports wlr-screencopy (labwc or wayfire,
  the default on Raspberry Pi OS Bookworm and Trixie). X11 is not supported.
- The strip on your network with a fixed IP, and its Tuya local key (below).
- UDP 40001 from the Pi to the strip.

## Getting the local key

The strip has to be paired once in the Smart Life app. Then:

```sh
pip install tuya-device-sharing-sdk qrcode pillow
python tools/fetch_local_key.py login <SMART_LIFE_USER_CODE>   # scan qr.png in the app
python tools/fetch_local_key.py keys --show
```

Re-pairing the strip, or changing its Wi-Fi in the app, gives it a new device ID and a new key.

## Stock firmware needs the cloud once per boot

The strip only answers the UDP handshake after it reached the Tuya cloud once since it powered on. After
that it works offline. If you block its internet, open it for a few minutes after each cold start. Details
in `RESEARCH.md`. Replacing the firmware (OpenBeken on the BK7231N) would remove this; not done yet.

## Architecture

1. The daemon runs as a system service under user `kids` and reads the screen from the labwc/Wayland session (uid 1001).
2. Edge colours of the frame are averaged into at most 16 segments (layout in `/etc/ambilight.toml`).
   Capture: wlr-screencopy with damage (nothing is copied while the screen is still), into a dma-buf from
   `/dev/dma_heap/linux,cma` so labwc copies with the GPU; only the edge bands of the used edges are read
   out of it. The `kids` user reaches the heap through group `video`. Without a heap or dma-buf support the
   daemon falls back to wl_shm, which costs labwc a CPU read-back of the whole output per frame.
3. Colours are sent to the strip as encrypted Tuya local-protocol UDP frames to port 40001 (no cloud).
4. Optional screen-time warning: when `--timer-file` (default `/run/kids-timer/current`) holds an epoch deadline,
   the strip pulses orange in the last `warn_s` seconds and turns red at 0 (`[timer]`, `pulse_mode`).
5. After `static_off_s` seconds of an unchanged picture the strip goes dark; on SIGTERM it sends black.
6. Config in `/etc/ambilight.toml` (root:kids 0640, holds the local key); logs via `journalctl -u ambilight`.

## Build

```sh
cd ambilight && ./build.sh     # cross-build aarch64, glibc 2.36 baseline (needs cargo-zigbuild)
cargo test                     # 65 tests, no hardware needed
```

## Install (on the Pi, as root)

```sh
cp ambilight/target/aarch64-unknown-linux-gnu/release/ambilight deploy/
scp -r deploy pi:/tmp/ambilight-deploy
ssh pi 'sudo /tmp/ambilight-deploy/install.sh'
# the first install writes /etc/ambilight.toml (root:root 0600) from deploy/ambilight.toml and only enables
# the service: fill in STRIP_IP, DEVICE_ID and LOCAL_KEY, then: sudo systemctl restart ambilight
```

`deploy/ambilight.service` runs the daemon as user `kids` (uid 1001) next to that user's desktop session;
change `User=`, `Group=` and `XDG_RUNTIME_DIR` for yours. The user needs group `video` for the dma-buf heap.
`install.sh` is idempotent and never overwrites an existing config; `install.sh --uninstall` removes the
binary and the unit and keeps the config. The config is passed to the service with `LoadCredential=`.

`ambilight calibrate` lights one segment at a time so you can check the `[[layout]]` order.

## Known limits

- If the Pi loses power or the daemon is SIGKILLed, the strip keeps its last frame; the Pi cannot fix that.
  Mitigation: power the strip from a Pi USB port (unverified whether Pi 400/Pi 4 USB power is cut at halt).
- One sender per strip: a new handshake from any other tool (e.g. the `calibrate` subcommand or the Python
  reference) makes the daemon's frames ignored until its next re-handshake (at most 120 s).
- At most 16 segments.

## Safety rules

- At most 16 segments in total; the daemon rejects configs outside 1..=16.
- If the strip hangs or misbehaves, the only recovery is a power cycle of the strip. Do not hammer it
  with extra commands or experiment with unknown Tuya DPs.
- Keep `brightness_max` at or below 0.8 and the CPU/memory limits in the unit.

## License

MIT, see `LICENSE`.
