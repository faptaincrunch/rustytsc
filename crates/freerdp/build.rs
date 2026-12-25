// Embed the vendored FreeRDP library directory as an rpath, so this crate's tests and
// examples run without LD_LIBRARY_PATH. freerdp-sys exports it as DEP_FREERDP3_LIBDIR.
// (A dependency's own `rustc-link-arg` doesn't reach dependents.) Binaries in the
// workspace do the same in their own build.rs.
//
// Also sets `freerdp_3_33` on FreeRDP 3.33 and later. Code gated on it: the client
// layer keeping the connect callbacks in rdpClientContext (`install_callbacks`), and the
// multi-instance geometry channel that video redirection needs (`pre_connect`).
fn main() {
    println!("cargo::rustc-check-cfg=cfg(freerdp_3_33)");
    // `freerdp_3_12`: freerdp_persist_credentials, which reaches the settings FreeRDP
    // goes back to for a reconnect (`forget_passwords`).
    println!("cargo::rustc-check-cfg=cfg(freerdp_3_12)");
    // `freerdp_3_35`: the core input channel, keyboard and mouse over UDP (`udp_input`).
    println!("cargo::rustc-check-cfg=cfg(freerdp_3_35)");
    if let Ok(dir) = std::env::var("DEP_FREERDP3_LIBDIR") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
    }
    let minor: u32 = std::env::var("DEP_FREERDP3_VERSION_MINOR").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if minor >= 12 {
        println!("cargo:rustc-cfg=freerdp_3_12");
    }
    if minor >= 33 {
        println!("cargo:rustc-cfg=freerdp_3_33");
    }
    if minor >= 35 {
        println!("cargo:rustc-cfg=freerdp_3_35");
    }
}
