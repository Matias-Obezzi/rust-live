fn main() {
    println!("cargo:rerun-if-changed=stream-kit/web"); // va adentro del .exe (kit::WEB)
    println!("cargo:rerun-if-changed=assets/icono.res");
    println!("cargo:rustc-link-arg-bins={}/assets/icono.res", std::env::var("CARGO_MANIFEST_DIR").unwrap());
}
