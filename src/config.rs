use std::fs;
use std::path::{Path, PathBuf};
use zingolib::config::ChainType;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorConfig {
    pub data_dir: PathBuf,
    pub indexer: String,
    pub chain: ChainType,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./coordinator_data"),
            indexer: "https://testnet.zec.rocks:443".to_string(),
            chain: ChainType::Testnet,
        }
    }
}

impl CoordinatorConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(ConfigError::Read)?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut config = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| ConfigError::Malformed(line.to_string()))?;
            let value = value.trim();
            match key.trim() {
                "data_dir" => config.data_dir = PathBuf::from(value),
                "indexer" => config.indexer = value.to_string(),
                "chain" => {
                    config.chain = ChainType::try_from(value)
                        .map_err(|_| ConfigError::Chain(value.to_string()))?
                }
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
            "data_dir={}\nindexer={}\nchain={}\n",
            self.data_dir.display(),
            self.indexer,
            self.chain
        );
        fs::write(path, text).map_err(ConfigError::Write)
    }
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
    #[error("invalid chain: {0}")]
    Chain(String),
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
            data_dir: PathBuf::from("./data"),
            indexer: "https://example.test:443".to_string(),
            chain: ChainType::Testnet,
        };
        config.save(&path).unwrap();
        assert_eq!(CoordinatorConfig::load(&path).unwrap(), config);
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
    }
}
