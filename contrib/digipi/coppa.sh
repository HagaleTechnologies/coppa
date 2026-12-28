#!/bin/bash
# coppa.sh - DigiPi launcher for coppad, the Coppa OFDM HF modem daemon.
#
# DigiPi's coppa.service runs this as user pi. On every start it writes
# ~/.config/coppa/coppad.toml from coppad.toml.template, then replaces itself
# with coppad (exec), so the SIGTERM systemd sends on stop reaches coppad,
# which releases PTT before it exits.
#
# The template's placeholders are filled from:
#   @CALLSIGN@  NEWCALL in /home/pi/localize.env (letters, digits, / and -)
#   @GRID@      NEWGRID in /home/pi/localize.env (a Maidenhead locator or empty)
#   @CARD@      the first USB sound card in /proc/asound/cards, else card 0
#   @HOSTNAME@  this host's name (the dashboard origin http://<name>.local:8400)
#   @TOKEN@     the dashboard token, generated once into
#               ~/.config/coppa/websocket-token and kept on later starts
# A value that cannot be put in TOML safely is refused: the launcher prints a
# line starting "coppa.sh:", writes nothing and exits 1.
#
# Usage: coppa.sh [--render-only]
#   --render-only  write coppad.toml and exit 0; never start coppad.
#
# Environment overrides (the defaults are DigiPi's paths; the tests set them):
#   COPPA_LOCALIZE      DigiPi's settings file   (/home/pi/localize.env)
#   COPPA_CONFIG_DIR    config directory          (/home/pi/.config/coppa)
#   COPPA_TEMPLATE      config template           ($COPPA_CONFIG_DIR/coppad.toml.template)
#   COPPA_ASOUND_CARDS  ALSA card list            (/proc/asound/cards)
#   COPPA_HOSTNAME      host name for the origin  (/proc/sys/kernel/hostname)
#   COPPAD              the daemon                (/usr/local/bin/coppad)
#   COPPA_BANNER        DigiPi's display banner   (/home/pi/digibanner.py; skipped when absent)
#   COPPA_RIGCTLD_WAIT  seconds to wait for rigctld on 127.0.0.1:4532 (15)
#
# Guide: docs/tutorials/digipi.md

set -euo pipefail

LOCALIZE="${COPPA_LOCALIZE:-/home/pi/localize.env}"
CONFIG_DIR="${COPPA_CONFIG_DIR:-/home/pi/.config/coppa}"
TEMPLATE="${COPPA_TEMPLATE:-$CONFIG_DIR/coppad.toml.template}"
CARDS="${COPPA_ASOUND_CARDS:-/proc/asound/cards}"
COPPAD="${COPPAD:-/usr/local/bin/coppad}"
BANNER="${COPPA_BANNER:-/home/pi/digibanner.py}"
RIGCTLD_WAIT="${COPPA_RIGCTLD_WAIT:-15}"
CONFIG="$CONFIG_DIR/coppad.toml"
TOKEN_FILE="$CONFIG_DIR/websocket-token"

die() {
    echo "coppa.sh: $*" >&2
    exit 1
}

render_only=0
case "${1:-}" in
    "") ;;
    --render-only) render_only=1 ;;
    *) die "unknown argument \"$1\" (usage: coppa.sh [--render-only])" ;;
esac

[[ $RIGCTLD_WAIT =~ ^[0-9]+$ ]] || die "COPPA_RIGCTLD_WAIT \"$RIGCTLD_WAIT\" is not a number of seconds"

# DigiPi's settings: NEWCALL, NEWGRID and NEWDISPLAYTYPE.
[[ -r $LOCALIZE ]] || die "cannot read $LOCALIZE"
# shellcheck source=/dev/null
source "$LOCALIZE"
call="${NEWCALL:-}"
grid="${NEWGRID:-}"
display="${NEWDISPLAYTYPE:-}"

[[ $call =~ ^[A-Za-z0-9/-]{1,12}$ ]] ||
    die "NEWCALL \"$call\" in $LOCALIZE is not a callsign coppa can use (letters, digits, / and - only)"
[[ $grid =~ ^([A-Ra-r]{2}([0-9]{2}([A-Xa-x]{2})?)?)?$ ]] ||
    die "NEWGRID \"$grid\" in $LOCALIZE is not a grid locator coppa can use (like CN99 or CN99mv, or empty)"

