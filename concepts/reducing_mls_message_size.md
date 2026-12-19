> Written with Codex.

# Reducing MLS message size

Device reports and metadata can be much larger than the information needed
to announce an update. Store the encrypted content on the server and send
the ciphertext hash and encryption key through MLS. The size of the MLS
message then stays independent of the report size.

## Data flow

- The sender encrypts the report or metadata with a fresh key.
- The sender hashes the encrypted bytes.
- The server stores the encrypted content in the [records table](../svalin/migrations/20261107000000_records.sql).
- The sender shares the hash and encryption key with the MLS group.
- Recipients infer the record ID from the MLS group and message content.
- Recipients fetch the encrypted record and compare its hash with the
  hash received through MLS. They decrypt it only if the hashes match.

The [record ID](../svalin/src/store/server_store/record_store.rs) identifies
the device and the kind of data. A device's report and metadata can be
replaced independently. The ID stays the same across updates. Recipients
use the hash to verify that the downloaded record matches the version
announced through MLS.

## Catching up after being offline

The server overwrites earlier versions of each record. A reconnecting
client processes all pending MLS messages first, keeping only the latest
hash and encryption key for each record ID. It then fetches each updated
record once.
