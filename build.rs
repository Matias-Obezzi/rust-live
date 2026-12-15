fn main() {
    println!("cargo:rerun-if-changed=stream-kit/web"); // va adentro del .exe (kit::WEB)
}