# The first USB sound card, else card 0. A header line in /proc/asound/cards
# reads ` 1 [Device         ]: USB-Audio - USB Audio Device`.
[[ -r $CARDS ]] || die "cannot read $CARDS"
card_re='^[[:space:]]*([0-9]+)[[:space:]]+\[([^]]*)\]:[[:space:]]*([^[:space:]]+)'
card=""
first_card=""
found_card=0
while IFS= read -r line || [[ -n $line ]]; do
    [[ $line =~ $card_re ]] || continue
    id="${BASH_REMATCH[2]}"
    id="${id%"${id##*[![:space:]]}"}"
    driver="${BASH_REMATCH[3]}"
    if [[ $found_card -eq 0 ]]; then
        first_card="$id"
        found_card=1
    fi
    if [[ ${driver,,} == "usb-audio" ]]; then
        card="$id"
        break
    fi
done <"$CARDS"
[[ $found_card -eq 1 ]] || die "no sound card in $CARDS"
[[ -n $card ]] || card="$first_card"
[[ $card =~ ^[A-Za-z0-9_-]{1,15}$ ]] ||
    die "sound card id \"$card\" in $CARDS is not one coppa can use (letters, digits, _ and - only)"

host="${COPPA_HOSTNAME:-$(cat /proc/sys/kernel/hostname)}"
[[ $host =~ ^[A-Za-z0-9-]{1,63}$ ]] ||
    die "host name \"$host\" is not one coppa can use (letters, digits and - only)"

[[ -r $TEMPLATE ]] || die "cannot read the template $TEMPLATE"
template="$(<"$TEMPLATE")"

# Everything below writes only files that pi alone can read.
umask 077
mkdir -p "$CONFIG_DIR"

# The dashboard token: generated once, kept on later starts.
token=""
if [[ -r $TOKEN_FILE ]]; then
    token="$(<"$TOKEN_FILE")"
fi
if [[ ! $token =~ ^[0-9a-f]{64}$ ]]; then
    token="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    [[ $token =~ ^[0-9a-f]{64}$ ]] || die "could not generate a dashboard token from /dev/urandom"
    printf '%s\n' "$token" >"$TOKEN_FILE.tmp"
    chmod 0600 "$TOKEN_FILE.tmp"
    mv -f "$TOKEN_FILE.tmp" "$TOKEN_FILE"
fi

# Quoted replacements, so bash 5.2's patsub_replacement never expands "&".
config="$template"
config="${config//@CALLSIGN@/"$call"}"
config="${config//@GRID@/"$grid"}"
config="${config//@CARD@/"$card"}"
config="${config//@HOSTNAME@/"$host"}"
config="${config//@TOKEN@/"$token"}"
printf '%s\n' "$config" >"$CONFIG.tmp"
chmod 0600 "$CONFIG.tmp"
mv -f "$CONFIG.tmp" "$CONFIG"

if [[ $render_only -eq 1 ]]; then
    echo "coppa.sh: wrote $CONFIG"
    exit 0
fi

[[ -x $COPPAD ]] || die "$COPPAD is missing; run contrib/digipi/install.sh from the release archive again"

# coppad keys the radio through DigiPi's rigctld. Wait for it, but start
# without it: coppad then runs with PTT "not controlled" and never keys.
rigctld_up=0
deadline=$((SECONDS + RIGCTLD_WAIT))
while :; do
    if (exec 3<>/dev/tcp/127.0.0.1/4532) 2>/dev/null; then
        rigctld_up=1
        break
    fi
    [[ $SECONDS -lt $deadline ]] || break
    sleep 1
done
if [[ $rigctld_up -eq 0 ]]; then
    echo "coppa.sh: rigctld is not answering on 127.0.0.1:4532; coppad starts without PTT control. Fix rigctld, then stop and start coppa." >&2
fi

if [[ -f $BANNER ]]; then
    "$BANNER" -b COPPA -s "//digipi:8300 " -d "$display" ||
        echo "coppa.sh: $BANNER failed; starting coppad anyway" >&2
fi

exec "$COPPAD" --config "$CONFIG"
