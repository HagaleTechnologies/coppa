#!/bin/bash
# install.sh - install coppa on a DigiPi from an extracted release archive.
#
#   tar -xzf coppa-<version>-<target>.tar.gz
#   sudo coppa-<version>-<target>/contrib/digipi/install.sh
#
# Installs, from the archive this script sits in:
#   /usr/local/bin/coppad and /usr/local/bin/coppa
#   /home/pi/coppa.sh                                (the launcher)
#   /home/pi/.config/coppa/coppad.toml.template      (directory mode 0700)
#   /etc/systemd/system/coppa.service                (not enabled)
# It keeps an existing dashboard token and rendered config, keeps an edited
# template (writing this release's as coppad.toml.template.new), and never
# enables the unit: DigiPi starts and stops one modem at a time from its menu.
#
# It refuses, installs nothing and exits 1 on an ARMv6 board (Pi Zero W,
# Pi 1), on a system whose architecture does not match the archive, and when
# run without root while COPPA_INSTALL_ROOT is unset.
#
# Environment overrides (the tests set them):
#   COPPA_INSTALL_ROOT  install below this directory instead of /, no root
#                       needed and no systemctl daemon-reload
#   COPPA_UNAME_M       what `uname -m` prints
#   COPPA_DPKG_ARCH     what `dpkg --print-architecture` prints
#
# Guide: docs/tutorials/digipi.md

set -euo pipefail

die() {
    echo "install.sh: $*" >&2
    exit 1
}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
archive_root="$(cd "$here/../.." && pwd)"
archive_name="$(basename "$archive_root")"
if [[ ! $archive_name =~ ^coppa-([0-9]+\.[0-9]+\.[0-9]+)-([A-Za-z0-9_.-]+)$ ]]; then
    die "run this from an extracted release archive (coppa-<version>-<target>/contrib/digipi/install.sh); $archive_root is not one"
fi
version="${BASH_REMATCH[1]}"
target="${BASH_REMATCH[2]}"

# Debian architecture name for a release target, and back.
deb_arch_of() {
    case "$1" in
        armv7-unknown-linux-gnueabihf) echo armhf ;;
        aarch64-unknown-linux-gnu) echo arm64 ;;
        x86_64-unknown-linux-gnu) echo amd64 ;;
        *) return 1 ;;
    esac
}
target_of() {
    case "$1" in
        armhf) echo armv7-unknown-linux-gnueabihf ;;
        arm64) echo aarch64-unknown-linux-gnu ;;
        amd64) echo x86_64-unknown-linux-gnu ;;
        *) return 1 ;;
    esac
}

want_arch="$(deb_arch_of "$target")" || die "this archive is for $target, which has no DigiPi install"

machine="${COPPA_UNAME_M:-$(uname -m)}"
if [[ $machine == armv6* ]]; then
    die "coppa has no build for ARMv6 (uname -m prints $machine). A Pi Zero W or Pi 1 cannot run it."
fi

system_arch="${COPPA_DPKG_ARCH:-$(dpkg --print-architecture 2>/dev/null || echo unknown)}"
if [[ $system_arch != "$want_arch" ]]; then
    if other_target="$(target_of "$system_arch")"; then
        die "this archive is for $want_arch, but this system is $system_arch. Download coppa-$version-$other_target.tar.gz instead."
    fi
    die "this archive is for $want_arch, but this system is $system_arch, which coppa has no Linux build for."
fi

root="${COPPA_INSTALL_ROOT:-}"
if [[ -z $root && $EUID -ne 0 ]]; then
    die "run this with sudo; it writes /usr/local/bin, /home/pi and /etc/systemd/system."
fi

for file in "$archive_root/coppad" "$archive_root/coppa" "$here/coppa.sh" \
    "$here/coppad.toml.template" "$here/coppa.service"; do
    [[ -f $file ]] || die "$file is missing from the archive; download it again"
done

# Running as root, never follow a link that user pi could have planted where
# this writes: chmod or install would act on the link's target instead.
for path in "$root/home/pi/.config" "$root/home/pi/.config/coppa" "$root/home/pi/coppa.sh" \
    "$root/home/pi/.config/coppa/coppad.toml.template" \
    "$root/home/pi/.config/coppa/coppad.toml.template.new"; do
    [[ ! -L $path ]] || die "$path is a symbolic link; remove it, then run this again"
done

home_created=0
config_created=0
[[ -d "$root/home/pi" ]] || home_created=1
[[ -d "$root/home/pi/.config" ]] || config_created=1

install -D -m 0755 "$archive_root/coppad" "$root/usr/local/bin/coppad"
install -D -m 0755 "$archive_root/coppa" "$root/usr/local/bin/coppa"
[[ $home_created -eq 0 ]] || install -d -m 0755 "$root/home/pi"
install -m 0755 "$here/coppa.sh" "$root/home/pi/coppa.sh"
install -d -m 0700 "$root/home/pi/.config/coppa"
chmod 0700 "$root/home/pi/.config/coppa"
# The template is where the user changes settings: keep an edited one, and
# put this release's next to it.
template="$root/home/pi/.config/coppa/coppad.toml.template"
template_kept=0
if [[ -f $template ]] && ! cmp -s "$here/coppad.toml.template" "$template"; then
    install -m 0644 "$here/coppad.toml.template" "$template.new"
    template_kept=1
else
    install -m 0644 "$here/coppad.toml.template" "$template"
fi
install -D -m 0644 "$here/coppa.service" "$root/etc/systemd/system/coppa.service"

# Running as root with a pi user: pi owns its launcher and config, as the
# unit runs them as pi. The token and rendered config, if any, are kept.
if [[ $EUID -eq 0 ]] && id pi >/dev/null 2>&1; then
    [[ $home_created -eq 0 ]] || chown pi:pi "$root/home/pi"
    [[ $config_created -eq 0 ]] || chown pi:pi "$root/home/pi/.config"
    chown pi:pi "$root/home/pi/coppa.sh"
    chown -R pi:pi "$root/home/pi/.config/coppa"
fi

if [[ -z $root ]]; then
    systemctl daemon-reload
fi

echo "Installed /usr/local/bin/coppad and /usr/local/bin/coppa (coppa $version, $target)"
if [[ $template_kept -eq 1 ]]; then
    echo "Installed /home/pi/coppa.sh. Kept your edited /home/pi/.config/coppa/coppad.toml.template; this release's template is /home/pi/.config/coppa/coppad.toml.template.new"
else
    echo "Installed /home/pi/coppa.sh and /home/pi/.config/coppa/coppad.toml.template"
fi
echo "Installed /etc/systemd/system/coppa.service. It is not enabled: start coppa from the DigiPi menu, or run: sudo systemctl start coppa"
