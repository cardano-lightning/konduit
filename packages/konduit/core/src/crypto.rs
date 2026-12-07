#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Ed25519 verification key (public key), 32 bytes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct VerifyingKey(#[cfg_attr(feature = "serde", serde(with = "crate::hex_bytes"))] [u8; 32]);

impl VerifyingKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn to_bytes(self) -> [u8; 32] {
        self.0
    }

    /// Verify as the chain does. Plutus's `verifyEd25519Signature` is
    /// libsodium's `crypto_sign_verify_detached`, which rejects what a
    /// plain cofactorless check (cryptoxide, and the uplc evaluator our
    /// conformance tests use) accepts: a small-order `R` or key, or a
    /// non-canonical key. Accepting any of those would mean accepting a
    /// cheque that can never be claimed.
    ///
    /// libsodium (`sign/ed25519/ref10/open.c`) runs byte-level checks
    /// before the curve arithmetic; we run the ones cryptoxide lacks.
    /// cryptoxide's `verify` covers the rest: canonical `s`, a key that
    /// decodes, and `R` compared byte for byte.
    pub fn verify(&self, message: &[u8], signature: &Signature) -> bool {
        let r: &[u8; 32] = signature.0[..32].try_into().expect("64 = 32 + 32");
        !has_small_order(r)
            && is_canonical_point(&self.0)
            && !has_small_order(&self.0)
            && cryptoxide::ed25519::verify(message, &self.0, &signature.0)
    }

    /// Whether any signature could verify under this key on chain:
    /// a canonical encoding of a curve point not of small order.
    /// Check once when admitting a channel, rather than discovering
    /// it cheque by cheque.
    pub fn is_sound(&self) -> bool {
        is_canonical_point(&self.0)
            && !has_small_order(&self.0)
            && cryptoxide::curve25519::Ge::from_bytes(&self.0).is_some()
    }
}

/// libsodium's `ge25519_is_canonical`: the encoded `y`, sign bit
/// cleared, is below p = 2^255 - 19.
fn is_canonical_point(bytes: &[u8; 32]) -> bool {
    !(bytes[31] & 0x7f == 0x7f && bytes[1..31].iter().all(|&b| b == 0xff) && bytes[0] >= 0xed)
}

/// libsodium's `ge25519_has_small_order` (`ed25519_ref10.c`): the
/// encoding, sign bit ignored, is one of the points of order 1, 2, 4
/// or 8, including the non-canonical encodings p, p + 1.
fn has_small_order(bytes: &[u8; 32]) -> bool {
    const P_MINUS: [u8; 3] = [0xec, 0xed, 0xee]; // p - 1, p, p + 1
    const ORDER_8: [[u8; 32]; 2] = [
        [
            0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef,
            0x98, 0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88,
            0x6d, 0x53, 0xfc, 0x05,
        ],
        [
            0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10,
            0x67, 0x0f, 0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77,
            0x92, 0xac, 0x03, 0x7a,
        ],
    ];
    let mut b = *bytes;
    b[31] &= 0x7f;
    let zero_or_one = b[0] <= 1 && b[1..].iter().all(|&x| x == 0);
    let near_p = P_MINUS.contains(&b[0]) && b[1..31].iter().all(|&x| x == 0xff) && b[31] == 0x7f;
    zero_or_one || near_p || ORDER_8.contains(&b)
}

impl AsRef<[u8]> for VerifyingKey {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl TryFrom<&[u8]> for VerifyingKey {
    type Error = std::array::TryFromSliceError;

    fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
        <[u8; 32]>::try_from(value).map(Self::from)
    }
}

impl TryFrom<Vec<u8>> for VerifyingKey {
    type Error = Vec<u8>;

    fn try_from(value: Vec<u8>) -> Result<Self, Self::Error> {
        <[u8; 32]>::try_from(value).map(Self::from)
    }
}

impl From<[u8; 32]> for VerifyingKey {
    fn from(b: [u8; 32]) -> Self {
        Self(b)
    }
}

impl From<VerifyingKey> for [u8; 32] {
    fn from(k: VerifyingKey) -> Self {
        k.0
    }
}

/// Hex, like everything else that is bytes on the wire: a 32-byte
/// array printed element by element is unreadable in a log line and
/// cannot be pasted back into a request.
impl std::fmt::Debug for VerifyingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VerifyingKey({})", hex::encode(self.0))
    }
}

impl std::fmt::Display for VerifyingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl std::fmt::Debug for Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Signature({})", hex::encode(self.0))
    }
}

// TODO :: Investigate whether this is required, here and in similiar places.
// Keep this manual instead of `#[cbor(with = "minicbor::bytes")]`: the
// minicbor array helper reads a single definite byte string, while this
// implementation also accepts fragmented/indefinite byte strings.
impl<C> minicbor::Encode<C> for VerifyingKey {
    fn encode<W: minicbor::encode::Write>(
        &self,
        e: &mut minicbor::Encoder<W>,
        _ctx: &mut C,
    ) -> Result<(), minicbor::encode::Error<W::Error>> {
        e.bytes(&self.0)?;
        Ok(())
    }
}

