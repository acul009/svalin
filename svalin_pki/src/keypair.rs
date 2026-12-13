use std::fmt::Debug;

use crate::{
    CreateCredentialsError, Credential, EncryptError, UnverifiedCertificate,
    encrypt::{EncryptedObject, EncryptionKey},
};
use anyhow::Result;
use ed25519_dalek::{
    SigningKey, VerifyingKey,
    pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey},
};
use ring::signature::Ed25519KeyPair;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Debug, thiserror::Error)]
pub enum DecodeKeypairError {
    #[error("error decrypting credentials: {0}")]
    DecryptError(#[from] crate::encrypt::DecryptError),
    #[error("error decoding credentials: {0}")]
    DecodeError(#[from] rmp_serde::decode::Error),
    #[error("error detecting key encoding")]
    DetectEncodingError,
    #[error("error parsing keypair: {0}")]
    ParseKeypairError(#[from] ed25519_dalek::pkcs8::Error),
}

pub struct KeyPair {
    keypair: SigningKey,
    sign_keypair: Ed25519KeyPair,
}

impl Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keypair").finish()
    }
}

impl KeyPair {
    pub fn generate() -> Self {
        let seed = zeroize::Zeroizing::new(rand::random());
        let keypair = SigningKey::from_bytes(&seed);
        let sign_keypair = Ed25519KeyPair::from_seed_unchecked(&seed[..]).unwrap();

        Self {
            keypair,
            sign_keypair,
        }
    }

    pub fn export_public_key(&self) -> ExportedPublicKey {
        ExportedPublicKey {
            der: self.keypair.verifying_key().as_bytes().to_vec(),
            alg: Algorithm::PkcsEd25519,
        }
    }

    pub fn upgrade(
        self,
        certificate: UnverifiedCertificate,
    ) -> Result<Credential, CreateCredentialsError> {
        Credential::new(self, certificate)
    }

    pub(crate) fn encrypt(
        &self,
        encryption_key: &EncryptionKey,
    ) -> Result<EncryptedObject<SavedKeypair>, EncryptError> {
        let saved = SavedKeypair {
            der: self.pkcs8(),
            alg: Algorithm::PkcsEd25519,
        };

        EncryptedObject::encrypt(&saved, encryption_key)
    }

    pub(crate) fn decrypt(
        ciphertext: EncryptedObject<SavedKeypair>,
        encryption_key: &EncryptionKey,
    ) -> Result<Self, DecodeKeypairError> {
        let saved = ciphertext.decrypt(encryption_key)?;

        let keypair = match saved.alg {
            Algorithm::PkcsEd25519 => SigningKey::from_pkcs8_der(&saved.der)?,
        };
        let sign_keypair = Ed25519KeyPair::from_pkcs8(&saved.der)
            .map_err(|_| DecodeKeypairError::DetectEncodingError)?;

        Ok(Self {
            keypair,
            sign_keypair,
        })
    }

    pub(crate) fn certificate_keypair(&self) -> &SigningKey {
        &self.keypair
    }

    fn pkcs8(&self) -> Vec<u8> {
        self.keypair.to_pkcs8_der().unwrap().as_bytes().to_vec()
    }

    pub(crate) fn signing_keypair(&self) -> &Ed25519KeyPair {
        &self.sign_keypair
    }

    pub fn rustls_private_key(&self) -> rustls::pki_types::PrivateKeyDer<'static> {
        rustls::pki_types::PrivatePkcs8KeyDer::from(self.pkcs8()).into()
    }
}

#[derive(Debug, Serialize, Deserialize, Default, Clone, Zeroize, PartialEq)]
enum Algorithm {
    #[default]
    PkcsEd25519,
}

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
pub(crate) struct SavedKeypair {
    der: Vec<u8>,
    alg: Algorithm,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct ExportedPublicKey {
    der: Vec<u8>,
    alg: Algorithm,
}

impl ExportedPublicKey {
    pub(crate) fn subject_public_key_info(&self) -> Result<Vec<u8>, crate::CreateCertificateError> {
        let key = match self.alg {
            Algorithm::PkcsEd25519 => VerifyingKey::try_from(self.der.as_slice())?,
        };
        Ok(key
            .to_public_key_der()
            .map_err(x509_cert::builder::Error::from)?
            .to_vec())
    }
}

#[cfg(test)]
mod test {

    use crate::{KeyPair, generate_key};

    #[tokio::test]
    async fn test_encode_decode() {
        let credentials = KeyPair::generate();
        let key = generate_key().unwrap();

        let encrypted = credentials.encrypt(&key).unwrap();
        let _credentials2 = KeyPair::decrypt(encrypted, &key).unwrap();
    }
}
