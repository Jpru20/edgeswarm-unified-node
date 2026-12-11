# Signed node-control wire and maintenance development

The existing EIP-191 wallet signer is reused with new domain-separated message formats. Exact task identifiers are strings (no JavaScript precision loss). Each event signature binds the original server-issued attempt, hardware/model, epoch, unique lease UUID, event kind, execution ID, sequence and SHA-256 of exact payload bytes. Existing result signatures and auth checks remain required. No caller may reconstruct a stale event's binding from the current database attempt.

The control poll is a signed, read-only request with provider wallet, hardware, local intent, nonce and time. The server response binds the nonce and current durable control revision and has a maximum 30-second validity; the caller must use an independently approved server signer and authenticated transport. A saved signed snapshot authenticates historical state but cannot provide freshness. Remote start cannot override local STOP. No signer key is embedded or provisioned by this module.

Idle provisioning has a shared state/space gate and append-only maintenance journal. The journal requires verified artifacts and a certified target before activation; it never claims success merely after a restart. The digest detects corruption, not malicious local modification. Real download, signed registry approval, rollback and supervisor wiring must use the existing production implementations. The module does not publish an enrolled node or new runtime capability.

All additions remain behind dev-tools/test gates. No customer protocol, release version, UI or production behavior is changed. Cross-language wire/transport implementation on the backend is reviewed separately; no live control endpoints are mounted.
