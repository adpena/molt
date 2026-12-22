//! CPython 3.13's `PyConfig.cpu_count`: the `PYTHON_CPU_COUNT` override that
//! `os.cpu_count` answers with and `sys._get_cpu_count_config` reports.
//!
//! The `sys` initializer resolves it once, so a later change of the
//! environment has no effect, as in CPython. Targets before 3.13 never resolve
//! it and keep the unset value.

use std::sync::atomic::{AtomicI32, Ordering};

const UNSET: i32 = -1;

static CPU_COUNT: AtomicI32 = AtomicI32::new(UNSET);

/// The configured count, or -1 when nothing overrides the host's count.
pub fn cpu_count_config() -> i32 {
    CPU_COUNT.load(Ordering::Relaxed)
}

/// Read `PYTHON_CPU_COUNT`. An invalid value ends the process, as CPython's
/// `config_init_cpu_count` does.
pub fn resolve_cpu_count_config() {
    let count = match std::env::var_os("PYTHON_CPU_COUNT") {
        None => UNSET,
        Some(value) if value.is_empty() || value == "default" => UNSET,
        Some(value) => match value.to_str().and_then(parse_positive_c_int) {
            Some(count) => count,
            None => {
                eprintln!(
                    "Fatal Python error: config_init_cpu_count: -X cpu_count=n option: n is missing or an invalid number, n must be greater than 0"
                );
                eprintln!("Python runtime state: preinitialized");
                std::process::exit(1);
            }
        },
    };
    CPU_COUNT.store(count, Ordering::Relaxed);
}

/// `strtol` in base 10: leading C whitespace and one sign, nothing after the
/// digits, and a result that fits a C int.
fn parse_positive_c_int(value: &str) -> Option<i32> {
    value
        .trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
        .parse::<i32>()
        .ok()
        .filter(|count| *count >= 1)
}
