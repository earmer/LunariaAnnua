fn main() {
    println!("cargo:rerun-if-changed=csrc/vm_context.h");
    println!("cargo:rerun-if-changed=csrc/vm_ops.inc");
    println!("cargo:rerun-if-changed=csrc/vm_dispatch.c");
    println!("cargo:rerun-if-env-changed=LUNARIA_SANITIZE");

    let mut build = cc::Build::new();
    build.file("csrc/vm_dispatch.c").include("csrc").std("c11").warnings(true).extra_warnings(true);

    let sanitize = std::env::var("LUNARIA_SANITIZE").as_deref() == Ok("1");

    if std::env::var("PROFILE").as_deref() == Ok("release") {
        for flag in ["-O3", "-fno-math-errno", "-fno-trapping-math"] {
            build.flag_if_supported(flag);
        }
        if !sanitize {
            for flag in ["-fno-unwind-tables", "-fno-asynchronous-unwind-tables"] {
                build.flag_if_supported(flag);
            }
        }
    }

    if sanitize {
        build
            .flag("-fsanitize=address,undefined")
            .flag("-fno-sanitize-recover=all")
            .flag("-fno-omit-frame-pointer");
        if cfg!(target_os = "macos")
            && let Ok(out) =
                std::process::Command::new("clang").arg("--print-resource-dir").output()
            && out.status.success()
        {
            let res_dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let darwin_lib = format!("{res_dir}/lib/darwin");
            // Cargo propagates `OUT_DIR` (emitted by `cc::Build::compile`) into
            // `DYLD_FALLBACK_LIBRARY_PATH` for downstream crates, whereas
            // `rustc-link-arg=-Wl,-rpath,...` does not propagate past this crate.
            // Symlinking the sanitizer dylibs into `OUT_DIR` lets downstream
            // crates run under ASan/UBSan without external `RUSTFLAGS` or
            // duplicate `-rpath` linker warnings.
            if let Ok(out_dir) = std::env::var("OUT_DIR") {
                for dylib in
                    ["libclang_rt.asan_osx_dynamic.dylib", "libclang_rt.ubsan_osx_dynamic.dylib"]
                {
                    let src = std::path::Path::new(&darwin_lib).join(dylib);
                    let dst = std::path::Path::new(&out_dir).join(dylib);
                    if src.exists() {
                        let _ = std::fs::remove_file(&dst);
                        let _ = std::os::unix::fs::symlink(&src, &dst);
                    }
                }
            }
            println!("cargo:rustc-link-search=native={darwin_lib}");
            println!("cargo:rustc-link-lib=dylib=clang_rt.asan_osx_dynamic");
            println!("cargo:rustc-link-lib=dylib=clang_rt.ubsan_osx_dynamic");
        } else {
            println!("cargo:rustc-link-arg=-fsanitize=address,undefined");
        }
    }

    build.compile("lunaria_vm_dispatch");
}
