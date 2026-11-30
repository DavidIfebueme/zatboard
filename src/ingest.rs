use std::sync::Arc;

use crate::cursor::{self, Continuity, Cursor};
use crate::store::{Store, StoreError};
use crate::transport::{InboundMemo, MemoTransport, TransportError};

#[derive(Debug, Clone, Copy)]
pub struct IngestConfig {
    pub finality_depth: u32,
    pub rescan_depth: u32,
}

pub struct Ingest {
    transport: Arc<dyn MemoTransport>,
    store: Store,
    config: IngestConfig,
}

impl Ingest {
    pub fn new(transport: Arc<dyn MemoTransport>, store: Store, config: IngestConfig) -> Self {
        Self {
            transport,
            store,
            config,
        }
    }

    pub async fn poll(&mut self) -> Result<Vec<InboundMemo>, IngestError> {
        self.transport.sync().await?;
        let synced = self.transport.synced_height().await?;
        let mut start = 0;
        if let Some(stored) = self.store.cursor()? {
            match cursor::check_continuity(self.transport.as_ref(), stored).await? {
                Continuity::Intact => start = stored.height,
                Continuity::Reorg { height, .. } => {
                    let reset = height.saturating_sub(self.config.rescan_depth);
                    let block_hash = self.transport.block_hash(reset).await?;
                    self.store.set_cursor(Cursor {
                        height: reset,
                        block_hash,
                    })?;
                    start = reset;
                }
            }
        }

        let final_height = synced.saturating_sub(self.config.finality_depth.saturating_sub(1));
        let mut memos = self.transport.received_since(start).await?;
        memos.retain(|memo| memo.height <= final_height);
        memos.sort_by(|left, right| {
            left.height
                .cmp(&right.height)
                .then_with(|| left.txid.cmp(&right.txid))
        });

        for memo in &memos {
            self.store.claim_inbound(memo)?;
        }

        if final_height > 0 && final_height >= start {
            let block_hash = self.transport.block_hash(final_height).await?;
            self.store.set_cursor(Cursor {
                height: final_height,
                block_hash,
            })?;
        }

        Ok(self.store.pending()?)
    }

    pub fn mark_processed(&self, memo: &InboundMemo) -> Result<(), IngestError> {
        self.store.mark_processed(memo).map_err(IngestError::from)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::FakeTransport;
    use tempfile::tempdir;

    fn memo(txid: &str, height: u32) -> InboundMemo {
        InboundMemo {
            txid: txid.to_string(),
            memo_key: [height as u8; 32],
            height,
            block_hash: [height as u8; 32],
            text: format!("memo-{txid}"),
        }
    }

    fn txids(memos: &[InboundMemo]) -> Vec<&str> {
        memos.iter().map(|memo| memo.txid.as_str()).collect()
    }

    #[tokio::test]
    async fn holds_memos_until_finality_and_then_advances_the_cursor() {
        let dir = tempdir().unwrap();
        let transport = FakeTransport::new("u1ingest");
        transport.set_tip(10).await;
        transport.set_block_hash(8, [8; 32]).await;
        transport.set_block_hash(9, [9; 32]).await;
        transport.push_inbound(memo("tx-9", 9)).await;
        transport.push_inbound(memo("tx-6", 6)).await;
        transport.push_inbound(memo("tx-5", 5)).await;

        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        let mut ingest = Ingest::new(
            Arc::new(transport.clone()),
            store,
            IngestConfig {
                finality_depth: 3,
                rescan_depth: 2,
            },
        );

        let first = ingest.poll().await.unwrap();
        assert_eq!(txids(&first), ["tx-5", "tx-6"]);
        for memo in &first {
            ingest.mark_processed(memo).unwrap();
        }

        transport.set_tip(11).await;
        let second = ingest.poll().await.unwrap();
        assert_eq!(txids(&second), ["tx-9"]);
    }

    #[tokio::test]
    async fn never_delivers_a_memo_twice_across_reopen() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        let transport = FakeTransport::new("u1dup");
        transport.set_tip(4).await;
        transport.set_block_hash(4, [4; 32]).await;
        transport.push_inbound(memo("tx-dup", 4)).await;
        let config = IngestConfig {
            finality_depth: 1,
            rescan_depth: 2,
        };

        {
            let mut ingest = Ingest::new(
                Arc::new(transport.clone()),
                Store::open(&path).unwrap(),
                config,
            );
            let first = ingest.poll().await.unwrap();
            assert_eq!(txids(&first), ["tx-dup"]);
            for memo in &first {
                ingest.mark_processed(memo).unwrap();
            }
            assert!(ingest.poll().await.unwrap().is_empty());
        }

        let mut ingest = Ingest::new(
            Arc::new(transport.clone()),
            Store::open(&path).unwrap(),
            config,
        );
        assert!(ingest.poll().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn reorg_resets_to_the_rescan_window() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        let transport = FakeTransport::new("u1reorg");
        transport.set_tip(30).await;
        for height in 20..=30 {
            transport.set_block_hash(height, [height as u8; 32]).await;
        }
        let store = Store::open(&path).unwrap();
        store
            .set_cursor(Cursor {
                height: 30,
                block_hash: [99; 32],
            })
            .unwrap();
        transport.push_inbound(memo("tx-reorg", 26)).await;

        let mut ingest = Ingest::new(
            Arc::new(transport.clone()),
            store,
            IngestConfig {
                finality_depth: 1,
                rescan_depth: 5,
            },
        );

        assert_eq!(txids(&ingest.poll().await.unwrap()), ["tx-reorg"]);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.cursor().unwrap(),
            Some(Cursor {
                height: 30,
                block_hash: [30; 32],
            })
        );
    }

    #[tokio::test]
    async fn redelivers_an_unmarked_memo_until_it_is_processed() {
        let dir = tempdir().unwrap();
        let transport = FakeTransport::new("u1retry");
        transport.set_tip(5).await;
        transport.set_block_hash(5, [5; 32]).await;
        transport.push_inbound(memo("tx-retry", 5)).await;
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        let mut ingest = Ingest::new(
            Arc::new(transport.clone()),
            store,
            IngestConfig {
                finality_depth: 1,
                rescan_depth: 2,
            },
        );

        let first = ingest.poll().await.unwrap();
        assert_eq!(txids(&first), ["tx-retry"]);
        let second = ingest.poll().await.unwrap();
        assert_eq!(txids(&second), ["tx-retry"]);
        ingest.mark_processed(&second[0]).unwrap();
        assert!(ingest.poll().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn does_not_move_the_cursor_backward_when_the_tip_drops() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        let transport = FakeTransport::new("u1back");
        transport.set_tip(15).await;
        transport.set_block_hash(20, [20; 32]).await;
        let store = Store::open(&path).unwrap();
        store
            .set_cursor(Cursor {
                height: 20,
                block_hash: [20; 32],
            })
            .unwrap();
        let mut ingest = Ingest::new(
            Arc::new(transport.clone()),
            store,
            IngestConfig {
                finality_depth: 1,
                rescan_depth: 2,
            },
        );

        assert!(ingest.poll().await.unwrap().is_empty());
        drop(ingest);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.cursor().unwrap(),
            Some(Cursor {
                height: 20,
                block_hash: [20; 32],
            })
        );
    }
}
