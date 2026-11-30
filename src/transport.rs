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

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("indexer unavailable: {0}")]
    Indexer(String),
    #[error("send rejected: {0}")]
    Send(String),
    #[error("invalid recipient: {0}")]
    Recipient(String),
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
        if to.is_empty() {
            return Err(TransportError::Recipient("empty address".to_string()));
        }
        if memo.is_empty() {
            return Err(TransportError::Send("empty memo".to_string()));
        }
        let txid = TxId(format!("fake-{}", NEXT_TX.fetch_add(1, Ordering::Relaxed)));
        let mut state = self.state.lock().await;
        state.sent.push(SentMemo {
            to: to.to_string(),
            memo: memo.to_vec(),
            txid: txid.clone(),
        });
        Ok(txid)
    }
}
