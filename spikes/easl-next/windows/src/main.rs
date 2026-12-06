#[cfg(windows)]
mod scene;

#[cfg(windows)]
fn main() {
    scene::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Run this spike on native Windows.");
    std::process::exit(1);
}