impl<'b, C> minicbor::Decode<'b, C> for VerifyingKey {
    fn decode(
        d: &mut minicbor::Decoder<'b>,
        _ctx: &mut C,
    ) -> Result<Self, minicbor::decode::Error> {
        let raw: Vec<u8> = d.bytes_iter()?.try_fold(Vec::new(), |mut acc, c| {
            acc.extend_from_slice(c?);
            Ok(acc)
        })?;
        let arr: [u8; 32] = raw
            .try_into()
            .map_err(|_| minicbor::decode::Error::message("VerifyingKey must be 32 bytes"))?;
        Ok(Self(arr))
    }
}

// =========================================================================

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Signature(#[cfg_attr(feature = "serde", serde(with = "crate::hex_bytes"))] [u8; 64]);

/// Ed25519 signature, 64 bytes.
impl Signature {
    pub fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    pub fn to_bytes(self) -> [u8; 64] {
        self.0
    }
}

impl AsRef<[u8]> for Signature {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<[u8; 64]> for Signature {
    fn from(b: [u8; 64]) -> Self {
        Self(b)
    }
}

impl From<Signature> for [u8; 64] {
    fn from(s: Signature) -> Self {
        s.0
    }
}

impl<C> minicbor::Encode<C> for Signature {
    fn encode<W: minicbor::encode::Write>(
        &self,
        e: &mut minicbor::Encoder<W>,
        _ctx: &mut C,
    ) -> Result<(), minicbor::encode::Error<W::Error>> {
        e.bytes(&self.0)?;
        Ok(())
    }
}

impl<'b, C> minicbor::Decode<'b, C> for Signature {
    fn decode(
        d: &mut minicbor::Decoder<'b>,
        _ctx: &mut C,
    ) -> Result<Self, minicbor::decode::Error> {
        let raw: Vec<u8> = d.bytes_iter()?.try_fold(Vec::new(), |mut acc, c| {
            acc.extend_from_slice(c?);
            Ok(acc)
        })?;
        let arr: [u8; 64] = raw
            .try_into()
            .map_err(|_| minicbor::decode::Error::message("Signature must be 64 bytes"))?;
        Ok(Self(arr))
    }
}

// =========================================================================

/// Ed25519 signing key (secret key), 32 bytes. Not serialized.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SigningKey(#[cfg_attr(feature = "serde", serde(with = "crate::hex_bytes"))] [u8; 32]);

/// A secret: never printed.
impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SigningKey(<redacted>)")
    }
}

impl SigningKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn sign(&self, message: &[u8]) -> Signature {
        let (kp, _) = cryptoxide::ed25519::keypair(&self.0);
        Signature(cryptoxide::ed25519::signature(message, &kp))
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        let (_, pk) = cryptoxide::ed25519::keypair(&self.0);
        VerifyingKey(pk)
    }
}

impl From<[u8; 32]> for SigningKey {
    fn from(b: [u8; 32]) -> Self {
        Self(b)
    }
}
impl From<SigningKey> for [u8; 32] {
    fn from(x: SigningKey) -> Self {
        x.0
    }
}

// WARNING: AI generated code below.
// TODO: DO we really need this?
#[cfg(feature = "cardano_sdk")]
mod verification_key {
    use super::*;
    use cardano_sdk::VerificationKey;

    impl From<VerificationKey> for VerifyingKey {
        fn from(verification_key: VerificationKey) -> Self {
            VerifyingKey(verification_key.into())
        }
    }

    impl From<&VerificationKey> for VerifyingKey {
        fn from(verification_key: &VerificationKey) -> Self {
            VerifyingKey((*verification_key).into())
        }
    }

    impl From<VerifyingKey> for VerificationKey {
        fn from(verifying_key: VerifyingKey) -> Self {
            VerificationKey::from(verifying_key.0)
        }
    }

    impl From<&VerifyingKey> for VerificationKey {
        fn from(verifying_key: &VerifyingKey) -> Self {
            VerificationKey::from(verifying_key.0)
        }
    }

    impl From<cardano_sdk::Signature> for Signature {
        fn from(signature: cardano_sdk::Signature) -> Self {
            Signature(signature.into())
        }
    }

    impl From<Signature> for cardano_sdk::Signature {
        fn from(signature: Signature) -> Self {
            cardano_sdk::Signature::from(signature.0)
        }
    }

    impl From<SigningKey> for cardano_sdk::SigningKey {
        fn from(signing_key: SigningKey) -> Self {
            cardano_sdk::SigningKey::from(signing_key.0)
        }
    }

