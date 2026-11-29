fn main() {
    println!("cargo:rerun-if-changed=csrc/vm_context.h");
    println!("cargo:rerun-if-changed=csrc/vm_ops.inc");
    println!("cargo:rerun-if-changed=csrc/vm_dispatch.c");
    println!("cargo:rerun-if-env-changed=LUNARIA_SANITIZE");

    let mut build = cc::Build::new();
    build.file("csrc/vm_dispatch.c").include("csrc").std("c11").warnings(true).extra_warnings(true);

    if std::env::var("PROFILE").as_deref() == Ok("release") {
        for flag in [
            "-O3",
            "-fno-math-errno",
            "-fno-trapping-math",
            "-fno-unwind-tables",
            "-fno-asynchronous-unwind-tables",
        ] {
            build.flag_if_supported(flag);
        }
    }

    if std::env::var_os("LUNARIA_SANITIZE").is_some() {
        build.flag("-fsanitize=address,undefined").flag("-fno-omit-frame-pointer");
        println!("cargo:rustc-link-arg=-fsanitize=address,undefined");
        if cfg!(target_os = "macos")
            && let Ok(out) =
                std::process::Command::new("clang").arg("--print-resource-dir").output()
            && out.status.success()
        {
            let res_dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let darwin_lib = format!("{res_dir}/lib/darwin");
            println!("cargo:rustc-link-search=native={darwin_lib}");
            println!("cargo:rustc-link-lib=dylib=clang_rt.asan_osx_dynamic");
            println!("cargo:rustc-link-lib=dylib=clang_rt.ubsan_osx_dynamic");
            println!("cargo:rustc-link-arg=-Wl,-rpath,{darwin_lib}");
        }
    }

    build.compile("lunaria_vm_dispatch");
}
