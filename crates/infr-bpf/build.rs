use std::env;
use std::path::{Path, PathBuf};

use libbpf_cargo::SkeletonBuilder;

fn build(name: &str, src: &Path, clang_args: &[String], out: &Path) {
    // The compiled object is kept beside the skeleton, so the agent can audit exactly what it embeds.
    SkeletonBuilder::new()
        .source(src)
        .obj(out.join(format!("{name}.bpf.o")))
        .clang_args(clang_args)
        .build_and_generate(out.join(format!("{name}.skel.rs")))
        .unwrap_or_else(|e| panic!("building {}: {e:#}", src.display()));
    println!("cargo:rerun-if-changed={}", src.display());
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let crate_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));

    // Our own programs.
    build("probe", Path::new("src/bpf/probe.bpf.c"), &[], &out);

    // OBI's generic tracer, vendored and unmodified, compiled through one shim header.
    let obi = crate_dir.join("../../third_party/obi/bpf");
    assert!(
        obi.join("generictracer/generictracer.c").exists(),
        "third_party/obi is missing. Run third_party/fetch.sh first."
    );
    // OBI is built by bpf2go, whose default is -mcpu=v1. libbpf-cargo defaults to v3, and the
    // code that produces makes the kernel verifier run out of budget on OBI's HTTP/2 parser.
    // Our connection-edge programs use OBI's bundled vmlinux.h, so no bpftool is needed.
    build("edges", Path::new("src/bpf/edges.bpf.c"), &[format!("-I{}", obi.display()), "-Wall".to_string()], &out);
    println!("cargo:rerun-if-changed=src/bpf/edges.h");
    build("conntrack", Path::new("src/bpf/conntrack.bpf.c"), &[format!("-I{}", obi.display()), "-Wall".to_string()], &out);
    println!("cargo:rerun-if-changed=src/bpf/conntrack.h");

    let mut args =
        vec!["-std=gnu17".to_string(), "-O2".to_string(), "-Wall".to_string(), "-mcpu=v1".to_string()];
    // INFR_OBI_NO_SHIM=1 builds the object exactly as OBI ships it, to show why the shim exists.
    println!("cargo:rerun-if-env-changed=INFR_OBI_NO_SHIM");
    if env::var_os("INFR_OBI_NO_SHIM").is_none() {
        args.push(format!("-I{}", crate_dir.join("shim").display()));
    }
    args.push(format!("-I{}", obi.display()));
    build("obi_generic", Path::new("src/bpf/obi_generic.bpf.c"), &args, &out);
    println!("cargo:rerun-if-changed=shim/common/pin_internal.h");
    println!("cargo:rerun-if-changed=../../third_party/PINS");
}
