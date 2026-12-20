# KUA: Kernel Upgrade App

A simple app to update or change the Linux kernel, written in Rust.

> **Status: early development (0.1).** KUA only detects your system for now.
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

No releases yet. They will be published on the GitHub Releases page starting with 1.0.

## Build from source

1. Install Rust with [rustup](https://rustup.rs).
2. Install a C linker:
   - `apt`: `sudo apt install build-essential`
   - `dnf`: `sudo dnf install gcc`
   - `pacman`: `sudo pacman -S base-devel`
3. In the project folder, run:

```sh
cargo build --release
./target/release/kua
```

Run the tests with `cargo test --workspace`.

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
