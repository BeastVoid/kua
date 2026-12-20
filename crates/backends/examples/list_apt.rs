//! Prints the kernels of an `apt` system: `cargo run -p kua-backends --example list_apt`.

use std::path::Path;

use kua_backends::AptBackend;
use kua_core::{Backend, BackendError};

fn main() -> Result<(), BackendError> {
    let release = kua_core::detect(Path::new("/")).kernel;
    let backend: AptBackend = AptBackend::default();

    for (title, kernels) in [
        ("Installed", backend.installed()?),
        ("Available", backend.available()?),
    ] {
        println!("{title} ({})", kernels.len());
        for kernel in kernels {
            let running = if backend.is_running(&kernel, &release) {
                "  (running)"
            } else {
                ""
            };
            println!("  {}  [{}]{running}", kernel.version, kernel.package);
        }
    }
    Ok(())
}
