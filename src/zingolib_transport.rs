use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use http::Uri;
use lightwallet_protocol::BlockId;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use zcash_address::ZcashAddress;
use zcash_protocol::memo::MemoBytes;
use zcash_protocol::value::Zatoshis;
use zingolib::config::{ChainType, ClientConfig, WalletConfig};
use zingolib::data::receivers::{transaction_request_from_receivers, Receiver};
use zingolib::lightclient::LightClient;
use zingolib::netutils::time::DEFAULT_REQUEST_TIMEOUT;
use zingolib::netutils::{GrpcIndexer, Indexer};
use zingolib::perspective::value_transfer::ValueTransferKind;
use zip32::AccountId;

use crate::transport::{BatchItem, InboundMemo, MemoTransport, SentFee, TransportError, TxId};
use crate::wallet::secure_wallet;

const SYNC_TIMEOUT: Duration = Duration::from_secs(300);

struct ChainView {
    indexer: GrpcIndexer,
    hashes: HashMap<u32, [u8; 32]>,
}

pub struct ZingolibTransport {
    client: Mutex<LightClient>,
    chain: Mutex<ChainView>,
    synced_height: Mutex<Option<u32>>,
    protocol: String,
}

impl ZingolibTransport {
    pub async fn open(
        data_dir: &Path,
        indexer: &str,
        chain: ChainType,
    ) -> Result<Self, TransportError> {
        let uri = parse_indexer(indexer)?;
        let config = ClientConfig::builder()
            .set_chain_type(chain)
            .set_wallet_dir(data_dir.to_path_buf())
            .set_indexer_uri(uri.clone())
            .set_wallet_config(WalletConfig::Read)
            .build()
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        let client = LightClient::new(config, false)
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        zingolib::ensure_default_crypto_provider();
        let mut indexer = GrpcIndexer::new(uri)
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        let info = indexer
            .get_lightd_info(DEFAULT_REQUEST_TIMEOUT)
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        if !protocol_supported(&info.lightwallet_protocol_version) {
            return Err(TransportError::Indexer(format!(
                "indexer reports lightwallet protocol \"{}\", 0.5.0 or later is required",
                info.lightwallet_protocol_version
            )));
        }
        Ok(Self {
            client: Mutex::new(client),
            chain: Mutex::new(ChainView {
                indexer,
                hashes: HashMap::new(),
            }),
            synced_height: Mutex::new(None),
            protocol: info.lightwallet_protocol_version.clone(),
        })
    }
}

fn parse_indexer(indexer: &str) -> Result<Uri, TransportError> {
    indexer
        .parse::<Uri>()
        .map_err(|error| TransportError::Indexer(error.to_string()))
}

pub fn protocol_supported(version: &str) -> bool {
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if major > 0 || minor >= 5)
}

#[async_trait]
impl MemoTransport for ZingolibTransport {
    async fn own_address(&self) -> Result<String, TransportError> {
        let addresses = self.client.lock().await.unified_addresses_json().await;
        addresses
            .members()
            .next()
            .and_then(|entry| entry["encoded_address"].as_str())
            .map(str::to_string)
            .ok_or_else(|| TransportError::Indexer("wallet has no unified address".to_string()))
    }

    async fn balance_zat(&self) -> Result<u64, TransportError> {
        let balance = self
            .client
            .lock()
            .await
            .account_balance(AccountId::ZERO)
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        Ok([
            balance.total_ironwood_balance,
            balance.total_orchard_balance,
            balance.total_sapling_balance,
        ]
        .into_iter()
        .flatten()
        .map(|value| value.into_u64())
        .sum())
    }

    async fn synced_height(&self) -> Result<u32, TransportError> {
        self.synced_height
            .lock()
            .await
            .ok_or_else(|| TransportError::Indexer("wallet has not been synced".to_string()))
    }

