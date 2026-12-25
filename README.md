# KUA: Kernel Upgrade App

A simple app to update or change the Linux kernel, written in Rust.

> **Status: early development.** KUA only works on Debian-based systems (`apt`: Debian,
> Ubuntu, Linux Mint) for now. The app lists your kernels. The part that installs and removes
> them is finished and tested, but the screens to use it are not, so the app itself does not
> change anything yet. Fedora and Arch support is planned for 0.4.

## Supported systems

| Package manager | Examples | Status |
|---|---|---|
| `apt` | Debian, Ubuntu, Linux Mint | Works |
| `dnf` | Fedora, RHEL and compatible | Planned for 0.4 |
| `pacman` | Arch and derivatives | Planned for 0.4 |

On `dnf` and `pacman` systems KUA shows your system information and says that listing kernels
is not available yet. It never changes anything on them.

Architectures: x86_64, and x86 where the distro still ships a kernel.

Not supported: other package managers, immutable distros, containers and WSL.
Virtual machines work.

## Download

There is no release yet. They start with 0.3.0, so until then, build from source.
Later, get the latest version from the [GitHub Releases page](https://github.com/BeastVoid/kua/releases).
Versions below 1.0 are pre-releases.

```sh
sha256sum -c KUA-*-x86_64.tar.gz.sha256
tar -xzf KUA-*-x86_64.tar.gz
cd KUA-*-x86_64
sudo sh contrib/install-helper.sh
./kua
```

The archive is for x86_64 systems with glibc 2.35 or newer, such as Ubuntu 22.04, Debian 12 and
later versions. It needs `libfontconfig1` and `pkexec`, which most desktop systems have. The
second to last command installs [the helper](#the-helper). Without it, KUA shows the kernels but
cannot change them. Install it again after downloading a new version.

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

`sh contrib/release/make.sh` builds the release archive in an Ubuntu 22.04 container and tests it
in clean Ubuntu 22.04 and Debian 12 ones. It needs `podman` or `docker`, and writes to `target/dist`.

### The helper

Changing kernels needs root. KUA does it through `kua-helper`, which asks for your password with
`polkit`, so `pkexec` must be installed (it is on most desktop systems, but maybe not on a
minimal one). It only accepts a fixed set of operations, checks them again with the safety rules
and logs every change to `/var/log/kua/helper.log`. To install it from your build:

```sh
sudo sh contrib/install-helper.sh
```

Checking a change does not need root: `kua-helper check remove <package>`.
To remove it again: `sudo sh contrib/install-helper.sh --uninstall`.

Installing a kernel runs `apt-get install --no-remove`, so it never removes other packages. It
also installs the packages that the running kernel has, if they are offered for the new one: extra
drivers, headers (which DKMS drivers such as NVIDIA are built with) and modules such as ZFS.
Removing one purges the kernel and the packages that belong only to it (its modules and
headers). It is simulated first, and refused if `apt` would remove anything else, such as the
`linux-image-generic` metapackage that depends on the newest kernel. Headers shared by several
flavours stay, and `sudo apt autoremove` removes them when no kernel needs them. Before an
installation, the helper asks `apt` for the download and disk sizes and checks the free space with
them. A change goes on if you close KUA or press Ctrl+C in its terminal, as stopping it halfway can
leave a kernel that does not start.

What `apt` printed in the last change is in `~/.local/state/kua/last-change.log`.

Only root can read the log of the helper. Each change writes a `start` line before it is made, and
an `end` line with the result after it. If the `start` line cannot be written, the change does not
happen. When the log reaches 1 MiB it becomes `helper.log.1` and a new one starts, so it never
takes more than 2 MiB.

## Testing

KUA is tested on three virtual machines, one for each package manager it will support:

| Package manager | OS | Desktop | Tested |
|---|---|---|---|
| `apt` | Xubuntu 26.10 | Xfce | Everything, including real kernel installs and removals |
| `dnf` | Fedora 45 Workstation | GNOME | System detection and the window |
| `pacman` | CachyOS (Arch-based) | KDE Plasma | System detection and the window |

Fedora and CachyOS get the same tests as Xubuntu once their support is added in 0.4.

## Roadmap

| Version | Content | Status |
|---|---|---|
| 0.1 | Project setup and system detection | Done |
| 0.2 | Read-only graphical interface | Done |
| 0.3 | Install and remove kernels with `apt` | In progress |
| 0.4 | `dnf` and `pacman` support | Planned |
| 0.5 | Default boot entry, driver checks, modules | Planned |
| 0.6 | RC/beta kernels and alternative sources (off by default) | Planned |
| 1.0 | AppImage release | Planned |
| 1.1 | Custom patches (off by default) | Planned |
| 1.2 | Custom sources (off by default) | Planned |

## Contributing

Issues and pull requests are welcome. Open pull requests against the `develop` branch. Before a
pull request, run:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs the same checks, and also `cargo audit` for known vulnerabilities in the dependencies.

## License

[GPL-3.0-or-later](LICENSE).
