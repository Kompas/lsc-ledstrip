#!/bin/sh
# Install (or --uninstall) the ambilight daemon on the Pi. Run as root, idempotent.
# Expects ./ambilight (aarch64 binary) and ambilight.toml / ambilight.service next to this script.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
BIN=/usr/local/bin/ambilight
CONF=/etc/ambilight.toml
UNIT=/etc/systemd/system/ambilight.service

[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }

if [ "${1:-}" = "--uninstall" ]; then
  systemctl disable --now ambilight 2>/dev/null || true
  rm -f "$UNIT" "$BIN"
  systemctl daemon-reload
  echo "uninstalled (kept $CONF, it holds the local key)"
  exit 0
fi

[ -x "$HERE/ambilight" ] || { echo "missing $HERE/ambilight (build with ambilight/build.sh)" >&2; exit 1; }

install -m 755 "$HERE/ambilight" "$BIN"

# Does a real config exist already? (before we possibly create it from the template)
HAD_CONF=0
[ -e "$CONF" ] && HAD_CONF=1

if [ "$HAD_CONF" -eq 1 ]; then
  echo "keeping existing $CONF"
  # Tighten older installs (were root:kids 0640): the key is handed over via LoadCredential.
  chown root:root "$CONF"
  chmod 600 "$CONF"
else
  [ -f "$HERE/ambilight.toml" ] || { echo "missing ambilight.toml" >&2; exit 1; }
  install -o root -g root -m 600 "$HERE/ambilight.toml" "$CONF"
  echo "wrote $CONF from the template"
fi

install -m 644 "$HERE/ambilight.service" "$UNIT"
systemctl daemon-reload

if grep -v -E '^[[:space:]]*#' "$CONF" | grep -q -e 'STRIP_IP' -e "'LOCAL_KEY'"; then
  systemctl enable ambilight
  echo "NOT starting: $CONF still has placeholders." >&2
  echo "Fill in STRIP_IP (strip's fixed lease) and LOCAL_KEY (16-char Tuya local key), then:" >&2
  echo "  systemctl restart ambilight" >&2
  exit 0
fi

# Real config: (re)start so a new binary or unit takes effect on a running service.
systemctl enable ambilight
systemctl restart ambilight
systemctl --no-pager --lines=5 status ambilight || true
