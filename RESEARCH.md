# LSC Smart Connect LED strip (Action) — research

Goal: one strip per kids' Raspberry Pi that follows the screen (ambilight) and the sound, for games.
Status: paired + local LAN control works, 2026-12-05.

## What is attached (2026-12-05)

- Strip powered, solid red, not blinking (no Wi-Fi AP; it pairs over BLE, see below). Webcam `FHD Camera` (avfoundation) points at it.
  Snapshot: `ffmpeg -f avfoundation -pixel_format nv12 -video_size 1920x1080 -i "FHD Camera:none" -frames:v 1 x.jpg`
- Product: **Battletron Monitor LED Strip 110 cm** (LSC Smart Connect, manual March 2025), "RGB IC",
  USB-A powered (power only, no USB data), Wi-Fi 2.4 GHz + Bluetooth, "works with Razer Chroma" (via Windows PC app).
- Controller has 3 buttons: music note (built-in mic mode), power, M (mode).
- Fresh out of the box it advertises over **BLE** as `TY`, service 0xA201 (Tuya BLE pairing mode); no Wi-Fi AP.

## The paired strip (2026-12-05)

- Paired in Smart Life (my account) as "Battletron Smart Gaming Monitor Strip", category `dd`, product id `uhgfewazabemldte`.
- LAN: gwId/devId `bf9a44fcc06e3677cdgltz`,
  productKey `keyj3w8cmutjmwk5`, Tuya protocol **3.5**, TCP 6668.
