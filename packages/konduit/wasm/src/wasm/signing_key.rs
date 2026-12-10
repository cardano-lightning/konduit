use crate::{core, wasm, wasm_proxy};
use std::str::FromStr;
use wasm_bindgen::prelude::*;

wasm_proxy! {
    #[derive(Debug, Clone)]
    #[doc = "An Ed25519 signing key (non-extended)."]
    SigningKey => core::SigningKey
}

#[wasm_bindgen]
impl SigningKey {
    #[wasm_bindgen(constructor)]
    pub fn _wasm_new() -> Self {
        core::SigningKey::new().into()
    }

    #[wasm_bindgen(js_name = "tryParse")]
    pub fn _wasm_parse(value: &str) -> Result<Self, wasm::Error> {
        Ok(core::SigningKey::from_str(value)
            .map_err(|e| wasm::Reason::invalid("signing key", e))?
            .into())
    }

    #[wasm_bindgen(js_name = "toString")]
    pub fn _wasm_to_string(&self) -> String {
        unsafe { hex::encode(core::SigningKey::leak(self.clone().into())) }
    }
}
