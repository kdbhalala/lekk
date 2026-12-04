fn main() {
    println!("cargo:rerun-if-changed=src/alerts.m");
    cc::Build::new()
        .file("src/alerts.m")
        .flag("-fobjc-arc")
        .compile("alerts");
    println!("cargo:rustc-link-lib=framework=UserNotifications");
}
