//! Compiles the vendored mldsa-native (`csrc/`, see README.md) as one translation unit:
//! verification only, ML-DSA-87 only, portable C, one matrix entry in memory at a time.

use std::{env, process};

fn main() {
    println!("cargo:rerun-if-changed=csrc");
    println!("cargo:rerun-if-changed=freestanding");
    let target = env::var("TARGET").unwrap();
    // cc reports only the variables it reads, and it reads none for a compiler set here.
    for tool in ["CC", "AR"] {
        for name in overrides(tool, &target) {
            println!("cargo:rerun-if-env-changed={name}");
        }
    }
    println!("cargo:rerun-if-env-changed=PATH");
    let mut cc = cc::Build::new();
    cc.file("csrc/mldsa/mldsa_native.c")
        .include("csrc/mldsa")
        .define("MLD_CONFIG_PARAMETER_SET", "87")
        .define("MLD_CONFIG_NAMESPACE_PREFIX", "MLDSA87_VERIFY")
        .define("MLD_CONFIG_REDUCE_RAM", None)
        .define("MLD_CONFIG_NO_KEYPAIR_API", None)
        .define("MLD_CONFIG_NO_SIGN_API", None)
        .define("MLD_CONFIG_NO_RANDOMIZED_API", None)
        .define("MLD_CONFIG_INTERNAL_API_QUALIFIER", "static")
        .std("c99")
        .warnings(false);

    let bare_metal = target
        .strip_suffix("-none-elf")
        .and_then(|t| t.split_once('-'));
    let mut hint = "Install a C compiler (Debian and Ubuntu: `apt install gcc`)".to_string();
    match bare_metal {
        // cc does not know these triples. The compiler is also the firmware's linker.
        Some(("xtensa", chip)) => {
            let gcc = format!("xtensa-{chip}-elf-gcc");
            if !overridden("CC", &target) {
                cc.compiler(&gcc);
            }
            if !overridden("AR", &target) {
                cc.archiver(format!("xtensa-{chip}-elf-ar"));
            }
            cc.flag("-mlongcalls");
            hint = format!(
                "Run `source ~/export-esp.sh` to put `{gcc}` on the PATH (espup installs both)"
            );
        }
        // Any RISC-V GCC will do, also one without a C library.
        Some((arch, _)) if arch.starts_with("riscv") => {
            cc.include("freestanding")
                .flag("-ffreestanding")
                .flag("-fbuiltin");
            hint = "Install a RISC-V C compiler (Debian and Ubuntu: `apt install gcc-riscv64-unknown-elf`)".into();
        }
        _ => {}
    }

    // Without this check a missing compiler shows up as a page of build script output.
    let found = cc.try_get_compiler().is_ok_and(|c| {
        // Only whether it starts matters: not every compiler knows --version.
        process::Command::new(c.path())
            .arg("--version")
            .output()
            .is_ok()
    });
    if !found {
        eprintln!(
            "\nmldsa87-verify needs a C compiler for {target}, and found none.\n{hint},\n\
             or name one in CC_{}.\n",
            target.replace('-', "_")
        );
        process::exit(1);
    }
    cc.compile("mldsa87_verify");
}

/// Whether the user chose this tool.
fn overridden(tool: &str, target: &str) -> bool {
    overrides(tool, target)
        .iter()
        .any(|name| env::var_os(name).is_some())
}

/// The variables in which cc looks for a tool for `target`.
fn overrides(tool: &str, target: &str) -> [String; 2] {
    [target.to_string(), target.replace('-', "_")].map(|t| format!("{tool}_{t}"))
}
