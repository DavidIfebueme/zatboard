use crate::transport::{MemoTransport, TransportError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub height: u32,
    pub block_hash: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continuity {
    Intact,
    Reorg {
        height: u32,
        stored: [u8; 32],
        current: [u8; 32],
    },
}

pub async fn check_continuity<T: MemoTransport + ?Sized>(
    transport: &T,
    cursor: Cursor,
) -> Result<Continuity, TransportError> {
    let current = transport.block_hash(cursor.height).await?;
    Ok(if current == cursor.block_hash {
        Continuity::Intact
    } else {
        Continuity::Reorg {
            height: cursor.height,
            stored: cursor.block_hash,
            current,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::FakeTransport;

    #[tokio::test]
    async fn reports_reorg_when_the_stored_hash_no_longer_matches() {
        let height = 42;
        let stored = [1u8; 32];
        let replacement = [2u8; 32];
        for (chain_hash, expected) in [
            (stored, Continuity::Intact),
            (
                replacement,
                Continuity::Reorg {
                    height,
                    stored,
                    current: replacement,
                },
            ),
        ] {
            let transport = FakeTransport::new("u1cursor");
            transport.set_block_hash(height, chain_hash).await;
            let result = check_continuity(
                &transport,
                Cursor {
                    height,
                    block_hash: stored,
                },
            )
            .await
            .unwrap();
            assert_eq!(result, expected);
        }
    }
}
