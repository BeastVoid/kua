//! Shows what the safety checks say about every change on an `apt` system:
//! `cargo run -p kua-backends --example check_apt`.

use std::path::Path;

use kua_backends::{boot_files, disk_space, AptBackend, SystemRunner};
use kua_core::{
    boot_estimate, check, Backend, BackendError, Facts, Operation, Report, USR_SPACE, VAR_SPACE,
};

fn print(action: &str, name: &str, report: &Report) {
    let verdict = if report.is_allowed() {
        "allowed"
    } else {
        "BLOCKED"
    };
    println!("{action} {name}: {verdict}");
    for problem in &report.blocks {
        println!("    blocks: {problem}");
    }
    for problem in &report.warnings {
        println!("    warns:  {problem}");
    }
}

fn main() -> Result<(), BackendError> {
    let backend: AptBackend = AptBackend::default();
    let facts = Facts {
        running_release: kua_core::detect(Path::new("/")).kernel,
        installed: backend.installed()?,
        disk: disk_space(&SystemRunner::default()).ok(),
        boot_files: boot_files(Path::new("/boot")),
        install_size: None,
    };
    match &facts.disk {
        Some(disk) => {
            for space in &disk.areas {
                println!(
                    "{:?} is on {}: {} bytes free",
                    space.area, space.mount_point, space.free
                );
            }
        }
        None => println!("Disk: unknown"),
    }
    let needed = boot_estimate(&facts.boot_files, &facts.running_release);
    println!(
        "Needed: /boot {} MiB, /usr {} MiB, /var {} MiB",
        needed >> 20,
        USR_SPACE >> 20,
        VAR_SPACE >> 20
    );

    for kernel in &facts.installed {
        let report = check(&backend, &facts, Operation::Remove(kernel));
        print("remove", &kernel.package, &report);
    }
    // The newest of each flavour is enough to show the behaviour.
    for kernel in backend.available()?.iter().take(4) {
        let report = check(&backend, &facts, Operation::Install(kernel));
        print("install", &kernel.package, &report);
    }
    Ok(())
}
