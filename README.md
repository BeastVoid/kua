# KUA: Kernel Upgrade App

A simple app to update or change the Linux kernel, written in Rust.

> **Status: early development.** KUA only shows information about your system for now.
> It does not install, remove or change anything.

## Supported systems

| Package manager | Examples |
|---|---|
| `apt` | Debian, Ubuntu, Linux Mint |
| `dnf` | Fedora, RHEL and compatible |
| `pacman` | Arch and derivatives |

Architectures: x86_64, and x86 where the distro still ships a kernel.

Not supported: other package managers, immutable distros, containers and WSL.
Virtual machines work.

## Download

Releases start with 0.3.0. Until then, build from source.
Get the latest version from the [GitHub Releases page](https://github.com/BeastVoid/kua/releases).
Versions below 1.0 are pre-releases.

```sh
tar -xzf KUA-*-x86_64.tar.gz
./kua
```

## Languages

English and Spanish. KUA follows the system language and uses English for any other one.
To try a translation: `LANGUAGE=es ./target/release/kua`.

To add a language, copy `crates/app/lang/es`, translate the `msgstr` lines of `kua.po` and add
the language code to `TRANSLATIONS` in `crates/app/src/language.rs`.

## Build from source

1. Install Rust with [rustup](https://rustup.rs).
2. Install the build dependencies:
   - `apt`: `sudo apt install build-essential pkg-config libfontconfig1-dev`
   - `dnf`: `sudo dnf install gcc pkgconf-pkg-config fontconfig-devel`
   - `pacman`: `sudo pacman -S base-devel fontconfig`
3. In the project folder, run:

```sh
cargo build --release
./target/release/kua
```

Use `./target/release/kua --info` to print the system information without opening a window.

Run the tests with `cargo test --workspace`.

### The helper

Changing kernels needs root. KUA does it through `kua-helper`, which asks for your password with
`polkit`. It only accepts a fixed set of operations, checks them again with the safety rules and
logs every change to `/var/log/kua/helper.log`. To install it from your build:

```sh
sudo contrib/install-helper.sh
```

Checking a change does not need root: `kua-helper check remove <package>`.
To remove it again: `sudo contrib/install-helper.sh --uninstall`.

The log can only be read by root. Each change writes a `start` line before it is made, and an
`end` line with the result after it. If the `start` line cannot be written, the change does not
happen. When the log reaches 1 MiB it becomes `helper.log.1` and a new one starts, so it never
takes more than 2 MiB. Right before a change the helper reads the system again, and refuses the
change if it is no longer allowed.

## Testing

KUA is tested on three virtual machines, one for each supported package manager:

| Package manager | OS | Desktop |
|---|---|---|
| `apt` | Xubuntu 26.10 | Xfce |
| `dnf` | Fedora 45 Workstation | GNOME |
| `pacman` | CachyOS (Arch-based) | KDE Plasma |

## Roadmap

| Version | Content |
|---|---|
| 0.1 | Project setup and system detection |
| 0.2 | Read-only graphical interface |
| 0.3 | Install and remove kernels with `apt` |
| 0.4 | `dnf` and `pacman` support |
| 0.5 | Default boot entry, driver checks, modules |
| 0.6 | RC/beta kernels and alternative sources (off by default) |
| 1.0 | AppImage release |
| 1.1 | Custom patches (off by default) |
| 1.2 | Custom sources (off by default) |

## Contributing

Issues and pull requests are welcome. Before a pull request, run:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

[GPL-3.0-or-later](LICENSE).
