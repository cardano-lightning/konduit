//! The keys we can sign with, by the key they are known by.
//!
//! A consumer may hold several keys: for different wallets, or different roles. A
//! [`Keyring`] is the lookup from a [`VerifyingKey`] to something that signs for it, and
//! says which keys are ours, which is how a scan of the chain picks out our own channels.
//!
//! What signs is anything that implements [`Signer`], or a bare function from message
//! to signature. The keyring keeps no secret itself, only what's been handed to it.

use crate::signer::Signer;
use konduit_core::{Signature, VerifyingKey};
use std::{collections::BTreeMap, fmt, future::Future, pin::Pin, rc::Rc};

type Sign = Box<dyn Fn(Vec<u8>) -> Pin<Box<dyn Future<Output = Result<Signature, KeyringError>>>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyringError {
    /// No such key on the ring.
    Unknown(VerifyingKey),
    /// The key's signer refused, or failed.
    Failed(String),
}

impl fmt::Display for KeyringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(key) => write!(f, "no signing key for {key:?} on the keyring"),
            Self::Failed(why) => write!(f, "signing failed: {why}"),
        }
    }
}

impl std::error::Error for KeyringError {}

#[derive(Default)]
pub struct Keyring {
    keys: BTreeMap<VerifyingKey, Sign>,
    /// What a person calls each key, where it has been said.
    names: BTreeMap<VerifyingKey, String>,
}

impl fmt::Debug for Keyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.keys.keys()).finish()
    }
}

impl Keyring {
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts a signer on the ring, under its own key. Replaces any earlier one for that key.
    pub fn add<S: Signer + 'static>(&mut self, signer: S) -> VerifyingKey {
        let key = signer.verifying_key();
        let signer = Rc::new(signer);
        self.add_with(key, move |message: Vec<u8>| {
            let signer = signer.clone();
            async move { signer.sign(&message).await }
        });
        key
    }

    /// Puts a bare function on the ring as the signer for `key`.
    pub fn add_with<F, Fut, E>(&mut self, key: VerifyingKey, sign: F)
    where
        F: Fn(Vec<u8>) -> Fut + 'static,
        Fut: Future<Output = Result<Signature, E>> + 'static,
        E: fmt::Display,
    {
        self.keys.insert(
            key,
            Box::new(move |message| {
                let signing = sign(message);
                Box::pin(async move {
                    signing
                        .await
                        .map_err(|e| KeyringError::Failed(e.to_string()))
                })
            }),
        );
    }

    /// As [`Self::add`], under `name`, which outputs show for it.
    pub fn add_named<S: Signer + 'static>(&mut self, name: &str, signer: S) -> VerifyingKey {
        let key = self.add(signer);
        self.names.insert(key, name.to_string());
        key
    }

    /// The name a key was added under.
    pub fn name(&self, key: &VerifyingKey) -> Option<&str> {
        self.names.get(key).map(String::as_str)
    }

    /// The named keys, by name.
    pub fn named(&self) -> BTreeMap<String, VerifyingKey> {
        self.names.iter().map(|(k, n)| (n.clone(), *k)).collect()
    }

    /// Takes a key off the ring. Returns whether it was there.
    pub fn rm(&mut self, key: &VerifyingKey) -> bool {
        self.names.remove(key);
        self.keys.remove(key).is_some()
    }

    /// Is `key` one of ours?
    pub fn has(&self, key: &VerifyingKey) -> bool {
        self.keys.contains_key(key)
    }

    /// Every key on the ring, in order.
    pub fn keys(&self) -> Vec<VerifyingKey> {
        self.keys.keys().copied().collect()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Signs `message` as `key`.
    pub async fn sign(
        &self,
        key: &VerifyingKey,
        message: &[u8],
    ) -> Result<Signature, KeyringError> {
        let sign = self.keys.get(key).ok_or(KeyringError::Unknown(*key))?;
        sign(message.to_vec()).await
    }

    /// The ring as a [`Signer`] for one of its keys, to hand to something that wants one.
    pub fn signer(&self, key: &VerifyingKey) -> Result<KeySigner<'_>, KeyringError> {
        if self.has(key) {
            Ok(KeySigner {
                keyring: self,
                key: *key,
            })
        } else {
            Err(KeyringError::Unknown(*key))
        }
    }
}

