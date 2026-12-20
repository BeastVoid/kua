use std::path::Path;

fn main() {
    let system = kua_core::detect(Path::new("/"));

    println!("KUA {}", env!("CARGO_PKG_VERSION"));
    println!("Distro:       {}", system.os.pretty_name);
    println!("Kernel:       {}", system.kernel);
    println!("Architecture: {}", system.arch);
    match system.support {
        Ok(family) => println!("Supported:    yes ({family})"),
        Err(reason) => println!("Supported:    no, {reason}"),
    }
}
