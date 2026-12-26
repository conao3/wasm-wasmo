use std::{env, fs, path::PathBuf, process::Command, sync::OnceLock};

pub fn wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let path = env::var_os("WASMO_WASM")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
                let target = root.join("target");
                assert!(
                    Command::new(env!("CARGO"))
                        .current_dir(root)
                        .args([
                            "build",
                            "--offline",
                            "--locked",
                            "--release",
                            "--target",
                            "wasm32-unknown-unknown",
                            "-p",
                            "wasmo-wasm",
                            "--target-dir"
                        ])
                        .arg(&target)
                        .status()
                        .unwrap()
                        .success()
                );
                target.join("wasm32-unknown-unknown/release/wasmo_wasm.wasm")
            });
        fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    })
}
