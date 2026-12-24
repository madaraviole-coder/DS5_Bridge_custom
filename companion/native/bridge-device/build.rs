fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let opus = std::path::Path::new("../../../lib/opus");
    println!("cargo:rerun-if-changed={}", opus.display());
    let output = cmake::Config::new(opus)
        .profile("Release")
        .env("TrackFileAccess", "false")
        .define("OPUS_BUILD_TESTING", "OFF")
        .define("OPUS_BUILD_PROGRAMS", "OFF")
        .define("OPUS_BUILD_SHARED_LIBRARY", "OFF")
        .build();
    println!(
        "cargo:rustc-link-search=native={}",
        output.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=opus");
}
