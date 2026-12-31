#!/bin/sh
# Boxolotl wrote this. It installs the desktop that was chosen for this machine,
# and then starts the machine again. If the machine is shut down before that, it
# goes on at the next start. At the end it removes itself.

PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
LC_ALL=C.UTF-8
export PATH LC_ALL
name=boxolotl-desktop
log=/var/log/$name.log
# A fixed step of the bar, as "percent words". Without it, the bar follows what
# the package manager says about itself.
step=/run/$name.step
said=/run/$name.said
issue=/run/issue.d/$name.issue

step() {
    echo "$1" > "$step.new"
    mv "$step.new" "$step"
}

# The first half of the bar is for the download. apt has a format for programs
# ("dlstatus:12:3.4:..."), and dnf counts its lines ("[ 12/345] ...").
follow() {
    awk -F: '
        $1 == "dlstatus" { at = $3 / 100; second = 0 }
        $1 == "pmstatus" { at = $3 / 100; second = 1 }
        /^Running transaction/ { at = 0; second = 1 }
        /^\[ *[0-9]+\/[0-9]+\]/ {
            line = $0
            gsub(/^\[ */, "", line)
            split(line, n, /[\/\]]/)
            if (n[2] > 0) at = n[1] / n[2]
        }
        END {
            if (at > 1) at = 1
            print int(second ? 50 + at * 45 : at * 50), second ? "Installing" : "Downloading"
        }' "$said" 2>/dev/null
}

paint() {
    most=0
    while :; do
        if [ -e "$step" ]; then cat "$step"; else follow; fi > "$step.shown"
        read -r percent words < "$step.shown"
        # A second attempt starts at the front again, but the bar does not.
        if [ "${percent:-0}" -gt "$most" ]; then most=$percent; fi
        bar=
        i=2
        while [ $i -le 100 ]; do
            if [ $i -le "$most" ]; then bar="$bar#"; else bar="$bar."; fi
            i=$((i + 2))
        done
        # Everything is written over, because others write to this screen too.
        printf '\033[?25l\033[H'
        printf '%s\033[K\n' '' '  Boxolotl is installing the desktop' '' "  [$bar] $most %" "  $words" '' \
            '  This can take 10 to 30 minutes, or longer with a slow connection. The machine' \
            '  then starts again by itself and shows the desktop, where you sign in.' '' \
            '  You can shut the machine down before that. It goes on at the next start.' \
            "  What happens in detail is in $log"
        printf '\033[J'
        sleep 2
    done
}

# Every command may run again after it was interrupted.
with_apt() {
    DEBIAN_FRONTEND=noninteractive
    # Everything starts again at the end anyway.
    NEEDRESTART_SUSPEND=1
    export DEBIAN_FRONTEND NEEDRESTART_SUSPEND
    dpkg --configure -a
    apt-get -y --fix-broken install
    apt-get update || return 1
    # Firefox comes from the snap store, which refuses everyone before it is set
    # up. If that keeps failing, a desktop without Firefox is better than none.
    timeout 300 snap wait system seed.loaded || true
    without=
    if [ $attempt -ge 4 ]; then without=firefox-; fi
    rm -f "$step"
    # shellcheck disable=SC2086
    apt-get -y -o APT::Status-Fd=3 -o DPkg::Lock::Timeout=600 \
        -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold \
        install ubuntu-desktop-minimal spice-vdagent $without 3> "$said" || return 1
    step '96 Getting the App Center'
    # The desktop is complete without it.
    snap install snap-store || true

    # As on every Ubuntu desktop: NetworkManager takes all adapters. cloud-init
    # had given them to another program.
    printf 'network:\n  version: 2\n  renderer: NetworkManager\n' > /etc/netplan/01-network-manager-all.yaml
    chmod 600 /etc/netplan/01-network-manager-all.yaml
    echo 'network: {config: disabled}' > /etc/cloud/cloud.cfg.d/99-boxolotl-network.cfg
    rm -f /etc/netplan/50-cloud-init.yaml
    # Would wait for the other program for two minutes at every start.
    systemctl disable systemd-networkd-wait-online.service || true
}

with_dnf() {
    set -- @workstation-product-environment gdm gnome-shell spice-vdagent glibc-langpack-en
    rm -f "$step"
    # The second way may replace the packages that say "this is Fedora Cloud".
    for way in '' --allowerasing; do
        # shellcheck disable=SC2086
        dnf -y install $way "$@" > "$said" 2>&1
        result=$?
        cat "$said"
        if [ $result = 0 ]; then
            echo LANG=en_US.UTF-8 > /etc/locale.conf
            # The firewall of Fedora Workstation lets servers of your own
            # through. A machine that began as Fedora Cloud keeps a stricter one.
            zone=FedoraWorkstation
            firewall-cmd --set-default-zone=$zone || firewall-offline-cmd --set-default-zone=$zone || true
            return 0
        fi
    done
    return 1
}

install_desktop() {
    : > "$said"
    if command -v apt-get; then with_apt; else with_dnf; fi || return 1
    step '98 Finishing'
    link=/etc/systemd/system/display-manager.service
    for unit in gdm3 gdm; do
        file=/usr/lib/systemd/system/$unit.service
        if [ ! -e $link ] && [ -e $file ]; then ln -sf $file $link; fi
    done
    [ -e $link ] || return 1
    systemctl set-default graphical.target
}

exec 2>> "$log"
mkdir -p /run/issue.d
rm -f "$issue"
step '0 Getting ready'
stty -echo <&1
# If something else takes the screen, that must not fill the log.
paint 2> /dev/null &
painter=$!

echo "== $(date)" >&2
# It sets up the user and the network, and uses apt as well.
cloud-init status --wait >&2
attempt=1
until install_desktop >&2; do
    echo "== $(date): attempt $attempt failed" >&2
    if [ $attempt -ge 5 ]; then
        kill $painter
        wait $painter
        printf '\033[?25h\n'
        printf '\nThe desktop could not be installed. This machine tries it again at its next start.\nThe reason is in %s\n\n' "$log" > "$issue"
        login=getty@tty1.service
        # What asks for the name on Fedora since version 45.
        if systemctl -q is-enabled kmsconvt@tty1.service; then login=kmsconvt@tty1.service; fi
        # This also ends us: only one of both can have the screen.
        systemctl --no-block start $login
        exit 1
    fi
    attempt=$((attempt + 1))
    step '0 That did not work. The next attempt starts in a minute'
    sleep 60
done

step '100 Starting again'
systemctl disable $name.service >&2
rm -f /etc/systemd/system/$name.service /usr/local/sbin/$name
sleep 3
sync
systemctl reboot
