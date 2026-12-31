#!/usr/bin/env bash
# Tests KUA in a virtual machine over SSH. For development only: it installs and removes
# real kernels, so never point it at a computer you need.
#
#   export KUA_VM=user@address KUA_VM_KEY=path/to/ssh/key
#
#   vm.sh check               copy the project, then run fmt, clippy, the tests and the build
#   vm.sh change <package>    install and remove a kernel with the helper, and check both
#   vm.sh reboot [release]    restart, once into that kernel if given, and show what started
#   vm.sh start [locale]      start the app on a virtual screen, in a terminal of its own
#   vm.sh x <arguments>       send xdotool commands to the app: x mousemove 477 164 click 1
#   vm.sh password            type the password in the polkit window
#   vm.sh ctrl-c              press Ctrl+C in the terminal of the app
#   vm.sh shot <file.png>     save a picture of the screen on this computer
#   vm.sh clean               stop the app and remove the helper, its log and the lock
#
# `change` and what follows need the build of `check`. `change` and `reboot` work with `apt`,
# `dnf5` and `pacman`. With `pacman`, `reboot` takes no release: choose it in the boot menu by
# hand, as Limine cannot start a kernel only once without UEFI. The window needs
# xvfb, xdotool, imagemagick and policykit-1-gnome or mate-polkit in the machine.
#
# `change`, `reboot`, `start`, `password` and `clean` ask for the password of the user, or read it
# from the standard input. It is never stored, and never an argument.
set -euo pipefail

usage() {
    sed -n '2,/^set/p' "$0" | sed '$d; s/^# \{0,1\}//' >&2
    exit 2
}

fail() {
    echo "FAILED: $*" >&2
    exit 1
}

# --- On this computer -------------------------------------------------------------------

remote() {
    local options=(-o BatchMode=yes -o ConnectTimeout=8)
    [ -z "${KUA_VM_KEY:-}" ] || options+=(-i "$KUA_VM_KEY")
    ssh "${options[@]}" "${KUA_VM:?set KUA_VM to user@address}" "$@"
}

# The user of the machine can have another shell than bash, so it only gets simple words.
in_vm() {
    local words
    printf -v words ' %q' "$@"
    remote "KUA_IN_VM=1 bash kua-dev/src/contrib/dev/vm.sh$words"
}

with_password() {
    local password
    if [ -t 0 ]; then
        read -rsp "Password in the machine: " password
        echo >&2
    else
        IFS= read -r password
    fi
    printf '%s\n' "$password" | in_vm "$@"
}

copy_project() {
    local root
    root=$(cd "$(dirname "$0")/../.." && pwd)
    # rsync only touches the files whose content changed, so that cargo rebuilds no more.
    tar -C "$root" -cf - --exclude=./target --exclude=./.git --exclude=./docs --exclude=./CLAUDE.md . |
        remote "bash -c 'set -e; cd; rm -rf kua-dev/new; mkdir -p kua-dev/new kua-dev/src; tar -xmf - -C kua-dev/new; rsync -rlpc --delete kua-dev/new/ kua-dev/src/; rm -rf kua-dev/new'"
}

