#!/usr/bin/env bash
# Installs/updates spindle as a systemd service from the prebuilt binary
# matching this machine's architecture.
#
# Expects a binary per architecture already staged at
# target/<arch>/spindle (<arch> = `uname -m`, e.g. x86_64, aarch64) --
# this script only deploys, it doesn't build. Installs to
# /usr/local/bin/spindle, writes a default /etc/spindle/config.toml
# from config.example.toml (left untouched on re-runs -- edit it, don't
# regenerate it), and registers the systemd unit. Safe to re-run to
# deploy an update -- it refreshes the binary and restarts the service
# if it's already running.
#
# Usage: sudo ./install.sh
set -euo pipefail

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DEST=/usr/local/bin/spindle
CONFIG_DIR=/etc/spindle
CONFIG_DEST="$CONFIG_DIR/config.toml"

if [[ $EUID -ne 0 ]]; then
  echo "Run as root (sudo)." >&2
  exit 1
fi

arch="$(uname -m)"
BIN_SRC="$SRC_DIR/target/$arch/spindle"
if [[ ! -f "$BIN_SRC" ]]; then
  echo "No prebuilt binary for architecture '$arch' (looked in $SRC_DIR/target/$arch/)." >&2
  available="$(ls "$SRC_DIR/target" 2>/dev/null | tr '\n' ' ')"
  echo "Available: ${available:-none staged}" >&2
  exit 1
fi

install -m 755 "$BIN_SRC" "$BIN_DEST"
echo "Installed $BIN_DEST ($arch)."

mkdir -p "$CONFIG_DIR"
if [[ ! -f "$CONFIG_DEST" ]]; then
  cp "$SRC_DIR/config.example.toml" "$CONFIG_DEST"
  echo "Wrote default $CONFIG_DEST -- edit library.roots (and [api] bind"
  echo "if you'll control spindle from another device, e.g. via Sleeves)"
  echo "before starting."
else
  echo "$CONFIG_DEST already exists, leaving it untouched."
fi

install -m 644 "$SRC_DIR/systemd/spindle.service" /etc/systemd/system/spindle.service
systemctl daemon-reload

if systemctl is-active --quiet spindle; then
  echo "Restarting running service..."
  systemctl restart spindle
  systemctl status --no-pager spindle
else
  echo
  echo "Installed. Start it with:"
  echo "  sudo systemctl enable --now spindle"
  echo "  sudo systemctl status spindle"
  echo "  journalctl -u spindle -f"
fi
