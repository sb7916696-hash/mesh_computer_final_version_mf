use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to parse config: {0}")]
    Parse(String),
    #[error("validation error: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodeConfig {
    #[serde(default = "default_name")]
    pub display_name: String,
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub auto_start: bool,
}

fn default_name() -> String {
    "Mesh-Node".into()
}
fn default_role() -> String {
    "HYBRID".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct NetworkConfig {
    #[serde(default = "d_udp")]
    pub discovery_udp_port: u16,
    #[serde(default = "d_ctrl")]
    pub control_tcp_port: u16,
    #[serde(default = "d_data")]
    pub data_udp_port: u16,
    #[serde(default = "d_fb_start")]
    pub port_fallback_start: u16,
    #[serde(default = "d_fb_end")]
    pub port_fallback_end: u16,
}

fn d_udp() -> u16 {
    50000
}
fn d_ctrl() -> u16 {
    50051
}
fn d_data() -> u16 {
    50052
}
fn d_fb_start() -> u16 {
    50100
}
fn d_fb_end() -> u16 {
    50200
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            discovery_udp_port: 50000,
            control_tcp_port: 50051,
            data_udp_port: 50052,
            port_fallback_start: 50100,
            port_fallback_end: 50200,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct DatabaseConfig {
    #[serde(default = "d_db_path")]
    pub path: String,
    #[serde(default = "d_journal")]
    pub journal_mode: String,
    #[serde(default = "d_busy")]
    pub busy_timeout_ms: u64,
}

fn d_db_path() -> String {
    "mesh-compute.db".into()
}
fn d_journal() -> String {
    "WAL".into()
}
fn d_busy() -> u64 {
    5000
}

#[derive(Debug, Clone, Deserialize)]
pub struct HarnessConfig {
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(default = "d_host")]
    pub host: String,
    #[serde(default = "d_hport")]
    pub port: u16,
    #[serde(default = "d_true")]
    pub open_default_browser: bool,
}

fn d_true() -> bool {
    true
}
fn d_host() -> String {
    "127.0.0.1".into()
}
fn d_hport() -> u16 {
    8080
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 8080,
            open_default_browser: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct MeshConfig {
    #[serde(default)]
    pub node: NodeConfig,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default)]
    pub harness: HarnessConfig,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            display_name: "Mesh-Node".into(),
            role: "HYBRID".into(),
            auto_start: true,
        }
    }
}

impl MeshConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, ConfigError> {
        toml::from_str(s).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.network.control_tcp_port == 0 {
            return Err(ConfigError::Validation("control port must be nonzero".into()));
        }
        if self.network.port_fallback_start > self.network.port_fallback_end {
            return Err(ConfigError::Validation(
                "fallback start must be <= fallback end".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_config() {
        let cfg = MeshConfig::from_toml_str("").unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.network.control_tcp_port, 50051);
        assert_eq!(cfg.harness.port, 8080);
    }

    #[test]
    fn parse_full_config() {
        let toml = r#"
[node]
display_name = "MyNode"
role = "WORKER"

[network]
control_tcp_port = 60000
"#;
        let cfg = MeshConfig::from_toml_str(toml).unwrap();
        assert_eq!(cfg.node.display_name, "MyNode");
        assert_eq!(cfg.network.control_tcp_port, 60000);
    }
}
