//! The native `molt` command.
//!
//! In a release bundle it runs the bundle's single Python bootstrap. Installed
//! into a Python environment (the developer checkout's editable install, a
//! platform wheel) it runs that environment's interpreter on `molt.cli`. An
//! unchanged `molt build` answers from its build record before launching the
//! compiler. Release bundles first admit their dependency environment (HF-250).

use std::env;
use std::ffi::OsString;

#[cfg(windows)]
mod console {
    use std::io;

    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "SetConsoleCtrlHandler"]
        fn set_console_ctrl_handler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    // Console control events are delivered to both launcher and child. The
    // child owns interruption semantics; the launcher must remain to wait and
    // return its actual exit status. Custom handlers are not inherited by the
    // spawned Python process.
    unsafe extern "system" fn retain_parent_for_child(event: u32) -> i32 {
        if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            1
        } else {
            0
        }
    }

    pub fn retain_parent_for_interrupts() -> io::Result<()> {
        if unsafe { set_console_ctrl_handler(Some(retain_parent_for_child), 1) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    #[cfg(windows)]
    if let Err(error) = console::retain_parent_for_interrupts() {
        eprintln!("molt: {error}");
        std::process::exit(1);
    }
    match molt_launcher::launch::run(args) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("molt: {error}");
            std::process::exit(1);
        }
    }
}
