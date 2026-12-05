mod build_support;

fn main() {
    let source = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    // Git changes include untracked files, ref changes and worktree metadata outside
    // the source directory. A deliberately absent input rechecks identity on every
    // Cargo invocation, including builds sharing an external target directory.
    println!(
        "cargo:rerun-if-changed={}/identity-recheck",
        std::env::var("OUT_DIR").unwrap()
    );
    let (label, class) = match build_support::source_identity(&source) {
        Some(identity) => (
            format!(
                "v{} · {} · {} build",
                std::env::var("CARGO_PKG_VERSION").unwrap(),
                &identity.commit[..7],
                if identity.dirty { "dirty" } else { "clean" }
            ),
            if identity.dirty { "dirty" } else { "clean" },
        ),
        None => (
            "version unknown · source not recorded".to_owned(),
            "unknown",
        ),
    };
    println!("cargo:rustc-env=DROVER_BUILD_LABEL={label}");
    println!("cargo:rustc-env=DROVER_BUILD_CLASS={class}");
}
