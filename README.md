# KUA: Kernel Upgrade App

**English** | [Español](README.es.md)

A simple app to update or change the Linux kernel, written in Rust.

![KUA with the kernels that can be installed](assets/screenshot.png)

> **Status: early development.** KUA lists, installs and removes kernels on Debian-based systems
> (`apt`: Debian, Ubuntu, Linux Mint), on Fedora and Nobara (`dnf` 5) and on Arch and its derivatives
> (`pacman`). If the system starts with GRUB, systemd-boot or Limine, it also chooses which kernel
> starts.
> Keep a kernel that you know works, so you can start it from the boot menu if a new one fails.

## Supported systems

| Package manager | Examples | Status |
|---|---|---|
| `apt` | Debian, Ubuntu, Linux Mint | Works |
| `dnf` 5 | Fedora, Nobara | Works |
| `dnf` 4 | RHEL and compatible | Not supported yet |
| `pacman` | CachyOS, or Arch and derivatives | Works |

On `dnf` 4 systems KUA shows your system information and says that listing kernels is not
available yet. It never changes anything on them.

Architectures: x86_64, and x86 where the distro still ships a kernel.

Not supported: other package managers, immutable distros, containers and WSL.
Virtual machines work.

> **Warning: boot loaders.** KUA installs and removes kernels, but the scripts of your
> distro add them to the boot menu. With systemd-boot, Limine, rEFInd or another boot loader, check
> that a new kernel is in the menu before you remove an old one. KUA checks it with systemd-boot, and
> with `pacman` also for GRUB and Limine, and tells you after a change if the menu is not right.
> Choosing the [default kernel](#default-kernel) only works with GRUB, systemd-boot and Limine.
> KUA shows which boot loader started the system, or "Unknown" if it is not sure.

## Download

Get the latest version from the [GitHub Releases page](https://github.com/BeastVoid/kua/releases).
It works on x86_64 systems such as Ubuntu 22.04, Linux Mint 21, Debian 12, Fedora 45, Nobara 44 and
later versions.

### Package (recommended)

1. Download the file that ends in `.deb`, or in `.rpm` for Fedora and Nobara.
2. Open it with a double click and install it. If that does not work, or the installer closes
   without installing KUA, open a terminal in the download folder and run
   `sudo apt install ./KUA-*-x86_64.deb`, or `sudo dnf install ./KUA-*-x86_64.rpm` for Fedora.
3. Open KUA from the applications menu.

To update KUA, install the package of the new version in the same way. To remove it, run
`sudo apt remove kua`, or `sudo apt purge kua` to also delete the log of the changes and
[the default kernel](#default-kernel) you chose. On Fedora, run `sudo dnf remove kua`, which keeps
the log in `/var/log/kua`.

### Arch and derivatives

> **Warning: KUA is not in the AUR.** A package with its name there is not made by this project, so do
> not install it.

Build the package from this repository. Run as a normal user:

```sh
sudo pacman -S --needed base-devel git
git clone --depth 1 https://github.com/BeastVoid/kua.git
cd kua/contrib/release/arch
makepkg -si
```

It compiles the latest version of KUA, which takes some minutes. To update KUA, delete the `kua` folder
and do the same again. To remove it: `sudo pacman -R kua`.

If `pacman` says that `kua-helper` exists in the filesystem, you installed it before from the archive:
remove that one first with `sudo sh contrib/install-helper.sh --uninstall`.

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

GRUB normally starts the newest kernel. On Arch it can also be another one, as it sorts them by name.
The `...` button of an installed kernel changes that:

- **Set as default**: this kernel starts from now on, and has the "Default" badge. Kernels that are
  installed later do not start by themselves, also when a system update brings them.
- **Start once**: this kernel starts on the next restart only.
- **Always the newest**: forgets both choices, and the settings of your system count again.

KUA does not remove the default kernel. Choose another one first. If something else removes it,
GRUB starts the newest one, and the badge goes away. The badge only shows what was chosen with KUA,
and not a `GRUB_DEFAULT` that you set yourself, which counts again after "Always the newest".

The choice stays if you remove KUA. To undo it by hand:

- Debian-based: `sudo rm /etc/default/grub.d/zz-kua.cfg`, and then `sudo update-grub`.
- Arch-based: delete the same file, and then run `sudo grub-mkconfig -o /boot/grub/grub.cfg`.
- Fedora and Nobara: `sudo rm /etc/kernel/install.d/96-kua-default.install`. The next kernel that is
  installed starts by default again. That file is a small script, which puts your choice back after each
  kernel that is installed.

To undo "Start once" by hand: `sudo grub-editenv /boot/grub/grubenv unset next_entry`, or
`sudo grub2-editenv - unset next_entry` on Fedora and Nobara.

On Arch, each choice makes the boot menu again, as the "Update the boot menu" button does.

On Nobara, its updater chooses the new kernel after each kernel update, so choose yours again then. KUA
changes nothing while an update waits for its first restart, or while Nobara starts its kernel for Easy
Anti-Cheat by itself.

This needs a system that starts with GRUB, systemd-boot or Limine, and the button is hidden on others.
"Start once" is refused if GRUB cannot write to the disk of `/boot`, as with LVM, RAID, encryption,
Btrfs or ZFS, because the kernel would then start every time.

### With systemd-boot

KUA saves the choice with `bootctl`, in the memory of UEFI, and writes no files. The badge also shows a
default that you set yourself with `bootctl set-default`. If the entry of the chosen kernel is gone, the
settings of systemd-boot count again. To undo the choices by hand: `sudo bootctl set-default ""` and
`sudo bootctl set-oneshot ""`.

- On Arch-based systems whose menu entries have the version in their name, as on EndeavourOS, an update
  of the chosen kernel makes a new entry. Set it as default again then.
- Pop!_OS keeps only the two newest kernels in its boot menu. KUA can start either of them once, but not by
  default, as the entries change with each installation. An older kernel can be installed, but it
  cannot start while two newer ones are installed. KUA updates that menu after it removes a kernel.

### With Limine

KUA changes the `default_entry` line of `limine.conf` to the path of the entry, such as
`CachyOS/linux-cachyos-lts`, which stays right when other kernels come and go. A comment above it keeps
the line that was there before, and "Always the newest" puts that one back. To undo it by hand, delete
both lines and write the old one again. If the entry of the chosen kernel is gone, Limine shows its
menu and waits for you to choose.

If your system enrolls the hash of `limine.conf` in Limine, as CachyOS can, KUA runs
`limine-enroll-config` after each change. "Start once" needs a computer that starts with UEFI, and
is refused with BIOS.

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
`install`, `remove`, `set-default` and `start-once` with a package, and `always-newest` and
`update-menu` without one.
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
them. Once a change starts, it goes on if you close KUA or press Ctrl+C in its terminal, as stopping it
halfway can leave a kernel that does not start.

An installation has two steps. First everything is downloaded, which changes nothing, so you can
cancel it, and a connection that fails or stops does no harm. Closing KUA cancels it too. Then KUA installs what was downloaded,
and that cannot be cancelled. The package manager checks the packages: `apt` with the hashes of its
signed lists, `dnf` and `pacman` with the signature of each package. KUA never turns that off. A
download without a connection can take minutes to give up, as `dnf` tries every mirror.

With `dnf`, KUA lists the normal and the debug kernels of Fedora, and installs and removes all the
packages of a kernel together, with the drivers that `akmods` built for it. Both are simulated
first, and refused if they would remove anything else. `dnf` keeps only three kernels by default
and removes the oldest one when it installs another. KUA turns that off for its own installations,
but the next `dnf upgrade` with a new kernel applies the limit again: to keep more, change
`installonly_limit` in `/etc/dnf/dnf.conf`. Fedora starts the kernel that was installed last, also
if it is an older one, unless you choose a [default kernel](#default-kernel). `dnf` does not report a failed initramfs, so KUA checks that the files of
the new kernel are in `/boot`. A change also discards an update that waits for the next restart.

On Nobara, KUA does not list or change the `kernel-eac` kernels, made for games with Easy
Anti-Cheat. Nobara updates them, and can choose them to start by default.

All the installed kernels share one `kernel-devel-matched` package, which brings the headers of each new
kernel. When KUA removes the kernel of its version, it changes the package to the one of another
installed kernel, which is a small download.

With `pacman`, each flavour is one package, such as `linux-lts` or `linux-zen`, and only one version
of it can be installed. So KUA installs flavours that you do not have yet, with the headers and
drivers that the running kernel has, if they are offered. It never upgrades a kernel, as Arch only
supports upgrading the whole system: do that with `sudo pacman -Syu`.

- The kernels come from the package lists of your last update, which KUA does not refresh. If a
  download is not found, or KUA says that a kernel cannot be installed, update the system first.
- An installation is refused if it would upgrade other installed packages, and `pacman` gives up if
  it would have to remove one. A removal is refused if another package needs the kernel.
- After an upgrade, the running kernel is still the old one until you restart. KUA shows its package
  with the new version, and does not remove it.
- `pacman` does not report a failed initramfs or boot menu, so KUA checks the files of the kernel and
  the menu. With GRUB, Arch does not update the menu by itself, and it can still start a
  kernel that you removed. KUA tells you after the change, and its "Update the boot menu" button,
  which is also below the installed kernels, makes the menu again. Changes made by hand in that file are
  lost, and the menu that had them is kept as `/boot/grub/grub.cfg.kua-old`. To do it yourself:
  `sudo grub-mkconfig -o /boot/grub/grub.cfg`.
- Drivers that are not named after the kernel, such as `nvidia-open`, are not installed for the new
  one. Use the `-dkms` package of the driver, with the headers of each kernel.
- If `pacman` was stopped halfway, it leaves the file `/var/lib/pacman/db.lck`, and every change
  fails. KUA never deletes it: do it yourself if no other `pacman` is running.

What the package manager printed in the last change is in `~/.local/state/kua/last-change.log`.
If the check before a change fails, the reason is in `last-check.log`, in the same folder.

Only root can read the log of the helper. Each change writes a `start` line before it is made, and
an `end` line with the result after it. If the `start` line cannot be written, the change does not
happen. When the log reaches 1 MiB it becomes `helper.log.1` and a new one starts, so it never
takes more than 2 MiB.

## Testing

KUA is tested on six virtual machines, which cover each package manager it supports:

| Package manager | OS | Desktop | Tested |
|---|---|---|---|
| `apt` | Xubuntu 26.10 | Xfce | Everything, including real kernel installs and removals |
| `apt` | LMDE 7 (Debian 13) | Cinnamon | Everything, including real kernel installs and removals |
| `dnf` | Fedora 45 Workstation | GNOME | Everything, including real kernel installs and removals |
| `dnf` | Nobara 44 (Fedora-based) | KDE Plasma | Everything, including real kernel installs and removals |
| `pacman` | CachyOS (Arch-based) | KDE Plasma | Everything, including real kernel installs and removals |
| `pacman` | EndeavourOS (Arch-based), with GRUB and `dracut` | GNOME | Everything, including real kernel installs and removals |

## Roadmap

| Version | Content | Status |
|---|---|---|
| 0.1 | Project setup and system detection | Done |
| 0.2 | Read-only graphical interface | Done |
| 0.3 | Install and remove kernels with `apt` | Done |
| 0.4 | `dnf` and `pacman` support, default kernel with GRUB | Done |
| 0.5 | Default kernel with systemd-boot, Limine and rEFInd, driver checks, modules | Planned |
| 0.6 | RC/beta kernels and alternative sources (off by default) | Planned |
| 1.0 | AppImage release | Planned |
| 1.1 | Custom patches (off by default) | Planned |
| 1.2 | Custom sources (off by default) | Planned |

## Contributing

Issues, questions and suggestions are welcome.

## License

[GPL-3.0-or-later](LICENSE).
