fn main() {
    println!("cargo:rerun-if-changed=csrc/vm_context.h");
    println!("cargo:rerun-if-changed=csrc/vm_ops.inc");
    println!("cargo:rerun-if-changed=csrc/vm_dispatch.c");

    let mut build = cc::Build::new();
    build.file("csrc/vm_dispatch.c").include("csrc").std("c11").warnings(true).extra_warnings(true);

    build.compile("lunaria_vm_dispatch");
}