    async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError> {
        let mut chain = self.chain.lock().await;
        if let Some(hash) = chain.hashes.get(&height) {
            return Ok(*hash);
        }
        let block = chain
            .indexer
            .get_block(
                BlockId {
                    height: u64::from(height),
                    hash: Vec::new(),
                },
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        let hash: [u8; 32] = block.hash.as_slice().try_into().map_err(|_| {
            TransportError::Indexer(format!("block {height} did not report a 32-byte hash"))
        })?;
        chain.hashes.insert(height, hash);
        Ok(hash)
    }

    async fn sync(&self) -> Result<(), TransportError> {
        let mut client = self.client.lock().await;
        let result = tokio::time::timeout(SYNC_TIMEOUT, client.sync_to_tip_and_await())
            .await
            .map_err(|_| TransportError::Indexer("sync timed out".to_string()))?
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        client
            .flush()
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        secure_wallet(&client.wallet_path())
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        self.chain.lock().await.hashes.clear();
        *self.synced_height.lock().await = Some(result.sync_end_height.into());
        Ok(())
    }

    async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError> {
        let transfers = self
            .client
            .lock()
            .await
            .messages_containing(None)
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        let mut memos = Vec::new();
        for transfer in transfers.iter() {
            if transfer.kind != ValueTransferKind::Received {
                continue;
            }
            if !transfer.status.is_confirmed() {
                continue;
            }
            let transfer_height: u32 = transfer.blockheight.into();
            if transfer_height < height {
                continue;
            }
            let block_hash = self.block_hash(transfer_height).await?;
            for text in &transfer.memos {
                if text.is_empty() {
                    continue;
                }
                memos.push(InboundMemo {
                    txid: transfer.txid.to_string(),
                    memo_key: Sha256::digest(text.as_bytes()).into(),
                    height: transfer_height,
                    block_hash,
                    text: text.clone(),
                });
            }
        }
        Ok(memos)
    }

    fn indexer_protocol(&self) -> Option<String> {
        Some(self.protocol.clone())
    }

    async fn sent_fees_since(&self, since: i64) -> Result<Vec<SentFee>, TransportError> {
        let transfers = self
            .client
            .lock()
            .await
            .value_transfers(false)
            .await
            .map_err(|error| TransportError::Indexer(error.to_string()))?;
        let mut seen = HashSet::new();
        let mut fees = Vec::new();
        for transfer in transfers.iter() {
            if !matches!(transfer.kind, ValueTransferKind::Sent(_)) {
                continue;
            }
            let at = i64::from(transfer.datetime);
            if at < since {
                continue;
            }
            let Some(fee_zat) = transfer.transaction_fee else {
                continue;
            };
            let txid = transfer.txid.to_string();
            if !seen.insert(txid.clone()) {
                continue;
            }
            fees.push(SentFee { txid, fee_zat, at });
        }
        Ok(fees)
    }

    async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError> {
        self.send_many(&[BatchItem {
            to: to.to_string(),
            memo: memo.to_vec(),
        }])
        .await
    }

    async fn send_many(&self, items: &[BatchItem]) -> Result<TxId, TransportError> {
        if items.is_empty() {
            return Err(TransportError::Request("empty batch".to_string()));
        }
        let mut receivers = Vec::with_capacity(items.len());
        for item in items {
            let recipient = item
                .to
                .parse::<ZcashAddress>()
                .map_err(|error| TransportError::Recipient(error.to_string()))?;
            if !recipient.can_receive_memo() {
                return Err(TransportError::Recipient(
                    "recipient cannot receive a memo".to_string(),
                ));
            }
            if item.memo.is_empty() {
                return Err(TransportError::Memo("empty memo".to_string()));
            }
            let memo = MemoBytes::from_bytes(&item.memo)
                .map_err(|error| TransportError::Memo(error.to_string()))?;
            receivers.push(Receiver {
                recipient_address: recipient,
                amount: Zatoshis::ZERO,
                memo: Some(memo),
            });
        }
        let request = transaction_request_from_receivers(receivers)
            .map_err(|error| TransportError::Request(format!("{error:?}")))?;
        let mut client = self.client.lock().await;
        let sync = tokio::time::timeout(SYNC_TIMEOUT, client.sync_to_tip_and_await())
            .await
            .map_err(|_| TransportError::Indexer("sync timed out".to_string()))?
            .map_err(|error| TransportError::Indexer(format!("{error:?}")))?;
        client
            .flush()
            .await
            .map_err(|error| TransportError::Wallet(format!("{error:?}")))?;
        secure_wallet(&client.wallet_path())
            .map_err(|error| TransportError::Wallet(format!("{error:?}")))?;
        *self.synced_height.lock().await = Some(sync.sync_end_height.into());
        let reports = client
            .quick_send_reported(request, AccountId::ZERO, true)
            .await
            .map_err(|error| TransportError::Ambiguous(format!("{error:?}")))?;
        if reports.is_empty() {
            return Err(TransportError::Ambiguous(
                "broadcast returned no report".to_string(),
            ));
        }
        if reports.len() > 1 {
            let txids = reports
                .iter()
                .map(|report| report.txid.to_string())
                .collect::<Vec<_>>();
            return Err(TransportError::Protocol {
                count: reports.len(),
                txids,
            });
        }
        let txid = TxId(reports.first().txid.to_string());
        if let Err(error) = client.flush().await {
            eprintln!("send flush failed after broadcast: {error:?}");
        }
        if let Err(error) = secure_wallet(&client.wallet_path()) {
            eprintln!("wallet secure failed after broadcast: {error:?}");
        }
        Ok(txid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gates_the_indexer_protocol_version() {
        for (version, supported) in [
            ("v0.5.0", true),
            ("v0.6.2", true),
            ("0.5.0", true),
            ("v0.4.9", false),
            ("v1.0.0", true),
            ("garbage", false),
            ("", false),
        ] {
            assert_eq!(protocol_supported(version), supported, "{version}");
        }
    }
}
