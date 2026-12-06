//! Who signs.
//!
//! The client signs three things with the consumer's key: cheques, squashes, and
//! the consumer's witness on a transaction. All three come down to "sign these
//! bytes", so that is all a [`Signer`] is asked to do. Anything that can answer
//! that can be a signer: a key held in memory, a keychain, a hardware device, a
//! wallet that asks its user first. Which is why signing is `async` and may fail.
//!
//! The client builds the thing to be signed (the bytes, and then the cheque or
//! squash around the signature), so a signer never needs to know what it signs.

use konduit_core::{Signature, VerifyingKey};
use konduit_tx::{to_signature, to_verifying_key};
use std::{convert::Infallible, future::Future};

pub trait Signer {
    type Error: std::error::Error + Send + Sync + 'static;

    /// The key `sign` signs with: the one the chain and the adaptors know us by.
    fn verifying_key(&self) -> VerifyingKey;

    /// Signs `message` with the key.
    fn sign(&self, message: &[u8]) -> impl Future<Output = Result<Signature, Self::Error>>;
}

/// A key held in memory.
impl Signer for cardano_sdk::SigningKey {
    type Error = Infallible;

    fn verifying_key(&self) -> VerifyingKey {
        to_verifying_key(self.to_verification_key())
    }

    async fn sign(&self, message: &[u8]) -> Result<Signature, Infallible> {
        Ok(to_signature(cardano_sdk::SigningKey::sign(self, message)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{ChequeBody, Duration, Lock, Locked, Squash, SquashBody, Tag};
    use konduit_tx::to_signing_key;
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    /// Runs a future that is ready at once: a signer in memory never waits.
    fn ready<F: Future>(future: F) -> F::Output {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("a signer in memory should not wait"),
        }
    }

    #[test]
    fn a_cheque_built_from_a_signature_is_the_one_make_builds() {
        let sk = cardano_sdk::SigningKey::from([3u8; 32]);
        let tag = Tag::from(vec![1, 2, 3]);
        let body = ChequeBody::new(1, 10, Duration::from_millis(5), Lock([9; 32]));

        let signature = ready(Signer::sign(&sk, &tag.data(&body))).unwrap();
        let built = Locked::new(body.clone(), signature);
        let made = Locked::make(&to_signing_key(sk.clone()), &tag, body).into_unverified();

        assert_eq!(built, made);
        assert!(built.try_verify(&Signer::verifying_key(&sk), &tag).is_ok());
    }

    #[test]
    fn a_squash_built_from_a_signature_is_the_one_make_builds() {
        let sk = cardano_sdk::SigningKey::from([4u8; 32]);
        let tag = Tag::from(vec![7]);
        let body = SquashBody::default();

        let signature = ready(Signer::sign(&sk, &tag.data(&body))).unwrap();
        let built = Squash::new(body.clone(), signature);
        let made = Squash::make(&to_signing_key(sk.clone()), &tag, body).into_unverified();

        assert_eq!(built, made);
        assert!(built.try_verify(&Signer::verifying_key(&sk), &tag).is_ok());
    }
}
