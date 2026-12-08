use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use zingolib::config::ChainType;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorConfig {
    pub data_dir: PathBuf,
    pub indexer: String,
    pub chain: ChainType,
    pub finality_depth: u32,
    pub rescan_depth: u32,
    pub daily_challenge_limit: u32,
    pub hourly_command_limit: u32,
    pub failed_attempt_limit: u32,
    pub lockout_seconds: i64,
    pub balance_floor_zat: u64,
    pub max_monthly_fee_zat: u64,
    pub outbox_batch_size: u32,
    pub compression_enabled: bool,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./coordinator_data"),
            indexer: "https://testnet.zec.rocks:443".to_string(),
            chain: ChainType::Testnet,
            finality_depth: 1,
            rescan_depth: 20,
            daily_challenge_limit: 100,
            hourly_command_limit: 60,
            failed_attempt_limit: 3,
            lockout_seconds: 3600,
            balance_floor_zat: 5_000_000,
            max_monthly_fee_zat: 0,
            outbox_batch_size: 16,
            compression_enabled: false,
        }
    }
}

impl CoordinatorConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(ConfigError::Read)?;
        let mut config = Self::parse(&text)?;
        if config.data_dir.is_relative() {
            if let Some(parent) = path.parent() {
                config.data_dir = parent
                    .join(&config.data_dir)
                    .components()
                    .collect::<PathBuf>();
            }
        }
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut config = Self::default();
        let mut seen = HashSet::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| ConfigError::Malformed(line.to_string()))?;
            let key = key.trim();
            let value = value.trim();
            if !seen.insert(key.to_string()) {
                return Err(ConfigError::Duplicate(key.to_string()));
            }
            if value.is_empty() {
                return Err(ConfigError::Empty(key.to_string()));
            }
            match key {
                "data_dir" => config.data_dir = PathBuf::from(value),
                "indexer" => config.indexer = value.to_string(),
                "chain" => {
                    config.chain = ChainType::try_from(value)
                        .map_err(|_| ConfigError::Chain(value.to_string()))?
                }
                "finality_depth" => config.finality_depth = parse_positive_u32(key, value)?,
                "rescan_depth" => config.rescan_depth = parse_positive_u32(key, value)?,
                "daily_challenge_limit" => {
                    config.daily_challenge_limit = parse_positive_u32(key, value)?
                }
                "hourly_command_limit" => {
                    config.hourly_command_limit = parse_positive_u32(key, value)?
                }
                "failed_attempt_limit" => {
                    config.failed_attempt_limit = parse_positive_u32(key, value)?
                }
                "lockout_seconds" => config.lockout_seconds = parse_positive_i64(key, value)?,
                "balance_floor_zat" => config.balance_floor_zat = parse_u64(key, value)?,
                "max_monthly_fee_zat" => config.max_monthly_fee_zat = parse_u64(key, value)?,
                "outbox_batch_size" => config.outbox_batch_size = parse_batch_size(key, value)?,
                "compression_enabled" => config.compression_enabled = parse_bool(key, value)?,
                other => return Err(ConfigError::UnknownKey(other.to_string())),
            }
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(ConfigError::Write)?;
        }
        let text = format!(
            "data_dir={}\nindexer={}\nchain={}\nfinality_depth={}\nrescan_depth={}\n\
             daily_challenge_limit={}\nhourly_command_limit={}\nfailed_attempt_limit={}\nlockout_seconds={}\n\
             balance_floor_zat={}\nmax_monthly_fee_zat={}\noutbox_batch_size={}\ncompression_enabled={}\n",
            self.data_dir.display(),
            self.indexer,
            self.chain,
            self.finality_depth,
            self.rescan_depth,
            self.daily_challenge_limit,
            self.hourly_command_limit,
            self.failed_attempt_limit,
            self.lockout_seconds,
            self.balance_floor_zat,
            self.max_monthly_fee_zat,
            self.outbox_batch_size,
            self.compression_enabled
        );
        fs::write(path, text).map_err(ConfigError::Write)?;
        secure(path)
    }

    pub fn default_finality_depth(chain: ChainType) -> u32 {
        match chain {
            ChainType::Mainnet => 6,
            _ => 1,
        }
    }

    pub fn default_rescan_depth(chain: ChainType) -> u32 {
        match chain {
            ChainType::Mainnet => 6,
            _ => 20,
        }
    }
}

