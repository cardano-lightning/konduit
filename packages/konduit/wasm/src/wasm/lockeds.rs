use crate::wasm::{self, Lock};
use anyhow::anyhow;
use konduit_client::book_keeper::{BookKeeper, ChequeBook};
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::prelude::*;

/// The record of locked cheques this consumer has signed, across every channel and adaptor.
///
/// It is what stops a payment being made twice, so it must be persisted. Either save
/// `toBytes()` yourself, or register `onChange` and it is handed the new bytes *before* each
/// cheque leaves (write them somewhere durable, synchronously, e.g. `localStorage`). If
/// `onChange` throws, the book is left unchanged and the cheque is not sent. Restore with
/// `Lockeds.fromBytes`. See [`ChequeBook`] for the policy.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Lockeds {
    keeper: BookKeeper,
    on_change: Rc<RefCell<Option<js_sys::Function>>>,
}

impl Default for Lockeds {
    fn default() -> Self {
        Self::from_book(ChequeBook::default())
    }
}

impl Lockeds {
    fn from_book(book: ChequeBook) -> Self {
        let on_change = Rc::new(RefCell::new(None::<js_sys::Function>));
        let hook = on_change.clone();
        // The keeper hands over each change *before* applying it; JS wants the whole book as it
        // will be, so keep a shadow copy and apply the change to that first.
        let mut shadow = book.clone();
        let mut keeper = BookKeeper::new(book);
        keeper.on_change(move |change| {
            let mut next = shadow.clone();
            next.apply(change);
            if let Some(f) = hook.borrow().as_ref() {
                let bytes = minicbor::to_vec(&next).map_err(|e| anyhow!("encode book: {e}"))?;
                f.call1(&JsValue::NULL, &js_sys::Uint8Array::from(bytes.as_slice()))
                    .map_err(|e| anyhow!("onChange failed: {e:?}"))?;
            }
            shadow = next;
            Ok(())
        });
        Self { keeper, on_change }
    }

    pub fn keeper(&mut self) -> &mut BookKeeper {
        &mut self.keeper
    }

    pub fn book(&self) -> &ChequeBook {
        &self.keeper
    }
}

#[wasm_bindgen]
impl Lockeds {
    #[wasm_bindgen(constructor)]
    pub fn _wasm_new() -> Self {
        Self::default()
    }

    #[wasm_bindgen(js_name = "has")]
    pub fn _wasm_has(&self, lock: &Lock) -> bool {
        self.keeper.get(&(*lock).into()).is_some()
    }

    /// Called with the book's new bytes (a `Uint8Array`) before every change takes effect.
    #[wasm_bindgen(setter, js_name = "onChange")]
    pub fn _wasm_set_on_change(&mut self, f: Option<js_sys::Function>) {
        *self.on_change.borrow_mut() = f;
    }

    #[wasm_bindgen(js_name = "toBytes")]
    pub fn _wasm_to_bytes(&self) -> Vec<u8> {
        minicbor::to_vec(self.book())
            .unwrap_or_else(|e| unreachable!("failed to encode cheque book: {e}"))
    }

    #[wasm_bindgen(js_name = "fromBytes")]
    pub fn _wasm_from_bytes(bytes: &[u8]) -> wasm::Result<Lockeds> {
        let book: ChequeBook =
            minicbor::decode(bytes).map_err(|e| anyhow!("failed to decode Lockeds: {e}"))?;
        Ok(Self::from_book(book))
    }

    #[wasm_bindgen(js_name = "serialize")]
    pub fn _wasm_serialize(&self) -> String {
        serde_json::to_string(self.book())
            .unwrap_or_else(|e| unreachable!("failed to serialize Lockeds to JSON: {e}"))
    }

    #[wasm_bindgen(js_name = "deserialize")]
    pub fn _wasm_deserialize(value: &str) -> wasm::Result<Self> {
        let book: ChequeBook = serde_json::from_str(value)
            .map_err(|e| anyhow!("failed to deserialize Lockeds from JSON: {e}"))?;
        Ok(Self::from_book(book))
    }
}
