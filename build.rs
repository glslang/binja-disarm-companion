fn main() {
    let binaryninjacore_path = std::env::var_os("DEP_BINARYNINJACORE_PATH").expect(
        "binaryninjacore-sys did not provide its link path; keep it as a direct dependency",
    );

    println!(
        "cargo:rustc-link-search=native={}",
        binaryninjacore_path.to_string_lossy()
    );
    println!("cargo:rustc-link-lib=binaryninjacore");

    #[cfg(not(target_os = "windows"))]
    println!(
        "cargo:rustc-link-arg=-Wl,-rpath,{}",
        binaryninjacore_path.to_string_lossy()
    );
}
