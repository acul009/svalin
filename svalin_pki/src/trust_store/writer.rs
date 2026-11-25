use crate::{
    Certificate, Credential,
    secure_chain::{CheckedBlock, UncheckedBlock},
};

use super::reader::TrustStoreReader;
use super::{CheckBlockError, CreateBlockError, Transaction};

pub struct TrustStoreWriter {
    reader: TrustStoreReader,
}

impl TrustStoreWriter {
    pub fn reader(&self) -> TrustStoreReader {
        self.reader.clone()
    }

    pub fn as_reader(&self) -> &TrustStoreReader {
        &self.reader
    }

    pub fn check(
        &mut self,
        block: UncheckedBlock<Transaction>,
    ) -> Result<CheckedBlock<Transaction>, CheckBlockError> {
        self.reader.inner.write().unwrap().check(block)
    }

    pub fn apply(&mut self, block: CheckedBlock<Transaction>) {
        self.reader.inner.write().unwrap().apply(block);
    }

    pub fn add(
        &mut self,
        certificate: Certificate,
        credential: &Credential,
    ) -> Result<CheckedBlock<Transaction>, CreateBlockError> {
        self.reader.inner.write().unwrap().add(certificate, credential)
    }

    pub fn enable_real_time_ratchet(&mut self) {
        self.reader.inner.write().unwrap().enable_real_time_ratchet();
    }
}