    /// Consumes the Cardano key, so the secret isn't left in a second allocation. The result
    /// is as secret: never log or print it.
    impl From<cardano_sdk::SigningKey> for SigningKey {
        fn from(signing_key: cardano_sdk::SigningKey) -> Self {
            // SAFETY: the bytes move into `SigningKey`, which owns them from here on.
            SigningKey(unsafe { cardano_sdk::SigningKey::leak(signing_key) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors from a standalone check against libsodium 1.0.22
    // (`crypto_sign_verify_detached`): it accepts HONEST and rejects
    // FORGED, while cryptoxide and amaru-uplc's builtin accept both.
    const SEED: [u8; 32] = [0x42; 32];
    const MSG: &[u8] = b"konduit";
    const KEY: &str = "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";
    const HONEST: &str = "3846e3967da44abbcf5face17529b4dff531893ddaa8b471f8b3d76043682e1996624511e2936d189a53f7b34827e47ee333e81f6b07d65daa86c50881627e0e";
    /// R = identity, s = H(R || A || M) * a: verifies cofactorless.
    const FORGED: &str = "0100000000000000000000000000000000000000000000000000000000000000adc4259af71b04c94f4cc5ecfca4c33c454955c79594564b5333ad5bb15d620a";

    fn key() -> VerifyingKey {
        VerifyingKey(hex::decode(KEY).unwrap().try_into().unwrap())
    }

    fn sig(s: &str) -> Signature {
        Signature(hex::decode(s).unwrap().try_into().unwrap())
    }

    #[test]
    fn signs_as_before() {
        let sk = SigningKey(SEED);
        assert_eq!(sk.verifying_key(), key());
        assert_eq!(sk.sign(MSG), sig(HONEST));
    }

    #[test]
    fn small_order_matches_libsodium_blacklist() {
        // The 7 encodings of `ge25519_has_small_order`, each also with
        // the sign bit set, which libsodium ignores.
        let mut list = vec![[0u8; 32]];
        let mut one = [0u8; 32];
        one[0] = 1;
        list.push(one);
        for lo in [0xec, 0xed, 0xee] {
            let mut b = [0xff; 32];
            b[0] = lo;
            b[31] = 0x7f;
            list.push(b);
        }
        for h in [
            "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
            "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
        ] {
            list.push(hex::decode(h).unwrap().try_into().unwrap());
        }
        for b in list {
            let mut signed = b;
            signed[31] |= 0x80;
            assert!(has_small_order(&b), "{}", hex::encode(b));
            assert!(has_small_order(&signed), "{}", hex::encode(signed));
            assert!(!VerifyingKey(b).is_sound());
        }
        assert!(!has_small_order(&key().0));
        assert!(!has_small_order(&sig(HONEST).0[..32].try_into().unwrap()));
    }

    #[test]
    fn accepts_honest() {
        assert!(key().is_sound());
        assert!(key().verify(MSG, &sig(HONEST)));
        assert!(!key().verify(b"other", &sig(HONEST)));
    }

    #[test]
    fn rejects_a_small_order_r_the_chain_rejects() {
        assert!(cryptoxide::ed25519::verify(MSG, &key().0, &sig(FORGED).0));
        assert!(!key().verify(MSG, &sig(FORGED)));
    }

    #[test]
    fn rejects_a_non_canonical_s() {
        // s + L, little endian. s < L < 2^253, so it fits. (cryptoxide
        // 0.5 already rejects this one.)
        const L: [u8; 32] = [
            0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9,
            0xde, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ];
        let mut bytes = sig(HONEST).0;
        let mut carry = 0u16;
        for i in 0..32 {
            let sum = bytes[32 + i] as u16 + L[i] as u16 + carry;
            bytes[32 + i] = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(carry, 0);
        assert!(!key().verify(MSG, &Signature(bytes)));
    }

    #[test]
    fn rejects_a_small_order_key() {
        // A = R = identity, s = 0: s.B = R + h.A for every message.
        // libsodium 1.0.22 rejects it; cryptoxide accepts it.
        let mut id = [0u8; 32];
        id[0] = 1;
        let mut forged = [0u8; 64];
        forged[0] = 1;
        assert!(cryptoxide::ed25519::verify(MSG, &id, &forged));
        let key = VerifyingKey(id);
        assert!(!key.is_sound());
        assert!(!key.verify(MSG, &Signature(forged)));
    }

    #[test]
    fn canonical_point_check_rejects_y_at_or_above_p() {
        let mut p = [0xff; 32];
        p[0] = 0xed;
        p[31] = 0x7f;
        assert!(!is_canonical_point(&p));
        assert!(!VerifyingKey(p).is_sound());
        let mut below = p;
        below[0] = 0xec;
        assert!(is_canonical_point(&below));
        let mut signed = p;
        signed[31] = 0xff;
        assert!(!is_canonical_point(&signed));
        assert!(is_canonical_point(&key().0));
    }
}
