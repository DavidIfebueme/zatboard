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
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./coordinator_data"),
            indexer: "https://testnet.zec.rocks:443".to_string(),
            chain: ChainType::Testnet,
            finality_depth: 10,
            rescan_depth: 20,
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
                "finality_depth" => config.finality_depth = parse_depth(key, value)?,
                "rescan_depth" => config.rescan_depth = parse_depth(key, value)?,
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
            "data_dir={}\nindexer={}\nchain={}\nfinality_depth={}\nrescan_depth={}\n",
            self.data_dir.display(),
            self.indexer,
            self.chain,
            self.finality_depth,
            self.rescan_depth
        );
        fs::write(path, text).map_err(ConfigError::Write)?;
        secure(path)
    }

    pub fn default_finality_depth(chain: ChainType) -> u32 {
        match chain {
            ChainType::Mainnet => 6,
            _ => 10,
        }
    }

    pub fn default_rescan_depth(chain: ChainType) -> u32 {
        match chain {
            ChainType::Mainnet => 6,
            _ => 20,
        }
    }
}

fn parse_depth(key: &str, value: &str) -> Result<u32, ConfigError> {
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
        assert_eq!((absent.finality_depth, absent.rescan_depth), (10, 20));
        let present = CoordinatorConfig::parse("finality_depth=6\nrescan_depth=40\n").unwrap();
        assert_eq!((present.finality_depth, present.rescan_depth), (6, 40));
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
    }

    #[test]
    fn uses_chain_specific_depth_defaults() {
        assert_eq!(
            CoordinatorConfig::default_finality_depth(ChainType::Testnet),
            10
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
