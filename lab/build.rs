#[path = "../crates/luxforge-diffusion/native/build.rs"]
#[allow(dead_code)]
mod native_build;
fn main() { native_build::build(std::path::Path::new("../crates/luxforge-diffusion")); }
