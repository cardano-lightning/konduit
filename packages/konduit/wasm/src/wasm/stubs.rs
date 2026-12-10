use crate::wasm::{self, Lock};
use anyhow::anyhow;
use konduit_client::stubs::{self, Save, StubChange};
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::prelude::*;

/// The stubs of the locked cheques this consumer has signed, across every channel and adaptor.
///
/// They are what stops a payment being made twice, so they must be persisted. Either save
/// `toBytes()` yourself, or register `onChange` and it is handed the new bytes *before* each
/// cheque leaves (write them somewhere durable, synchronously, e.g. `localStorage`). If
/// `onChange` throws, the stubs are left unchanged and the cheque is not sent. Restore with
/// `Stubs.fromBytes`. See [`stubs::Stubs`] for the policy.
#[wasm_bindgen]
pub struct Stubs {
    pub(crate) stubs: stubs::Stubs,
    /// Hands each change to `onChange`, as the whole stubs it will make.
    pub(crate) save: Save,
    on_change: Rc<RefCell<Option<js_sys::Function>>>,
}

impl Default for Stubs {
    fn default() -> Self {
        Self::new(stubs::Stubs::default())
    }
}

impl Stubs {
    fn new(stubs: stubs::Stubs) -> Self {
        let on_change = Rc::new(RefCell::new(None::<js_sys::Function>));
        let hook = on_change.clone();
        // A change is saved *before* it is applied; JS wants the whole stubs as they will be,
        // so keep a shadow copy and apply the change to that first.
        let mut shadow = stubs.clone();
        let save = move |change: &StubChange| {
            let mut next = shadow.clone();
            next.apply(change);
            if let Some(f) = hook.borrow().as_ref() {
                let bytes = minicbor::to_vec(&next)
                    .map_err(|e| std::io::Error::other(format!("encode stubs: {e}")))?;
                f.call1(&JsValue::NULL, &js_sys::Uint8Array::from(bytes.as_slice()))
                    .map_err(|e| std::io::Error::other(format!("onChange failed: {e:?}")))?;
            }
            shadow = next;
            Ok(())
        };
        Self {
            stubs,
            save: Box::new(save),
            on_change,
        }
    }
}

#[wasm_bindgen]
impl Stubs {
    #[wasm_bindgen(constructor)]
    pub fn _wasm_new() -> Self {
        Self::default()
    }

    #[wasm_bindgen(js_name = "has")]
    pub fn _wasm_has(&self, lock: &Lock) -> bool {
        self.stubs.get(&(*lock).into()).is_some()
    }

    /// Called with the new bytes (a `Uint8Array`) before every change takes effect.
    #[wasm_bindgen(setter, js_name = "onChange")]
    pub fn _wasm_set_on_change(&mut self, f: Option<js_sys::Function>) {
        *self.on_change.borrow_mut() = f;
    }

    #[wasm_bindgen(js_name = "toBytes")]
    pub fn _wasm_to_bytes(&self) -> Vec<u8> {
        minicbor::to_vec(&self.stubs)
            .unwrap_or_else(|e| unreachable!("failed to encode Stubs: {e}"))
    }

    #[wasm_bindgen(js_name = "fromBytes")]
    pub fn _wasm_from_bytes(bytes: &[u8]) -> wasm::Result<Stubs> {
        let stubs = minicbor::decode(bytes).map_err(|e| anyhow!("failed to decode Stubs: {e}"))?;
        Ok(Self::new(stubs))
    }

    #[wasm_bindgen(js_name = "serialize")]
    pub fn _wasm_serialize(&self) -> String {
        serde_json::to_string(&self.stubs)
            .unwrap_or_else(|e| unreachable!("failed to serialize Stubs to JSON: {e}"))
    }

    #[wasm_bindgen(js_name = "deserialize")]
    pub fn _wasm_deserialize(value: &str) -> wasm::Result<Self> {
        let stubs = serde_json::from_str(value)
            .map_err(|e| anyhow!("failed to deserialize Stubs from JSON: {e}"))?;
        Ok(Self::new(stubs))
    }
}
