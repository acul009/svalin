use std::{fmt::Debug, marker::PhantomData};

use anyhow::Result;

use chacha20poly1305::{KeyInit, XChaCha20Poly1305, aead::AeadInPlace};
use secrecy::{ExposeSecret, SecretBox};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::ZeroizeOnDrop;

#[derive(ZeroizeOnDrop)]
pub struct EncryptionKey(SecretBox<[u8; 32]>);

impl EncryptionKey {
    pub fn dangerous_from_bytes(key: SecretBox<[u8; 32]>) -> Self {
        Self(key)
    }

    pub fn expose_secret(&self) -> &[u8; 32] {
        self.0.expose_secret()
    }

    pub fn hkdf(&self, label: &[u8]) -> Result<Self> {
        // TODO: Decide whether to keep HKDF for key separation.
        let hkdf = hkdf::Hkdf::<sha2::Sha256>::from_prk(self.expose_secret())?;
        let mut key = Box::new([0u8; 32]);
        hkdf.expand(label, key.as_mut_slice())?;
        Ok(Self(SecretBox::new(key)))
    }
}

#[derive(Serialize, Deserialize)]
pub struct EncryptedObject<T> {
    phantom: PhantomData<T>,
    ciphertext: Vec<u8>,
    nonce: [u8; 24],
}

impl<T> Debug for EncryptedObject<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedObject")
            .field("ciphertext", &self.ciphertext)
            .field("nonce", &self.nonce)
            .finish()
    }
}

impl<T> Clone for EncryptedObject<T> {
    fn clone(&self) -> Self {
        Self {
            phantom: PhantomData,
            ciphertext: self.ciphertext.clone(),
            nonce: self.nonce,
        }
    }
}

impl<T> EncryptedObject<T>
where
    T: Serialize,
{
    pub fn encrypt(object: &T, encryption_key: &EncryptionKey) -> Result<Self, EncryptError> {
        let mut ciphertext = rmp_serde::to_vec_named(object)?;
        let cipher = XChaCha20Poly1305::new(encryption_key.expose_secret().into());
        let nonce: [u8; 24] = rand::random();
        cipher
            .encrypt_in_place((&nonce).into(), b"", &mut ciphertext)
            .map_err(EncryptError::SealError)?;

        Ok(Self {
            ciphertext,
            nonce,
            phantom: PhantomData,
        })
    }
}

impl<T> EncryptedObject<T>
where
    T: DeserializeOwned,
{
    pub fn decrypt(mut self, encryption_key: &EncryptionKey) -> Result<T, DecryptError> {
        let cipher = XChaCha20Poly1305::new(encryption_key.expose_secret().into());
        cipher
            .decrypt_in_place((&self.nonce).into(), b"", &mut self.ciphertext)
            .map_err(DecryptError::UnsealError)?;

        Ok(rmp_serde::from_slice(&self.ciphertext)?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DecryptError {
    #[error("error decoding encrypted data: {0}")]
    UnmarshalError(#[from] rmp_serde::decode::Error),
    #[error("missing hash parameters in encrypted data")]
    MissingHashParameters,
    #[error("error decrypting data: {0}")]
    UnsealError(chacha20poly1305::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum EncryptError {
    #[error("error marshalling data: {0}")]
    MarshalError(#[from] rmp_serde::encode::Error),
    #[error("error sealing data: {0}")]
    SealError(chacha20poly1305::Error),
}

#[cfg(test)]
mod test {
    use super::EncryptedObject;
    use crate::generate_key;

    #[test]
    fn subkeys_are_stable_and_label_specific() {
        let master = generate_key().unwrap();
        let first = master.hkdf(b"first").unwrap();
        let repeated = master.hkdf(b"first").unwrap();
        let second = master.hkdf(b"second").unwrap();

        assert!(first.expose_secret() == repeated.expose_secret());
        assert!(first.expose_secret() != second.expose_secret());
    }

    #[tokio::test]
    async fn encrypt_decrypt() {
        let mut msg = vec![0u8; 1024];
        rand::fill(&mut msg[..]);

        let key = generate_key().unwrap();

        let encrypted = EncryptedObject::encrypt(&msg, &key).unwrap();
        let msg2 = encrypted.decrypt(&key).unwrap();

        assert_eq!(msg, msg2);
    }

    #[test]
    fn rejects_wrong_key_and_tampering() {
        let key = generate_key().unwrap();
        let encrypted = EncryptedObject::encrypt(b"message", &key).unwrap();
        assert!(encrypted.clone().decrypt(&generate_key().unwrap()).is_err());

        let mut modified = encrypted.clone();
        modified.nonce[0] ^= 1;
        assert!(modified.decrypt(&key).is_err());

        let mut modified = encrypted;
        modified.ciphertext[0] ^= 1;
        assert!(modified.decrypt(&key).is_err());
    }
}
