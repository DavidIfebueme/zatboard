use http::Uri;
use std::num::NonZeroU32;
use std::path::Path;
use zcash_address::ZcashAddress;
use zcash_protocol::value::Zatoshis;
use zingolib::config::{ChainType, ClientConfig, WalletConfig};
use zingolib::data::receivers::{transaction_request_from_receivers, Receiver};
use zingolib::lightclient::LightClient;
use zingolib::netutils::time::DEFAULT_REQUEST_TIMEOUT;
use zingolib::netutils::{GrpcIndexer, Indexer};
use zingolib::wallet::WalletSettings;
use zip32::AccountId;

pub struct Wallet {
    client: LightClient,
}

impl Wallet {
    pub async fn create(
        data_dir: &Path,
        indexer: &str,
        chain: ChainType,
    ) -> Result<Self, WalletError> {
        std::fs::create_dir_all(data_dir)
            .map_err(|error| WalletError::Client(error.to_string()))?;
        secure_dir(data_dir)?;
        let uri = parse_indexer(indexer)?;
        let mut grpc = GrpcIndexer::new(uri.clone())
            .await
            .map_err(|error| WalletError::Indexer(error.to_string()))?;
        let tip = grpc
            .get_latest_block(DEFAULT_REQUEST_TIMEOUT)
            .await
            .map_err(|error| WalletError::Indexer(error.to_string()))?
            .height as u32;
        let config = ClientConfig::builder()
            .set_chain_type(chain)
            .set_wallet_dir(data_dir.to_path_buf())
            .set_indexer_uri(uri)
            .set_wallet_config(WalletConfig::NewSeed {
                no_of_accounts: NonZeroU32::new(1).expect("1 is non-zero"),
                chain_height: tip,
                wallet_settings: WalletSettings::default(),
            })
            .build()
            .map_err(|error| WalletError::Config(error.to_string()))?;
        let mut client = LightClient::new(config, false)
            .await
            .map_err(|error| WalletError::Client(error.to_string()))?;
        client
            .flush()
            .await
            .map_err(|error| WalletError::Client(error.to_string()))?;
        secure_wallet(&client.wallet_path())?;
        Ok(Self { client })
    }

    pub async fn open(
        data_dir: &Path,
        indexer: &str,
        chain: ChainType,
    ) -> Result<Self, WalletError> {
        let uri = parse_indexer(indexer)?;
        let config = ClientConfig::builder()
            .set_chain_type(chain)
            .set_wallet_dir(data_dir.to_path_buf())
            .set_indexer_uri(uri)
            .set_wallet_config(WalletConfig::Read)
            .build()
            .map_err(|error| WalletError::Config(error.to_string()))?;
        let client = LightClient::new(config, false)
            .await
            .map_err(|error| WalletError::Client(error.to_string()))?;
        Ok(Self { client })
    }

    pub async fn open_offline(data_dir: &Path, chain: ChainType) -> Result<Self, WalletError> {
        let config = ClientConfig::builder()
            .set_chain_type(chain)
            .set_wallet_dir(data_dir.to_path_buf())
            .set_wallet_config(WalletConfig::Read)
            .build()
            .map_err(|error| WalletError::Config(error.to_string()))?;
        let client = LightClient::new(config, false)
            .await
            .map_err(|error| WalletError::Client(error.to_string()))?;
        Ok(Self { client })
    }

    pub async fn address(&self) -> Result<String, WalletError> {
        let addresses = self.client.unified_addresses_json().await;
        addresses
            .members()
            .next()
            .and_then(|entry| entry["encoded_address"].as_str())
            .map(str::to_string)
            .ok_or(WalletError::NoAddress)
    }

    pub async fn sync(&mut self) -> Result<(), WalletError> {
        self.client
            .sync_to_tip_and_await()
            .await
            .map_err(|error| WalletError::Sync(error.to_string()))?;
        self.client
            .flush()
            .await
            .map_err(|error| WalletError::Sync(error.to_string()))?;
        secure_wallet(&self.client.wallet_path())?;
        Ok(())
    }

