fn main() {
    let icon = "assets/app.ico";

    println!("cargo:rerun-if-changed={icon}");

    // `cfg(target_os)` here is the host that compiles this script, so a Linux
    // cross build would otherwise skip the icon and version resource.
    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("windows") {
        return;
    }

    let mut res = winres::WindowsResource::new();
    res.set_icon(icon);

    res.set("CompanyName", "Sylvain Benner");
    res.set("FileDescription", "Borderless Gaming Desktop Toggle");
    res.set("ProductName", "win11-borderless-gaming-desktop");
    res.set("OriginalFilename", "win11-borderless-gaming-desktop.exe");
    res.set("LegalCopyright", "© Sylvain Benner");
    res.set("FileVersion", env!("CARGO_PKG_VERSION"));
    res.set("ProductVersion", env!("CARGO_PKG_VERSION"));

    res.compile()
        .expect("Windows resource compilation should succeed");

    // GNU ld drops a static library that has no referenced symbols, which is
    // exactly what the compiled resource archive is. MSVC keeps it.
    if std::env::var("CARGO_CFG_TARGET_ENV").ok().as_deref() == Some("gnu") {
        println!("cargo:rustc-link-arg=-Wl,--whole-archive");
        println!("cargo:rustc-link-arg=-lresource");
        println!("cargo:rustc-link-arg=-Wl,--no-whole-archive");
    }
}
