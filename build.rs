/*
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */

//! Build script for the hexagon target.
//!
//! It assembles the monitor's `.S` files with clang and links the objects
//! in. Rust's `asm!` and `global_asm!` are not stable on Hexagon, so none
//! of the monitor's assembly goes through them. Set `CLANG` to the clang to
//! use; it defaults to `clang` on `PATH`.
//!
//! It also links `libclang_rt.builtins.a` for the hexagon target. The
//! hexagon calling convention uses compiler builtins for callee-saved
//! register save/restore sequences. These live in `libclang_rt.builtins.a`
//! from the Hexagon toolchain.
//!
//! Set `HEXAGON_CLANG_RT` to the path of `libclang_rt.builtins.a`, or
//! ensure `hexagon-unknown-none-elf-ld.lld` can find it via library path.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The assembly sources, relative to the package root.
const ASM_SOURCES: &[&str] = &[
    "src/entry.S",
    "src/context.S",
    "src/arch.S",
    "src/semihosting.S",
];

/// Used when the rustflags do not name a `target-cpu`.
const DEFAULT_CPU: &str = "hexagonv68";

/// The `target-cpu` Rust is compiling for, so that the assembly is built
/// for the same core.
fn target_cpu() -> String {
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let mut cpu = None;
    let mut args = flags.split('\x1f');
    while let Some(arg) = args.next() {
        let value = match arg {
            "-C" => args.next().unwrap_or(""),
            _ => arg.strip_prefix("-C").unwrap_or(""),
        };
        if let Some(c) = value.strip_prefix("target-cpu=") {
            cpu = Some(c.to_string());
        }
    }
    cpu.unwrap_or_else(|| DEFAULT_CPU.to_string())
}

fn assemble(clang: &str, cpu: &str, src: &str, out_dir: &Path) -> PathBuf {
    let obj = out_dir.join(
        Path::new(src)
            .with_extension("o")
            .file_name()
            .expect("source has a file name"),
    );
    // `-x assembler` assembles the file as it is, without the C
    // preprocessor, which would treat `#` in Hexagon operands as its own.
    let status = Command::new(clang)
        .args(["--target=hexagon-unknown-none-elf", "-x", "assembler", "-c"])
        .arg(format!("-mcpu={cpu}"))
        .arg("-o")
        .arg(&obj)
        .arg(src)
        .status()
        .unwrap_or_else(|e| {
            panic!("cannot run `{clang}` to assemble {src}: {e} (set CLANG to a Hexagon clang)")
        });
    assert!(status.success(), "`{clang}` failed to assemble {src}");
    obj
}

fn main() {
    println!("cargo:rerun-if-env-changed=MINIVM_LOAD_ADDR");
    println!("cargo:rerun-if-env-changed=CLANG");
    println!("cargo:rerun-if-env-changed=HEXAGON_CLANG_RT");

    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("hexagon") {
        return;
    }

    let clang = std::env::var("CLANG").unwrap_or_else(|_| "clang".to_string());
    let cpu = target_cpu();
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));

    for src in ASM_SOURCES {
        println!("cargo:rerun-if-changed={src}");
        let obj = assemble(&clang, &cpu, src, &out_dir);
        println!("cargo:rustc-link-arg={}", obj.display());
    }

    if let Ok(path) = std::env::var("HEXAGON_CLANG_RT") {
        println!("cargo:rustc-link-arg={path}");
    }

    if let Ok(addr) = std::env::var("MINIVM_LOAD_ADDR") {
        println!("cargo:rustc-link-arg=--defsym=MINIVM_LOAD_ADDR={addr}");
    }
}
