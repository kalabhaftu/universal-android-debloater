fn main() {
    // Keep standard Slint controls dark and consistent on Windows, macOS, and Linux.
    std::env::set_var("SLINT_STYLE", "fluent");
    slint_build::compile("ui/main.slint").expect("failed to compile Slint UI");
}
