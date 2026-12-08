use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let web_dir = manifest_dir.join("..").join("..").join("web");
    let dist_index = web_dir.join("dist").join("index.html");

    println!(
        "cargo:rerun-if-changed={}",
        web_dir.join("index.html").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        web_dir.join("package.json").display()
    );
    println!("cargo:rerun-if-changed={}", web_dir.join("src").display());
    println!("cargo:rerun-if-changed={}", dist_index.display());

    if dist_index.is_file() {
        return;
    }

    if !web_dir.join("package.json").is_file() {
        return;
    }

    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    if !web_dir.join("node_modules").is_dir() {
        let status = Command::new(npm)
            .args(["ci"])
            .current_dir(&web_dir)
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            println!("cargo:warning=failed to run `npm ci` in web/ while preparing web/dist");
            return;
        }
    }

    let status = Command::new(npm)
        .args(["run", "build"])
        .current_dir(&web_dir)
        .status();
    if !matches!(status, Ok(s) if s.success()) {
        println!("cargo:warning=failed to run `npm run build` in web/ while preparing web/dist");
    }
}
