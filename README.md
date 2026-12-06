# lsc-ledstrip

Ambilight for a Raspberry Pi with the LSC Smart Connect "Battletron Monitor LED Strip" (110 cm) from Action.
A Rust daemon reads the edges of the screen and sends them to the strip as 16 colours, over the local Tuya
"Razer Chroma" UDP protocol. Once you have the strip's key you don't need the app or a Windows PC.

fu-raz worked out the protocol in [signalrgb-tuya-razer](https://github.com/fu-raz/signalrgb-tuya-razer)
and [nodejs-tuya-razer](https://github.com/fu-raz/nodejs-tuya-razer), and there are notes in
[tinytuya #464](https://github.com/jasonacox/tinytuya/issues/464). `reference/razer.py` is a small Python port.
My own measurements of the strip are in [`RESEARCH.md`](RESEARCH.md).
The story behind it is on my blog: [A €7.98 LED strip from Action now follows my kids' screens](https://blog.hagebols.com/posts/action-led-strip-follows-the-screen/).

## Requirements

- A Raspberry Pi with a 64-bit OS and a Wayland compositor that supports wlr-screencopy. Labwc and wayfire
  do, and they are the default on Raspberry Pi OS Bookworm and Trixie. X11 is not supported.
- The strip on your network with a fixed IP, and its Tuya local key.
- UDP port 40001 open from the Pi to the strip.

## Getting the local key

Pair the strip once in the Smart Life app, then log in with the app's QR code and read the key.

```sh
pip install tuya-device-sharing-sdk qrcode pillow
python tools/fetch_local_key.py login <SMART_LIFE_USER_CODE>   # scan qr.png in the app
python tools/fetch_local_key.py keys --show
```

Re-pairing the strip, or changing its Wi-Fi in the app, gives it a new device ID and a new key.

## The strip needs the cloud once per boot

With the stock firmware the strip ignores the UDP handshake until it has reached the Tuya cloud once since
it powered on. After that it works offline.

If you block its internet, open it for a few minutes after every
cold start. Flashing OpenBeken would remove this (the chip is probably a BK7231N, like in the 90 cm version). I haven't done that yet.

## How it works

1. The daemon runs as a systemd service and captures the screen with wlr-screencopy, only when it changed.
2. The compositor copies each frame into a dma-buf from `/dev/dma_heap/linux,cma` with the GPU, and the
   daemon reads only the edge bands out of it. Without dma-buf support it falls back to wl_shm, which makes
   the compositor read the whole screen back on the CPU.
3. The edges are averaged into at most 16 segments, in the order set by `[[layout]]` in the config.
4. The colours go to the strip as encrypted UDP frames on port 40001.
5. When the picture doesn't change for `static_off_s` seconds the strip goes dark. On stop it sends black.
6. With `--timer-file` (default `/run/kids-timer/current`) holding an epoch deadline, the strip pulses
   orange in the last `warn_s` seconds and turns red at 0. I use this for my kids' screen time.

## Build

```sh
cd ambilight && ./build.sh     # cross-build for aarch64, glibc 2.36 baseline (needs cargo-zigbuild)
cargo test                     # 65 tests, no hardware needed
```

## Install

On the Pi, as root.

```sh
cp ambilight/target/aarch64-unknown-linux-gnu/release/ambilight deploy/
scp -r deploy pi:/tmp/ambilight-deploy
ssh pi 'sudo /tmp/ambilight-deploy/install.sh'
```

The first run writes `/etc/ambilight.toml` (root only, mode 0600) from `deploy/ambilight.toml` and enables
the service without starting it. Fill in `STRIP_IP`, `DEVICE_ID` and `LOCAL_KEY`, then run
`sudo systemctl restart ambilight`.

The unit hands the config to the daemon with `LoadCredential=`, so other
processes of the desktop user can't read the key.

`deploy/ambilight.service` runs the daemon as user `kids` (uid 1001), next to that user's desktop session.
Change `User=`, `Group=` and `XDG_RUNTIME_DIR` to match yours. That user needs to be in group `video` for the
dma-buf heap.

Running `install.sh` again never overwrites the config. `install.sh --uninstall` removes the binary and the
unit and keeps the config. Logs are in `journalctl -u ambilight`.

`ambilight calibrate` lights 1 segment at a time, so you can check the `[[layout]]` order.

## Limits

- 16 segments at most. 24 are ignored, and 32 or more hang the strip until you unplug it. The daemon refuses
  configs above 16.
- 1 sender per strip. Every handshake revokes the key of the previous one, so running `calibrate` or the
  Python reference makes the daemon's frames go unseen until its next handshake, at most 120 s later.
- The strip keeps showing its last frame when the daemon is killed or the Pi loses power. On my Pi 4 the
  USB port goes dark at shutdown, so a strip powered from it starts fresh and needs the cloud again at the next boot.

## License

MIT, see `LICENSE`.
