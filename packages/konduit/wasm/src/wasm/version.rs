use wasm_bindgen::prelude::*;

/// This build: `<version> (<git hash>)`, as the CLIs' `--version` and the server's `/health`.
#[wasm_bindgen]
pub fn version() -> String {
    konduit_build_info::version!().to_string()
}