# Waits until the machine is back, and shows the kernel it started.
reboot_vm() {
    local before after='' code=0 _
    # Not from the standard input, which has the password.
    before=$(remote cat /proc/sys/kernel/random/boot_id </dev/null)
    with_password restart "$@" || code=$?
    # 255: the machine closed the connection first.
    [ "$code" -eq 0 ] || [ "$code" -eq 255 ] || exit "$code"
    for _ in $(seq 40); do
        sleep 3
        after=$(remote cat /proc/sys/kernel/random/boot_id 2>/dev/null) || continue
        [ "$after" = "$before" ] || break
    done
    [ -n "$after" ] && [ "$after" != "$before" ] || fail "the machine did not restart"
    after=$(remote uname -r)
    echo "running $after"
    remote systemctl --failed --no-legend
    [ $# -eq 0 ] || [ "$after" = "$1" ] || fail "expected $1"
}

# --- In the machine ---------------------------------------------------------------------

DEV=$HOME/kua-dev
RUN=$DEV/run
BIN=$DEV/target/debug
HELPER=/usr/libexec/kua/kua-helper

# `sudo` ties its login to the parent process, so background functions must not use it.
become_root() {
    local password
    IFS= read -r password
    printf '%s\n' "$password" | sudo -S -p '' -v || fail "sudo did not accept the password"
}

uses_dnf() {
    [ -x /usr/bin/dnf5 ]
}

uses_pacman() {
    [ -x /usr/bin/pacman ]
}

installed() {
    if uses_dnf; then
        rpm -qa | sort
    elif uses_pacman; then
        pacman -Q | sort
    else
        dpkg-query -W -f='${db:Status-Abbrev} ${Package}\n' | sed -n 's/^ii  *//p' | sort
    fi
}

# Not `installed | grep -q`: grep ends early, and `pipefail` makes that a failure.
is_installed() {
    if uses_dnf; then
        rpm -q "$1" >/dev/null
        return
    elif uses_pacman; then
        pacman -Q -- "$1" >/dev/null 2>&1
        return
    fi
    [ "$(dpkg-query -W -f='${db:Status-Status}' "$1" 2>/dev/null)" = installed ]
}

check() {
    # shellcheck disable=SC1091
    [ ! -f "$HOME/.cargo/env" ] || . "$HOME/.cargo/env"
    cd "$DEV/src"
    export CARGO_TARGET_DIR=$DEV/target CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
    cargo fmt --all --check
    echo "fmt ok"
    cargo clippy -q --workspace --all-targets --locked -- -D warnings
    echo "clippy ok"
    mkdir -p "$RUN"
    cargo test -q --workspace --locked >"$RUN/test.log" 2>&1 || {
        cat "$RUN/test.log"
        fail "the tests"
    }
    awk '/^test result: ok/ { n += $4 } END { print n " tests ok" }' "$RUN/test.log"
    cargo build -q --workspace --locked
    echo "build ok"
}

# The folder with the modules of a kernel of `pacman`.
modules_of() {
    local file
    for file in /usr/lib/modules/*/pkgbase; do
        [ "$(cat "$file")" != "$1" ] || dirname "$file"
    done
}

# With `pacman`, a kernel is a package such as `linux-zen`, and /boot depends on the boot loader.
change_pacman() {
    local kernel=$1 before folder left
    before=$(installed)
    ! is_installed "$kernel" || fail "$kernel is installed already"
    # It would read the password, as it waits for the app to cancel.
    "$BIN/kua-helper" check install "$kernel" </dev/null || fail "the check of the installation"

    become_root
    mkdir -p "$RUN"
    sudo -n "$BIN/kua-helper" install "$kernel" >"$RUN/install.log" || fail "the installation: $(tail -5 "$RUN/install.log")"
    is_installed "$kernel" || fail "$kernel is not installed"
    folder=$(modules_of "$kernel")
    [ -n "$folder" ] && [ -s "$folder/vmlinuz" ] || fail "the files of $kernel are missing"
    grep '^warn ' "$RUN/install.log" || echo "no warnings, so it is in the boot menu or that is not known"
    echo "installed $(basename "$folder"):" && comm -13 <(echo "$before") <(installed)
    left=$(comm -23 <(echo "$before") <(installed))
    [ -z "$left" ] || fail "the installation removed or upgraded" $left

    sudo -n "$BIN/kua-helper" remove "$kernel" >"$RUN/remove.log" || fail "the removal: $(tail -5 "$RUN/remove.log")"
    [ "$(installed)" = "$before" ] || fail "other packages than before:" $(comm -3 <(echo "$before") <(installed))
    [ -z "$(modules_of "$kernel")" ] || fail "modules are left"
    left=$(sudo -n find /boot \( -name "vmlinuz-$kernel" -o -name "initramfs-$kernel.img" -o -name "$kernel" \))
    [ -z "$left" ] || fail "files are left in /boot:" $left
    pacman -Dk || fail "pacman -Dk reports a problem"
    echo "change ok"
}

change() {
    if uses_pacman; then
        change_pacman "$1"
        return
    fi
    local kernel=$1 release=${1#linux-image-} number before left initramfs
    initramfs=initrd.img-$release
    if uses_dnf; then
        release=${1#kernel-core-}
        [ "$release" != "$1" ] || release=${1#kernel-debug-core-}+debug
        initramfs=initramfs-$release.img
    fi
    number=$(sed -E 's/^([0-9.]+-[0-9]+).*/\1/' <<<"$release")
    before=$(installed)
    ! is_installed "$kernel" || fail "$kernel is installed already"
    # It would read the password, as it waits for the app to cancel.
    "$BIN/kua-helper" check install "$kernel" </dev/null || fail "the check of the installation"

    become_root
    mkdir -p "$RUN"
    sudo -n "$BIN/kua-helper" install "$kernel" >"$RUN/install.log" || fail "the installation: $(tail -5 "$RUN/install.log")"
    is_installed "$kernel" || fail "$kernel is not installed"
    [ -e "/boot/vmlinuz-$release" ] && [ -e "/boot/$initramfs" ] || fail "files are missing in /boot"
    echo "installed:" && comm -13 <(echo "$before") <(installed)
    # With `dnf`, no old kernel may go. With `apt` this is always empty.
    left=$(comm -23 <(echo "$before") <(installed) | grep '^kernel-.*core-[0-9]' || true)
    [ -z "$left" ] || fail "the installation removed" $left

    sudo -n "$BIN/kua-helper" remove "$kernel" >"$RUN/remove.log" || fail "the removal: $(tail -5 "$RUN/remove.log")"
    ! is_installed "$kernel" || fail "$kernel is still installed"
    ! compgen -G "/boot/*-$release" >/dev/null && [ ! -e "/boot/$initramfs" ] || fail "files are left in /boot"
    left=$(comm -13 <(echo "$before") <(installed) | grep -F -- "$number" || true)
    if uses_dnf; then
        [ -z "$left" ] || fail "these packages are left:" $left
        dnf5 check || fail "dnf5 check reports a problem"
        echo "change ok"
        return
    fi
    if [ -n "$left" ]; then
        echo "removed, and these shared packages were left, which are removed now:" $left
        # shellcheck disable=SC2086
        sudo -n apt-get purge -y -- $left >/dev/null
    fi
    [ -z "$(sudo -n dpkg --audit)" ] || fail "dpkg --audit reports a problem"
    echo "change ok"
}

# The first id of the GRUB menu that starts with this text.
menu_id() {
    awk -F "'" -v id="$1" '{ for (i = 2; i <= NF; i++) if (index($i, id) == 1) { print $i; exit } }' "$RUN/grub.cfg"
}

restart() {
    local menu entry
    [ $# -eq 0 ] || ! uses_pacman || fail "restart without a release, and choose it in the boot menu"
    become_root
    if [ $# -gt 0 ] && uses_dnf; then
        # Each kernel has a file in /boot/loader/entries, named after the machine and its release.
        entry=$(cat /etc/machine-id)-$1
        sudo -n test -e "/boot/loader/entries/$entry.conf" || fail "$1 is not in the menu of GRUB"
        sudo -n grub2-reboot "$entry"
    elif [ $# -gt 0 ]; then
        mkdir -p "$RUN"
        sudo -n cat /boot/grub/grub.cfg >"$RUN/grub.cfg"
        menu=$(menu_id gnulinux-advanced-)
        entry=$(menu_id "gnulinux-$1-advanced-")
        [ -n "$menu" ] && [ -n "$entry" ] || fail "$1 is not in the menu of GRUB"
        sudo -n grub-reboot "$menu>$entry"
    fi
    # What it lists is gone after the restart, and other programs can get the same numbers.
    stop
    sudo -n systemctl reboot
}

start() {
    local agent=/usr/lib/policykit-1-gnome/polkit-gnome-authentication-agent-1
    # Debian 13 and Arch only have the one of MATE.
    [ -x "$agent" ] || agent=/usr/libexec/polkit-mate-authentication-agent-1
    [ -x "$agent" ] || agent=/usr/lib/mate-polkit/polkit-mate-authentication-agent-1
    [ -x "$agent" ] || fail "install policykit-1-gnome or mate-polkit"
    stop
    become_root
    sudo -n sh "$DEV/src/contrib/install-helper.sh" "$BIN/kua-helper"
    mkdir -p "$RUN"
    mkfifo "$RUN/keys"
    setsid Xvfb :99 -screen 0 800x640x24 >/dev/null 2>&1 </dev/null &
    echo $! >"$RUN/pids"
    sleep 1.5
    # What it types goes to the terminal of the app, which must stay open.
    setsid sleep infinity >"$RUN/keys" 2>/dev/null </dev/null &
    echo $! >>"$RUN/pids"
    # Programs started in the background ignore Ctrl+C, unless told otherwise.
    LANG=${1:-en_US.UTF-8} setsid env --default-signal=INT,QUIT script -qfc \
        "dbus-run-session -- sh -c '$agent >/dev/null 2>&1 & sleep 1; exec $BIN/kua'" \
        "$RUN/app.log" <"$RUN/keys" >/dev/null 2>&1 &
    echo $! >>"$RUN/pids"
    for _ in $(seq 20); do
        sleep 0.5
        xdotool search --name KUA >/dev/null 2>&1 && break
    done
    pgrep -x kua >/dev/null || fail "the app did not start: $(cat "$RUN/app.log")"
    sleep 1
    echo "started"
}

stop() {
    if [ -f "$RUN/pids" ]; then
        while read -r pid; do
            kill -- "-$pid" 2>/dev/null || true
        done <"$RUN/pids"
    fi
    rm -f "$RUN/pids" "$RUN/keys"
}

x() {
    # There is no window manager to give the focus.
    xdotool windowfocus "$(xdotool search --name KUA | tail -1)"
    xdotool "$@"
}

password() {
    local password
    IFS= read -r password
    printf '%s' "$password" | xdotool type --file -
    xdotool key Return
}

clean() {
    stop
    become_root
    if [ -e "$HELPER" ]; then
        sudo -n sh "$DEV/src/contrib/install-helper.sh" --uninstall
    fi
    sudo -n rm -rf /var/log/kua /run/kua-helper.lock
    rm -rf "$RUN" "${XDG_STATE_HOME:-$HOME/.local/state}/kua"
    echo "clean, the build is kept in $DEV"
}

# ----------------------------------------------------------------------------------------

command=${1:-}
[ $# -eq 0 ] || shift
case $command in
    change | shot) [ $# -eq 1 ] || usage ;;
    x) [ $# -gt 0 ] || usage ;;
    reboot | restart) [ $# -le 1 ] || usage ;;
    check | start | password | ctrl-c | clean) ;;
    *) usage ;;
esac

if [ -n "${KUA_IN_VM:-}" ]; then
    export DISPLAY=:99
    case $command in
        ctrl-c) printf '\003' >"$RUN/keys" ;;
        shot) import -window root png:- ;;
        *) "$command" "$@" ;;
    esac
else
    case $command in
        check) copy_project && in_vm check </dev/null ;;
        change | start | password | clean) with_password "$command" "$@" ;;
        reboot) reboot_vm "$@" ;;
        shot) in_vm shot screen </dev/null >"$1" ;;
        *) in_vm "$command" "$@" </dev/null ;;
    esac
fi
