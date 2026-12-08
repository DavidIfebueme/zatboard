use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

static NEXT_TX: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxId(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMemo {
    pub txid: String,
    pub memo_key: [u8; 32],
    pub height: u32,
    pub block_hash: [u8; 32],
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMemo {
    pub to: String,
    pub memo: Vec<u8>,
    pub txid: TxId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentFee {
    pub txid: String,
    pub fee_zat: u64,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchItem {
    pub to: String,
    pub memo: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("indexer unavailable: {0}")]
    Indexer(String),
    #[error("invalid memo: {0}")]
    Memo(String),
    #[error("wallet failed: {0}")]
    Wallet(String),
    #[error("invalid recipient: {0}")]
    Recipient(String),
    #[error("broadcast outcome unknown: {0}")]
    Ambiguous(String),
    #[error("request construction failed: {0}")]
    Request(String),
    #[error("protocol violation: proposal produced {count} transactions: {txids:?}")]
    Protocol { count: usize, txids: Vec<String> },
    #[error("batch not supported: {0}")]
    Unsupported(String),
}

#[async_trait]
pub trait MemoTransport: Send + Sync {
    async fn own_address(&self) -> Result<String, TransportError>;
    async fn balance_zat(&self) -> Result<u64, TransportError>;
    async fn synced_height(&self) -> Result<u32, TransportError>;
    async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError>;
    async fn sync(&self) -> Result<(), TransportError>;
    async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError>;
    async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError>;
    async fn send_many(&self, items: &[BatchItem]) -> Result<TxId, TransportError>;
    async fn sent_fees_since(&self, _since: i64) -> Result<Vec<SentFee>, TransportError> {
        Ok(Vec::new())
    }
    fn indexer_protocol(&self) -> Option<String> {
        None
    }
}

#[derive(Debug)]
struct FakeState {
    address: String,
    balance: u64,
    tip: u32,
    blocks: HashMap<u32, [u8; 32]>,
    inbound: Vec<InboundMemo>,
    sent: Vec<SentMemo>,
    sent_fees: Vec<SentFee>,
}

#[derive(Debug, Clone)]
pub struct FakeTransport {
    state: Arc<Mutex<FakeState>>,
}

impl FakeTransport {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                address: address.into(),
                balance: 0,
                tip: 0,
                blocks: HashMap::new(),
                inbound: Vec::new(),
                sent: Vec::new(),
                sent_fees: Vec::new(),
            })),
        }
    }

    pub async fn set_balance(&self, zats: u64) {
        self.state.lock().await.balance = zats;
    }

    pub async fn set_tip(&self, height: u32) {
        self.state.lock().await.tip = height;
    }

    pub async fn set_block_hash(&self, height: u32, hash: [u8; 32]) {
        self.state.lock().await.blocks.insert(height, hash);
    }

    pub async fn push_inbound(&self, memo: InboundMemo) {
        self.state.lock().await.inbound.push(memo);
    }

    pub async fn sent(&self) -> Vec<SentMemo> {
        self.state.lock().await.sent.clone()
    }

    pub async fn push_sent_fee(&self, txid: impl Into<String>, fee_zat: u64, at: i64) {
        self.state.lock().await.sent_fees.push(SentFee {
            txid: txid.into(),
            fee_zat,
            at,
        });
    }

    pub async fn inbound_len(&self) -> usize {
        self.state.lock().await.inbound.len()
    }
}

#[async_trait]
impl MemoTransport for FakeTransport {
    async fn own_address(&self) -> Result<String, TransportError> {
        Ok(self.state.lock().await.address.clone())
    }

    async fn balance_zat(&self) -> Result<u64, TransportError> {
        Ok(self.state.lock().await.balance)
    }

    async fn synced_height(&self) -> Result<u32, TransportError> {
        Ok(self.state.lock().await.tip)
    }

    async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError> {
        let state = self.state.lock().await;
        Ok(state
            .blocks
            .get(&height)
            .copied()
            .unwrap_or([height as u8; 32]))
    }

    async fn sync(&self) -> Result<(), TransportError> {
        Ok(())
    }

    async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError> {
        let state = self.state.lock().await;
        Ok(state
            .inbound
            .iter()
            .filter(|memo| memo.height >= height)
            .cloned()
            .collect())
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
        for item in items {
            if item.to.is_empty() {
                return Err(TransportError::Recipient("empty address".to_string()));
            }
            if item.memo.is_empty() {
                return Err(TransportError::Memo("empty memo".to_string()));
            }
        }
        let txid = TxId(format!("fake-{}", NEXT_TX.fetch_add(1, Ordering::Relaxed)));
        let mut state = self.state.lock().await;
        for item in items {
            state.sent.push(SentMemo {
                to: item.to.clone(),
                memo: item.memo.clone(),
                txid: txid.clone(),
            });
        }
        Ok(txid)
    }

    async fn sent_fees_since(&self, since: i64) -> Result<Vec<SentFee>, TransportError> {
        let state = self.state.lock().await;
        Ok(state
            .sent_fees
            .iter()
            .filter(|fee| fee.at >= since)
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_batch_carries_two_distinct_memos_in_one_transaction() {
        let transport = FakeTransport::new("u1coordinator");
        let txid = transport
            .send_many(&[
                BatchItem {
                    to: "u1alice".to_string(),
                    memo: b"memo-a".to_vec(),
                },
                BatchItem {
                    to: "u1bob".to_string(),
                    memo: b"memo-b".to_vec(),
                },
            ])
            .await
            .unwrap();
        let sent = transport.sent().await;
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|memo| memo.txid == txid));
        assert_eq!(sent[0].to, "u1alice");
        assert_eq!(sent[0].memo, b"memo-a");
        assert_eq!(sent[1].to, "u1bob");
        assert_eq!(sent[1].memo, b"memo-b");
    }

    #[tokio::test]
    async fn a_batch_rejects_a_bad_item_before_sending_anything() {
        let transport = FakeTransport::new("u1coordinator");
        let error = transport
            .send_many(&[
                BatchItem {
                    to: "u1alice".to_string(),
                    memo: b"fine".to_vec(),
                },
                BatchItem {
                    to: "u1bob".to_string(),
                    memo: Vec::new(),
                },
            ])
            .await
            .unwrap_err();
        assert!(matches!(error, TransportError::Memo(_)));
        assert!(transport.sent().await.is_empty());
    }
}
