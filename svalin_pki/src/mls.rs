use ed25519_dalek::Signer;
use openmls::prelude::CredentialType;
use openmls_traits::signatures::SignerError;

use crate::{Credential, SpkiHash};

pub mod agent;
pub mod client;
pub(crate) mod group_id;
pub mod harness;
pub mod key_package;
pub mod key_retriever;
pub mod processor;
pub mod provider;
pub mod public_processor;
pub mod server;
pub mod transport_types;

pub use group_id::SvalinGroupId;

pub use openmls::prelude::{OpenMlsProvider, ProtocolVersion};

impl From<&SpkiHash> for openmls::credentials::Credential {
    fn from(value: &SpkiHash) -> Self {
        // While there is the X509 credential type, it is not yet supported my openmls.
        // For now we'll have to use basic and handle verification ourselfves
        Self::new(CredentialType::Basic, value.to_vec())
    }
}

impl openmls_traits::signatures::Signer for Credential {
    fn sign(&self, payload: &[u8]) -> Result<Vec<u8>, SignerError> {
        Ok(self
            .keypair()
            .signing_keypair()
            .sign(payload)
            .to_bytes()
            .to_vec())
    }

    fn signature_scheme(&self) -> openmls::prelude::SignatureScheme {
        openmls::prelude::SignatureScheme::ED25519
    }
}
