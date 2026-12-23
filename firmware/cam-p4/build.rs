fn main() {
    linker_be_nice();
    git_describe();
    bootloader();
    // dram_dma.x: the section that keeps the Ethernet DMA storage inside esp-hal's DRAM range.
    println!(
        "cargo:rustc-link-search={}",
        std::env::var("CARGO_MANIFEST_DIR").unwrap()
    );
    println!("cargo:rerun-if-changed=dram_dma.x");
    println!("cargo:rustc-link-arg=-Tdram_dma.x");
    // make sure linkall.x is the last linker script (otherwise might cause problems with flip-link)
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}

/// `CAM_P4_GIT`: the commit the firmware is built from (`git describe --always --dirty`), for
/// the boot banner; "unknown" outside a git checkout.
fn git_describe() {
    let describe = std::process::Command::new("git")
        .args(["describe", "--always", "--dirty", "--abbrev=10"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=CAM_P4_GIT={describe}");
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/index");
}

/// `$OUT_DIR/bootloader.rs`: length and SHA-256 of the bootloader updates need, without what
/// espflash changes in it (`src/update.rs`, `Updater::bootloader_matches`).
fn bootloader() {
    use sha2::Digest;
    const PATH: &str = "../bootloader/bootloader.bin";
    println!("cargo:rerun-if-changed={PATH}");
    let mut bytes = std::fs::read(PATH).expect(PATH);
    bytes[2..4].fill(0);
    let len = bytes.len() - 32;
    let hash = sha2::Sha256::digest(&bytes[..len]);
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("bootloader.rs");
    let text = format!(
        "const BOOTLOADER_LEN: u32 = {len};\nconst BOOTLOADER_SHA256: [u8; 32] = {:?};\n",
        &hash[..]
    );
    std::fs::write(out, text).unwrap();
}

fn linker_be_nice() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let kind = &args[1];
        let what = &args[2];

        match kind.as_str() {
            "undefined-symbol" => match what.as_str() {
                what if what.starts_with("_defmt_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `defmt` not found - make sure `defmt.x` is added as a linker script and you have included `use defmt_rtt as _;`"
                    );
                    eprintln!();
                }
                "_stack_start" => {
                    eprintln!();
                    eprintln!("💡 Is the linker script `linkall.x` missing?");
                    eprintln!();
                }
                what if what.starts_with("esp_rtos_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `esp-radio` has no scheduler enabled. Make sure you have initialized `esp-rtos` or provided an external scheduler."
                    );
                    eprintln!();
                }
                "embedded_test_linker_file_not_added_to_rustflags" => {
                    eprintln!();
                    eprintln!(
                        "💡 `embedded-test` not found - make sure `embedded-test.x` is added as a linker script for tests"
                    );
                    eprintln!();
                }
                "free"
                | "malloc"
                | "calloc"
                | "get_free_internal_heap_size"
                | "malloc_internal"
                | "realloc_internal"
                | "calloc_internal"
                | "free_internal" => {
                    eprintln!();
                    eprintln!(
                        "💡 Did you forget the `esp-alloc` dependency or didn't enable the `compat` feature on it?"
                    );
                    eprintln!();
                }
                _ => (),
            },
            // we don't have anything helpful for "missing-lib" yet
            _ => {
                std::process::exit(1);
            }
        }

        std::process::exit(0);
    }

    println!(
        "cargo:rustc-link-arg=--error-handling-script={}",
        std::env::current_exe().unwrap().display()
    );
}
