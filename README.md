# KUA: Kernel Upgrade App

A simple app to update or change the Linux kernel, written in Rust.

![KUA with the kernels that can be installed](assets/screenshot.png)

> **Status: early development.** KUA lists, installs and removes kernels on Debian-based systems
> (`apt`: Debian, Ubuntu, Linux Mint) and on Fedora (`dnf` 5). On Debian-based systems it also
> chooses which kernel starts. Arch support is planned for 0.4.
> Keep a kernel that you know works, so you can start it from the boot menu if a new one fails.

## Supported systems

| Package manager | Examples | Status |
|---|---|---|
| `apt` | Debian, Ubuntu, Linux Mint | Works |
| `dnf` 5 | Fedora | Works |
| `dnf` 4 | RHEL and compatible | Not supported yet |
| `pacman` | Arch and derivatives | Planned for 0.4 |

On `dnf` 4 and `pacman` systems KUA shows your system information and says that listing kernels
is not available yet. It never changes anything on them.

Architectures: x86_64, and x86 where the distro still ships a kernel.

Not supported: other package managers, immutable distros, containers and WSL.
Virtual machines work.

> **Warning: boot loaders other than GRUB.** KUA installs and removes kernels, but the scripts of your
> distro add them to the boot menu. With systemd-boot, Limine, rEFInd or another boot loader, check
> that a new kernel is in the menu before you remove an old one, as KUA does not check it yet.
> Choosing the [default kernel](#default-kernel) only works with GRUB on Debian-based systems. If you
> replaced GRUB and its files are still there, KUA can show that option, but it has no effect.

## Download

Get the latest version from the [GitHub Releases page](https://github.com/BeastVoid/kua/releases).
It works on x86_64 systems such as Ubuntu 22.04, Linux Mint 21, Debian 12, Fedora 45 and later
versions.
Versions below 1.0 are pre-releases.

### Package (recommended)

1. Download the file that ends in `.deb`, or in `.rpm` for Fedora.
2. Open it with a double click and install it. If that does not work, or the installer closes
   without installing KUA, open a terminal in the download folder and run
   `sudo apt install ./KUA-*-x86_64.deb`, or `sudo dnf install ./KUA-*-x86_64.rpm` for Fedora.
3. Open KUA from the applications menu.

To update KUA, install the package of the new version in the same way. To remove it, run
`sudo apt remove kua`, or `sudo apt purge kua` to also delete the log of the changes and
[the default kernel](#default-kernel) you chose. On Fedora, run `sudo dnf remove kua`, which keeps
the log in `/var/log/kua`.

### Archive

The `.tar.gz` file has the same programs, to use KUA without installing a package. It needs
`libfontconfig1` (`fontconfig` on Fedora) and `pkexec`, which most desktop systems have.

```sh
tar -xzf KUA-*-x86_64.tar.gz
cd KUA-*-x86_64
sudo sh contrib/install-helper.sh
./kua
```

The second to last command installs [the helper](#the-helper). Without it, KUA shows the kernels
but cannot change them. Install it again after downloading a new version. Do not use this script
if you installed the package, which has its own helper.

To check a download, get its `.sha256` file too and run `sha256sum -c` with the name of that file.

## Default kernel

GRUB normally starts the newest kernel. The `...` button of an installed kernel changes that:

- **Set as default**: this kernel starts from now on, and has the "Default" badge. Kernels that are
  installed later do not start by themselves, also when a system update brings them.
- **Start once**: this kernel starts on the next restart only.
- **Always the newest**: forgets both choices, and the settings of your system count again.

KUA does not remove the default kernel. Choose another one first. If something else removes it,
GRUB starts the newest one, and the badge goes away. The badge only shows what was chosen with KUA,
and not a `GRUB_DEFAULT` that you set yourself, which counts again after "Always the newest".

The choice is in `/etc/default/grub.d/zz-kua.cfg`, and stays if you remove KUA. To undo it by hand:

```sh
sudo rm /etc/default/grub.d/zz-kua.cfg
sudo update-grub
```

To undo "Start once" by hand: `sudo grub-editenv /boot/grub/grubenv unset next_entry`.

This needs a Debian-based system that starts with GRUB, and the button is hidden on others.
"Start once" is refused if GRUB cannot write to the disk of `/boot`, as with LVM, RAID, encryption,
Btrfs or ZFS, because the kernel would then start every time.

## Languages

English and Spanish. KUA follows the system language and uses English for any other one.
To try a translation: `LANGUAGE=es ./target/release/kua`.

To add a language, copy `crates/app/lang/es`, translate the `msgstr` lines of `kua.po` and add
the language code to `TRANSLATIONS` in `crates/app/src/language.rs`.

## Build from source

KUA only builds on Linux.

1. Install Rust 1.96 or newer with [rustup](https://rustup.rs). The Rust packages of many
   distros are older, and cannot build KUA.
2. Install the build dependencies:
   - `apt`: `sudo apt install build-essential pkg-config libfontconfig1-dev`
   - `dnf`: `sudo dnf install gcc pkgconf-pkg-config fontconfig-devel`
   - `pacman`: `sudo pacman -S base-devel fontconfig`
3. In the project folder, run:

```sh
cargo build --release
./target/release/kua
```

Use `./target/release/kua --info` to print the system information without opening a window, and
`./target/release/kua --version` to print the version. Run KUA as a normal user, not as root: it
asks for your password only when a change needs it.

Run the tests with `cargo test --workspace`.

`sh contrib/release/make.sh` builds the release files in an Ubuntu 22.04 container and tests them
in clean Ubuntu 22.04, Debian 12 and Fedora 45 ones. It needs `podman` or `docker`, and writes to
`target/dist`.

### The helper

Changing kernels needs root. KUA does it through `kua-helper`, which asks for your password with
`polkit`, so `pkexec` must be installed (it is on most desktop systems, but maybe not on a
minimal one). It only accepts a fixed set of operations, checks them again with the safety rules
and logs every change to `/var/log/kua/helper.log`. The package includes it. To install it from your
build:

```sh
sudo sh contrib/install-helper.sh
```

Checking a change does not need root: `kua-helper check remove <package>`. The operations are
`install`, `remove`, `set-default` and `start-once` with a package, and `always-newest`.
To remove it again: `sudo sh contrib/install-helper.sh --uninstall`.

With `apt`, installing a kernel runs `apt-get install --no-remove`, so it never removes other
packages. It also installs the packages that the running kernel has, if they are offered for the new
one: extra drivers, headers (which DKMS drivers such as NVIDIA are built with) and modules such as
ZFS.
Kernels from Debian backports get what they need from there too, usually a newer `linux-base`, and
the confirmation lists the installed packages that will be upgraded. The metapackages stay where
they are, so later updates do not come from backports.
Removing one purges the kernel and the packages that belong only to it (its modules and
headers). It is simulated first, and refused if `apt` would remove anything else, such as the
`linux-image-generic` metapackage that depends on the newest kernel. Headers shared by several
flavours stay, and `sudo apt autoremove` removes them when no kernel needs them. Before an
installation, the helper asks `apt` for the download and disk sizes and checks the free space with
them. A change goes on if you close KUA or press Ctrl+C in its terminal, as stopping it halfway can
leave a kernel that does not start.

With `dnf`, KUA lists the normal and the debug kernels of Fedora, and installs and removes all the
packages of a kernel together, with the drivers that `akmods` built for it. Both are simulated
first, and refused if they would remove anything else. `dnf` keeps only three kernels by default
and removes the oldest one when it installs another. KUA turns that off for its own installations,
but the next `dnf upgrade` with a new kernel applies the limit again: to keep more, change
`installonly_limit` in `/etc/dnf/dnf.conf`. Fedora starts the kernel that was installed last, also
if it is an older one. `dnf` does not report a failed initramfs, so KUA checks that the files of
the new kernel are in `/boot`. A change also discards an update that waits for the next restart.

What the package manager printed in the last change is in `~/.local/state/kua/last-change.log`.

Only root can read the log of the helper. Each change writes a `start` line before it is made, and
an `end` line with the result after it. If the `start` line cannot be written, the change does not
happen. When the log reaches 1 MiB it becomes `helper.log.1` and a new one starts, so it never
takes more than 2 MiB.

## Testing

KUA is tested on four virtual machines, which cover each package manager it will support:

| Package manager | OS | Desktop | Tested |
|---|---|---|---|
| `apt` | Xubuntu 26.10 | Xfce | Everything, including real kernel installs and removals |
| `apt` | LMDE 7 (Debian 13) | Cinnamon | Everything, including real kernel installs and removals |
| `dnf` | Fedora 45 Workstation | GNOME | Everything, including real kernel installs and removals |
| `pacman` | CachyOS (Arch-based) | KDE Plasma | System detection and the window |

CachyOS gets the same tests before 0.4 is released.

## Roadmap

| Version | Content | Status |
|---|---|---|
| 0.1 | Project setup and system detection | Done |
| 0.2 | Read-only graphical interface | Done |
| 0.3 | Install and remove kernels with `apt` | Done |
| 0.4 | `dnf` and `pacman` support, default kernel with GRUB | Planned |
| 0.5 | Default kernel with systemd-boot, Limine and rEFInd, driver checks, modules | Planned |
| 0.6 | RC/beta kernels and alternative sources (off by default) | Planned |
| 1.0 | AppImage release | Planned |
| 1.1 | Custom patches (off by default) | Planned |
| 1.2 | Custom sources (off by default) | Planned |

## Contributing

Issues, questions and suggestions are welcome.

## License

[GPL-3.0-or-later](LICENSE).
