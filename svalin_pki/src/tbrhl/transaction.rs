use anyhow::Result;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha512_256};

use super::{BlockHash, BLOCK_HASH_SIZE};

pub trait Transaction: Serialize + DeserializeOwned {
    fn hash(&self) -> Result<BlockHash> {
        let serialized = rmp_serde::to_vec_named(self)?;

        let hash = Sha512_256::digest(&serialized);
        let hash: BlockHash = hash[..BLOCK_HASH_SIZE].try_into()?;

        Ok(hash)
    }
}