/// One key of a [`Keyring`], as a [`Signer`].
pub struct KeySigner<'a> {
    keyring: &'a Keyring,
    key: VerifyingKey,
}

impl Signer for KeySigner<'_> {
    type Error = KeyringError;

    fn verifying_key(&self) -> VerifyingKey {
        self.key
    }

    async fn sign(&self, message: &[u8]) -> Result<Signature, KeyringError> {
        self.keyring.sign(&self.key, message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    /// Runs a future that is ready at once: a signer in memory never waits.
    fn ready<F: Future>(future: F) -> F::Output {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("should not wait"),
        }
    }

    fn sk(n: u8) -> cardano_sdk::SigningKey {
        cardano_sdk::SigningKey::from([n; 32])
    }

    #[test]
    fn the_ring_knows_its_keys_and_signs_as_each() {
        let mut ring = Keyring::new();
        assert!(ring.is_empty());
        let a = ring.add(sk(1));
        let b = ring.add(sk(2));
        assert_eq!(ring.len(), 2);
        assert!(ring.has(&a) && ring.has(&b));
        assert!(!ring.has(&Signer::verifying_key(&sk(3))));

        let message = b"hello";
        let signature = ready(ring.sign(&a, message)).unwrap();
        assert!(a.verify(message, &signature));
        assert!(!b.verify(message, &signature), "signed as a, not b");
        assert_eq!(
            signature,
            ready(Signer::sign(&sk(1), message)).unwrap(),
            "the same as the key signing directly"
        );
    }

    #[test]
    fn an_unknown_key_cannot_sign_and_a_removed_key_is_unknown() {
        let mut ring = Keyring::new();
        let a = ring.add(sk(1));
        let stranger = Signer::verifying_key(&sk(9));
        assert_eq!(
            ready(ring.sign(&stranger, b"x")),
            Err(KeyringError::Unknown(stranger))
        );
        assert!(ring.signer(&stranger).is_err());

        assert!(ring.rm(&a));
        assert!(!ring.rm(&a));
        assert!(!ring.has(&a));
        assert!(ready(ring.sign(&a, b"x")).is_err());
    }

    #[test]
    fn a_bare_function_can_sign_and_its_failures_are_reported() {
        let calls = Rc::new(Cell::new(0));
        let counted = calls.clone();
        let inner = sk(5);
        let key = Signer::verifying_key(&inner);

        let mut ring = Keyring::new();
        ring.add_with(key, move |message: Vec<u8>| {
            counted.set(counted.get() + 1);
            let inner = inner.clone();
            async move {
                if message.is_empty() {
                    Err("nothing to sign")
                } else {
                    Ok(Signer::sign(&inner, &message).await.unwrap())
                }
            }
        });

        assert!(ready(ring.sign(&key, b"ok")).is_ok());
        assert_eq!(
            ready(ring.sign(&key, b"")),
            Err(KeyringError::Failed("nothing to sign".into()))
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_key_of_the_ring_is_a_signer() {
        let mut ring = Keyring::new();
        let key = ring.add(sk(1));
        let other = ring.add(sk(2));

        let signer = ring.signer(&key).unwrap();
        assert_eq!(signer.verifying_key(), key);
        let signature = ready(Signer::sign(&signer, b"m")).unwrap();
        assert!(key.verify(b"m", &signature));
        assert!(!other.verify(b"m", &signature));
    }

    #[test]
    fn keys_come_in_order_and_adding_again_replaces() {
        let mut ring = Keyring::new();
        ring.add(sk(2));
        ring.add(sk(1));
        ring.add(sk(2));
        let keys = ring.keys();
        assert_eq!(keys.len(), 2);
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
    }
}
