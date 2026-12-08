//! Passes the build target and the optional commit to the binary at compile time.

fn main() {
    let target = std::env::var("TARGET").expect("cargo sets TARGET for build scripts");
    println!("cargo:rustc-env=PANDRA_BUILD_TARGET={target}");
    println!("cargo:rerun-if-env-changed=PANDRA_BUILD_COMMIT");
    if let Ok(commit) = std::env::var("PANDRA_BUILD_COMMIT")
        && !commit.is_empty()
    {
        println!("cargo:rustc-env=PANDRA_BUILD_COMMIT={commit}");
    }
}