- local_key: (fetched via the Smart Life QR login,
  tuya-device-sharing-sdk, client id `HA_3y9q4ak7g4ephrvke`, needs the app's User Code).
  Re-pairing the strip changes the key.
- DPs: 20 switch_led, 21 work_mode (white/colour/scene/music), 24 colour_data (`HHHHSSSSVVVV` hex, S/V 0-1000),
  26 countdown, 27 music_data, 46/47/53 unknown (seen 110/88/88; 110 = length in cm?).
- Verified: `tinytuya.BulbDevice(id, ip, key, version=3.5)` → `set_value("24","007803e803e8")` turns it green (webcam).
- Rate: 60 fire-and-forget DP-24 writes in 0.87 s, but the final state was not the last write → the device drops
  messages under load. Real sustained rate still to measure. DP 24 is one colour for the whole strip.
- Per-zone colours need the Razer Chroma UDP protocol (0x6699 frames, see tinytuya #464, fu-raz/nodejs-tuya-razer).

## Razer Chroma UDP protocol — verified on this strip (2026-12-05)

Prototype: scratchpad `razer.py` (Python, `cryptography`), ported from fu-raz/signalrgb-tuya-razer.

- UDP **port 40001**. Broadcast to .255 got **no answer** (Wi-Fi AP / strip ignores it); **unicast to the strip's IP works**.
- Frame: `00006699` + AAD(22: `0000` seq32 type32 ctrlCrc32 (42+dataLen)32 frames32) + nonce12 +
  devCrc32 + len32 + ciphertext + GCM tag16 + `00009966`. AES-128-GCM, AAD = the 22 bytes.
- CRCs: ctrlCrc = crc32(uuid "420691337420b00b" padded to 25 bytes + 0x00) = `acc3ba9b`;
  devCrc = crc32(devId padded to 25 bytes + 0x00 + ctrlCrc) = `7bbc38e6` (the strip answers with this).
- Handshake: type 5, key `6f36045d84b042e01e29b7c819e37cf7`, plaintext `00000000`+token16+rnd16.
  negKey = GCM-ciphertext(token, nonce=token[:12], key=local_key). Reply type 6 decrypts with negKey →
  rndB16 | HMAC-SHA256(negKey, rnd) | HMAC-SHA256(negKey, sessionKey). sessionKey = GCM-ciphertext(rnd XOR rndB,
  nonce=rnd[:12], key=negKey). Both HMACs verified → **SESSION OK**.
- Colour (type 0x10, session key): `00` N, N × (H16 S16 V16, S/V 0-1000), segCount16, segCount × colour index (1-based).
- **16 segments individually addressable** (webcam sweep: one lit segment of 16 moves along the strip, ~7 cm each).
- Segment-count limits (one session, webcam-verified, 2026-12-05):
  - 16 and 20: accepted (20 maps onto the same strip length; whether it is truly finer than 16 is unverified).
  - 24: **silently ignored** (strip keeps the previous frame).
  - 32 and 72: lights once, then the strip **hangs**: no Razer handshake, Tuya TCP err 914, ping still OK.
    Only a power cycle recovers it (the Mac's VIA hubs claim ppps but do not really cut power; uhubctl no use).
- Frame rate: 10 Hz red/blue toggling is clean (3 camera frames per state); at 30 Hz the strip still flips
  almost every camera frame → ~30 fps usable, far better than the 1 s lag users report with the Windows app.
- Several handshakes in a row are fine (6+ per boot); the hangs came from the big frames.
  Rules for the app: **one handshake, reuse the session key; hard cap segCount at 16 (never ≥ 24)**; unicast to the strip's IP.

## Known hardware of this product family

- LSC Battletron Desk Strip 3 m (art. 3206528), ESPHome devices page: BK7231N (TuyaOS 3.3.40), WS2812,
  216 LEDs driven as **36 segments** of 6, P16 data, P8 LED power, P26 IR, P28 button.
  **tuya-cloudcutter does not work** (patched SDK): flashing needs UART (RX/TX/GND + CEN reset), `ltchiptool`.
  https://devices.esphome.io/devices/lsc-battletron-desk-strip-3-meter-3206528/
- LSC Outdoor Neon Strip 3 m: localtuya users could not map its datapoints (HA forum thread 765676).
- LSC HDMI Syncbox (Action): music/scene mode on a separate DP (101).

- **Battletron Monitor Strip 90 cm** (closest sibling, elektroda topic4093893, Dec 2024): BK7231N in a **CBU** module,
  SM16703P (WS2811-like) data on **P16**, `LedNum 72`, mic P23, IR P26, buttons P20/P22/P28, ctrl/power P8 (or P7).
  OpenBeken runs on it: `startDriver SM16703P`, `SM16703P_Init 72`. OpenBeken also has a DDP receiver (realtime pixels over UDP).
- Battletron 12 V strip 3202821 (elektroda topic4019772): BK7231N / CBU, test pads 3V3 GND RX TX CEN.

## Routes

| Route | How | Per-segment | Rate | Cloud |
|---|---|---|---|---|
| A. Stock firmware | local_key via Smart Life app + tinytuya/rust; colour DPs over Tuya LAN 3.3 | maybe (DP for paint/segments, unknown) | ~5-10 updates/s | key needs cloud once |
| B. Flash OpenBeken/ESPHome | open controller, 4 wires to UART, flash BK7231N | yes, ~72 LEDs (90 cm sibling) | 30-60 fps (DDP/E1.31 UDP) | none |

## Pi side

Kids Pis: Raspberry Pi OS Trixie (labwc/Wayland + PipeWire by default). Screen capture via wlr-screencopy,
audio via PipeWire monitor → FFT. When Pi and strip sit on different VLANs, allow UDP 40001 from the Pi to the strip.

## Capture cost on a Pi 400 (2026-12-05)

Pi 400, labwc 0.20.2 / wlroots 0.20.2, Mesa 26.2 (v3d), 1920x1080. CPU = utime+stime from /proc/PID/stat over
20 s, in % of one core. With wl_shm, labwc reads the output back with `glReadPixels`, about 17 ms CPU per
1080p frame. `capture_output_region` does not fix this here. Only regions anchored at (0,0) are cheap
(left band 230x1080: 3.6 % at 10 fps, top band 1920x130: 3.7 %). Any other origin, such as the right band at
x=1690 or a 1-px offset, costs as much as the whole output (about 20 % at 10 fps). That is the cost when
each band is captured on its own; one region can't cover left, top and right bands.

The daemon therefore captures the full output into a linear dma-buf. labwc copies it with the GPU, and the
daemon copies only the sampled rows of the edge bands out of that buffer. The heap matters: a
`/dev/dma_heap/system` buffer costs 7-11 ms CPU on every `DMA_BUF_IOCTL_SYNC`, against 0.6 ms from
`linux,cma`. Kids is in group `video`, so the heap opens. Zone colours of the dma-buf band capture and a full
wl_shm capture of the same screen differ by at most 1 per channel (the screen itself drifted 1 between two
shm grabs).

Daemon `run` with my config. The screen was animating, labwc baseline 5.0 %, values are labwc / daemon:

| fps | old (shm, full frame) | new (dma-buf, bands) |
|----:|----------------------:|---------------------:|
|   5 | 10.8 / 1.8 | 5.3 / 1.4 |
|  10 | 16.8 / 3.5 | 6.0 / 2.7 |
|  15 | 17.2 / 3.5 | 6.1 / 3.7 |

A forced fresh copy every tick (`examples/load`, worst case for a fully animated screen) gives labwc 13.1 / 21.6 / 27.4 %
(old) against 5.2 / 5.8 / 6.3 % (new) at 5 / 10 / 15 fps. Default fps is now 10.

## Strip behaviour probe (T3, 2026-12-05)

Probe: scratchpad `t3/probe.py` (unicast, 16 segments, one colour per frame). Webcam sees segments ~10–13.
The Tuya TCP status was read before, during the idle periods and after. No anomalies: the strip answered throughout.

- **Q1: no ack.** The strip sends nothing back for type-0x10 colour frames.
  Evidence: 30 orange frames at 15 Hz with every packet on the bound :40001 socket logged for 5 s gave
  `Q1 result: packets received = 0`. The same socket did receive the type-6 handshake reply 1 ms earlier.
- **Q2: holds the last frame indefinitely.** It does not fall back to the Tuya colour and does not go dark.
  Evidence: blue (60 frames over 4 s) was still blue on camera at 0, 10, 30, 60 and 120 s, and still blue at 300 s
  and 600 s in Q3. Before the probe the strip also showed an old pink Razer frame while DP 24 said green.
  The Tuya status stays `20:true, 21:"colour", 24:"008403e803e8"` (the old green) before, after and 10 min after Razer
  frames. Razer mode does not touch DP 20/21/24, so DP 24 does not report what is lit.
  Caveat: the status was read 1 s after the frames stopped, not while they were streaming.
- **Q3: the session survives idle for at least 10 min.** No re-handshake is needed.
  Evidence: frames sent with the same key, no new handshake, were applied on camera after 2 min (blue→red),
  5 min (red→cyan) and 10 min idle (cyan→white). A longer idle time was not tested.
- **Q4: a new handshake revokes the old key.**
  Evidence: after handshake #2, magenta sent with key 2 was applied. Yellow sent with old key 1 was ignored (the strip
  stayed magenta). Green sent with key 2 then applied. Silently dropped, no reply.
- End state: dim white (60,60,60) via Razer, all 16 segments. Tuya status still OK at 20:39:09.

**Link-layer rule for the daemon:**
- Handshake once at start and reuse the key. Never let two senders or processes handshake: the last handshake wins
  and every other key goes dead without an error.
- No keepalive is needed for the session (>= 10 min idle is fine) and none is needed for the picture (the frame is
  held). Send only on change. Optionally resend the current frame every ~1–2 s to recover from lost UDP packets,
  because there is no ack.
- Liveness cannot come from the UDP path, which is silent. Use the Tuya TCP status (for example every 30 s) or a
  test handshake.
- Re-handshake only when the TCP status shows a reboot or recovery, after a network or IP change, or after
  > 10 min idle as a precaution (cheap, and verified to work repeatedly). Cap at 1 handshake per 5 s and stop after
  N failures (do not hammer a hung strip).
- On shutdown, send an explicit final frame (for example off or dim). The strip will otherwise hold the last
  ambilight frame forever.

## Cold boot without internet (2026-12-06)

- With the stock firmware the strip opens the Razer UDP channel (40001) only after it reached the Tuya cloud once
  since power-on. A strip that boots with its internet blocked answers on Tuya TCP 6668 with the right key and keeps
  broadcasting on 6667, but never answers a type-5 handshake.
- Allowing internet for a few minutes fixed it: the handshake worked at once. After blocking again (and killing the
  cloud TCP state) the session kept working, and a fresh handshake 3 min later worked too.
- Workaround until the firmware is replaced: give the strip internet for ~180 s after a cold start (DHCPDISCOVER),
  then block it again. The real fix is OpenBeken.
