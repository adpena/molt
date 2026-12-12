use std::fmt::Write as _;
use std::path::PathBuf;

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_HOST_PROCESS");

fn main() {
    println!("cargo:rerun-if-env-changed=MOLT_CARGO_INPUT_MOLT_HOST_PROCESS");
    println!("cargo:rerun-if-changed=src/process_table/darwin.c");
    println!("cargo:rerun-if-changed=../../src/molt/host_process_policy.json");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let directory = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
        let policy: serde_json::Value =
            serde_json::from_str(include_str!("../../src/molt/host_process_policy.json"))
                .expect("host process policy");
        let darwin = &policy["darwin_abi"];
        let mut header = String::new();
        for group in ["kinfo", "task"] {
            for (name, value) in darwin[group].as_object().expect("Darwin process ABI group") {
                let name = format!("MOLT_{group}_{name}").to_ascii_uppercase();
                writeln!(
                    &mut header,
                    "#define {name} {}",
                    value.as_u64().expect("ABI size or offset")
                )
                .expect("write header");
            }
        }
        for (name, value) in darwin["vm"]["fields"]
            .as_object()
            .expect("Darwin VM ABI fields")
        {
            writeln!(
                &mut header,
                "MOLT_ASSERT_VM({name}, {}, {});",
                value["offset"], value["bytes"]
            )
            .expect("write header");
        }
        writeln!(&mut header, "#define MOLT_VM_SIZE {}", darwin["vm"]["size"])
            .expect("write header");
        std::fs::write(directory.join("molt_darwin_abi.h"), header)
            .expect("write host process ABI assertions");
        cc::Build::new()
            .include(directory)
            .file("src/process_table/darwin.c")
            .compile("molt_darwin_process_table");
    }
}
