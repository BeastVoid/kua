//! Shows what the safety checks say about every change on an `apt` system:
//! `cargo run -p kua-backends --example check_apt`.

use std::path::Path;

use kua_backends::{disk_space, AptBackend, SystemRunner};
use kua_core::{check, Backend, BackendError, Facts, Operation, Report};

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
        disk: disk_space(&SystemRunner).ok(),
    };
    println!("Disk: {:?}", facts.disk);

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