    pub async fn shielded_balance_zat(&self) -> Result<u64, WalletError> {
        let balance = self
            .client
            .account_balance(AccountId::ZERO)
            .await
            .map_err(|error| WalletError::Balance(error.to_string()))?;
        let total = [
            balance.total_ironwood_balance,
            balance.total_orchard_balance,
            balance.total_sapling_balance,
        ]
        .into_iter()
        .flatten()
        .map(|value| value.into_u64())
        .sum();
        Ok(total)
    }

    pub async fn send_shielded(
        &mut self,
        to: &ZcashAddress,
        amount_zat: u64,
    ) -> Result<String, WalletError> {
        let amount =
            Zatoshis::from_u64(amount_zat).map_err(|error| WalletError::Send(error.to_string()))?;
        let receiver = Receiver {
            recipient_address: to.clone(),
            amount,
            memo: None,
        };
        let request = transaction_request_from_receivers(vec![receiver])
            .map_err(|error| WalletError::Send(format!("{error:?}")))?;
        let reports = self
            .client
            .quick_send_reported(request, AccountId::ZERO, true)
            .await
            .map_err(|error| WalletError::Send(error.to_string()))?;
        let txid = reports
            .iter()
            .next()
            .expect("non-empty report")
            .txid
            .to_string();
        self.client
            .flush()
            .await
            .map_err(|error| WalletError::Send(error.to_string()))?;
        secure_wallet(&self.client.wallet_path())?;
        Ok(txid)
    }

    pub async fn seed_phrase(&self) -> Result<String, WalletError> {
        self.client
            .recovery_info()
            .await
            .map(|info| info.seed_phrase)
            .ok_or(WalletError::NoSeed)
    }
}

fn parse_indexer(indexer: &str) -> Result<Uri, WalletError> {
    indexer
        .parse::<Uri>()
        .map_err(|error| WalletError::Indexer(error.to_string()))
}

pub fn parse_shielded_recipient(to: &str) -> Result<ZcashAddress, WalletError> {
    let address = to
        .parse::<ZcashAddress>()
        .map_err(|error| WalletError::Recipient(error.to_string()))?;
    if !address.can_receive_memo() {
        return Err(WalletError::Recipient(
            "transparent addresses are not supported".to_string(),
        ));
    }
    Ok(address)
}

#[cfg(unix)]
fn secure_dir(path: &Path) -> Result<(), WalletError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|error| WalletError::Client(error.to_string()))
}

#[cfg(not(unix))]
fn secure_dir(_: &Path) -> Result<(), WalletError> {
    Ok(())
}

#[cfg(unix)]
pub(crate) fn secure_wallet(path: &Path) -> Result<(), WalletError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| WalletError::Client(error.to_string()))
}

#[cfg(not(unix))]
fn secure_wallet(_: &Path) -> Result<(), WalletError> {
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum WalletError {
    #[error("indexer failed: {0}")]
    Indexer(String),
    #[error("wallet config failed: {0}")]
    Config(String),
    #[error("wallet failed: {0}")]
    Client(String),
    #[error("wallet has no unified address")]
    NoAddress,
    #[error("wallet has no seed phrase")]
    NoSeed,
    #[error("invalid recipient: {0}")]
    Recipient(String),
    #[error("send failed: {0}")]
    Send(String),
    #[error("sync failed: {0}")]
    Sync(String),
    #[error("balance failed: {0}")]
    Balance(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_shielded_recipients() {
        for (address, accepted) in [
            ("t1Hsc1LR8yKnbbe3twRp88p6vFfC5t7DLbs", false),
            ("tex1s2rt77ggv6q989lr49rkgzmh5slsksa9khdgte", false),
            ("not-an-address", false),
            (
                "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu",
                true,
            ),
            (
                "utest10c5kutapazdnf8ztl3pu43nkfsjx89fy3uuff8tsmxm6s86j37pe7uz94z5jhkl49pqe8yz75rlsaygexk6jpaxwx0esjr8wm5ut7d5s",
                true,
            ),
        ] {
            assert_eq!(
                parse_shielded_recipient(address).is_ok(),
                accepted,
                "{address}"
            );
        }
    }
}
