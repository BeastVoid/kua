//! Asks `kua-helper` about a change, or makes it, through the client the app uses:
//! `cargo run -p kua-backends --example kernel_change -- <check|run> <install|remove> <package>`.
//!
//! `check` needs no password. `run` asks for one with `pkexec`.

use std::process::ExitCode;

use kua_backends::{Canceller, HelperClient};
use kua_core::protocol::{Action, Message};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [mode, action, package] = &args[..] else {
        eprintln!("usage: kernel_change <check|run> <install|remove> <package>");
        return ExitCode::from(2);
    };
    let Ok(action) = action.parse::<Action>() else {
        eprintln!("the action must be install or remove");
        return ExitCode::from(2);
    };

    let client = HelperClient::default();
    let mut show = |message: &Message| println!("  {message}");
    let outcome = match mode.as_str() {
        "check" => client.check(action, package, &mut show),
        "run" => client.execute(action, package, &Canceller::default(), &mut show),
        _ => {
            eprintln!("the mode must be check or run");
            return ExitCode::from(2);
        }
    };
    println!("outcome: {outcome:?}");
    ExitCode::SUCCESS
}
