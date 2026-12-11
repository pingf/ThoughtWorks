fn main() {
    println!("cargo:rustc-env=TW_PLUGIN_TARGET={}", std::env::var("TARGET").expect("Cargo target"));
}