fn parse_positive_u32(key: &str, value: &str) -> Result<u32, ConfigError> {
    let parsed = value
        .parse::<u32>()
        .map_err(|_| ConfigError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        })?;
    if parsed == 0 {
        return Err(ConfigError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(parsed)
}

fn parse_positive_i64(key: &str, value: &str) -> Result<i64, ConfigError> {
    let parsed = value
        .parse::<i64>()
        .map_err(|_| ConfigError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        })?;
    if parsed <= 0 {
        return Err(ConfigError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(parsed)
}

fn parse_batch_size(key: &str, value: &str) -> Result<u32, ConfigError> {
    let parsed = parse_positive_u32(key, value)?;
    if parsed > 64 {
        return Err(ConfigError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(parsed)
}

fn parse_u64(key: &str, value: &str) -> Result<u64, ConfigError> {
    value.parse::<u64>().map_err(|_| ConfigError::InvalidValue {
        key: key.to_string(),
        value: value.to_string(),
    })
}

fn parse_bool(key: &str, value: &str) -> Result<bool, ConfigError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ConfigError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        }),
    }
}

#[cfg(unix)]
fn secure(path: &Path) -> Result<(), ConfigError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(ConfigError::Write)
}

#[cfg(not(unix))]
fn secure(_: &Path) -> Result<(), ConfigError> {
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config: {0}")]
    Read(std::io::Error),
    #[error("failed to write config: {0}")]
    Write(std::io::Error),
    #[error("malformed line: {0}")]
    Malformed(String),
    #[error("unknown key: {0}")]
    UnknownKey(String),
    #[error("duplicate key: {0}")]
    Duplicate(String),
    #[error("empty value for: {0}")]
    Empty(String),
    #[error("invalid chain: {0}")]
    Chain(String),
    #[error("invalid {key}: {value}")]
    InvalidValue { key: String, value: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn round_trips_config_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("coordinator.conf");
        let config = CoordinatorConfig {
            data_dir: dir.path().join("data"),
            indexer: "https://example.test:443".to_string(),
            chain: ChainType::Testnet,
            finality_depth: 7,
            rescan_depth: 25,
            daily_challenge_limit: 250,
            hourly_command_limit: 30,
            failed_attempt_limit: 5,
            lockout_seconds: 900,
            balance_floor_zat: 2_000_000,
            max_monthly_fee_zat: 100_000_000,
            outbox_batch_size: 8,
            compression_enabled: true,
        };
        config.save(&path).unwrap();
        assert_eq!(CoordinatorConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn resolves_relative_data_dir_against_config() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("coordinator.conf");
        fs::write(
            &path,
            "data_dir=./data\nindexer=https://example.test:443\nchain=testnet\n",
        )
        .unwrap();
        let config = CoordinatorConfig::load(&path).unwrap();
        assert_eq!(config.data_dir, dir.path().join("data"));
    }

    #[cfg(unix)]
    #[test]
    fn saves_config_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let path = dir.path().join("coordinator.conf");
        CoordinatorConfig::default().save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn parses_depth_settings_and_defaults() {
        let absent = CoordinatorConfig::parse("indexer=https://example.test:443\n").unwrap();
        assert_eq!((absent.finality_depth, absent.rescan_depth), (1, 20));
        let present = CoordinatorConfig::parse("finality_depth=6\nrescan_depth=40\n").unwrap();
        assert_eq!((present.finality_depth, present.rescan_depth), (6, 40));
    }

    #[test]
    fn parses_safety_limits_and_defaults() {
        let absent = CoordinatorConfig::parse("indexer=https://example.test:443\n").unwrap();
        assert_eq!(
            (
                absent.daily_challenge_limit,
                absent.hourly_command_limit,
                absent.failed_attempt_limit,
                absent.lockout_seconds
            ),
            (100, 60, 3, 3600)
        );
        let present = CoordinatorConfig::parse(
            "daily_challenge_limit=5\nhourly_command_limit=8\nfailed_attempt_limit=4\nlockout_seconds=120\n",
        )
        .unwrap();
        assert_eq!(
            (
                present.daily_challenge_limit,
                present.hourly_command_limit,
                present.failed_attempt_limit,
                present.lockout_seconds
            ),
            (5, 8, 4, 120)
        );
    }

    #[test]
    fn parses_outbox_batch_size_and_defaults() {
        let absent = CoordinatorConfig::parse("indexer=https://example.test:443\n").unwrap();
        assert_eq!(absent.outbox_batch_size, 16);
        let one = CoordinatorConfig::parse("outbox_batch_size=1\n").unwrap();
        assert_eq!(one.outbox_batch_size, 1);
        let full = CoordinatorConfig::parse("outbox_batch_size=64\n").unwrap();
        assert_eq!(full.outbox_batch_size, 64);
        for bad in [
            "outbox_batch_size=0\n",
            "outbox_batch_size=65\n",
            "outbox_batch_size=ten\n",
        ] {
            assert!(matches!(
                CoordinatorConfig::parse(bad),
                Err(ConfigError::InvalidValue { .. })
            ));
        }
    }

    #[test]
    fn parses_compression_and_defaults_off() {
        let absent = CoordinatorConfig::parse("indexer=https://example.test:443\n").unwrap();
        assert!(!absent.compression_enabled);
        let enabled = CoordinatorConfig::parse("compression_enabled=true\n").unwrap();
        assert!(enabled.compression_enabled);
        let disabled = CoordinatorConfig::parse("compression_enabled=false\n").unwrap();
        assert!(!disabled.compression_enabled);
        assert!(matches!(
            CoordinatorConfig::parse("compression_enabled=yes\n"),
            Err(ConfigError::InvalidValue { .. })
        ));
    }

    #[test]
    fn parses_the_monthly_fee_ceiling() {
        let absent = CoordinatorConfig::parse("indexer=https://example.test:443\n").unwrap();
        assert_eq!(absent.max_monthly_fee_zat, 0);
        let present = CoordinatorConfig::parse("max_monthly_fee_zat=100000000\n").unwrap();
        assert_eq!(present.max_monthly_fee_zat, 100_000_000);
        assert!(matches!(
            CoordinatorConfig::parse("max_monthly_fee_zat=many\n"),
            Err(ConfigError::InvalidValue { .. })
        ));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(
            CoordinatorConfig::parse("chain=devnet\n"),
            Err(ConfigError::Chain(_))
        ));
        assert!(matches!(
            CoordinatorConfig::parse("unknown=1\n"),
            Err(ConfigError::UnknownKey(_))
        ));
        assert!(matches!(
            CoordinatorConfig::parse("not-a-line\n"),
            Err(ConfigError::Malformed(_))
        ));
        assert!(matches!(
            CoordinatorConfig::parse("indexer=a\nindexer=b\n"),
            Err(ConfigError::Duplicate(_))
        ));
        assert!(matches!(
            CoordinatorConfig::parse("indexer=\n"),
            Err(ConfigError::Empty(_))
        ));
        assert!(matches!(
            CoordinatorConfig::parse("finality_depth=ten\n"),
            Err(ConfigError::InvalidValue { .. })
        ));
        assert!(matches!(
            CoordinatorConfig::parse("finality_depth=0\n"),
            Err(ConfigError::InvalidValue { .. })
        ));
        assert!(matches!(
            CoordinatorConfig::parse("rescan_depth=0\n"),
            Err(ConfigError::InvalidValue { .. })
        ));
        for line in [
            "daily_challenge_limit=0\n",
            "daily_challenge_limit=many\n",
            "hourly_command_limit=0\n",
            "hourly_command_limit=many\n",
            "failed_attempt_limit=0\n",
            "failed_attempt_limit=many\n",
            "lockout_seconds=0\n",
            "lockout_seconds=-1\n",
            "lockout_seconds=soon\n",
        ] {
            assert!(
                matches!(
                    CoordinatorConfig::parse(line),
                    Err(ConfigError::InvalidValue { .. })
                ),
                "{line}"
            );
        }
    }

    #[test]
    fn uses_chain_specific_depth_defaults() {
        assert_eq!(
            CoordinatorConfig::default_finality_depth(ChainType::Testnet),
            1
        );
        assert_eq!(
            CoordinatorConfig::default_rescan_depth(ChainType::Testnet),
            20
        );
        assert_eq!(
            CoordinatorConfig::default_finality_depth(ChainType::Mainnet),
            6
        );
        assert_eq!(
            CoordinatorConfig::default_rescan_depth(ChainType::Mainnet),
            6
        );
    }
}
