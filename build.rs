fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    if let Err(err) = slint_build::compile("ui/app.slint") {
        eprintln!("Failed to compile ui/app.slint: {err}");
        std::process::exit(1);
    }
}
