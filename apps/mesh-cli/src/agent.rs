//! Talking to the local agent's loopback control API and to a coordinator.
//!
//! The CLI never executes a workload itself: every run goes through
//! `POST /v1/run` on the agent so admission and placement always happen in one
//! place. This module owns endpoint discovery (data dir, port, bearer token)
//! and the error translation that keeps failures to one actionable line.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context};
use serde::Deserialize;
use serde_json::Value;

use crate::commands::GlobalArgs;
use crate::error::{CliError, EXIT_FAILURE};

/// Agent's default loopback control port (see `mesh-agent --control-port`).
pub const DEFAULT_CONTROL_PORT: u16 = 9797;

#[derive(Debug, Deserialize)]
struct IdentityFile {
    /// Bearer token for the control API. `node_id` is accepted but unused.
    control_token: String,
}

/// Resolve the agent data directory.
///
/// Precedence: `--data-dir` flag, then `MESH_AGENT_DATA_DIR`, then `~/.mesh`.
pub fn resolve_data_dir(flag: Option<PathBuf>, env: Option<OsString>, home: PathBuf) -> PathBuf {
    if let Some(dir) = flag {
        return dir;
    }
    if let Some(value) = env {
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    home.join(".mesh")
}

/// Resolve the control port: `--port`, then `MESH_AGENT_PORT`, then 9797.
pub fn resolve_port(flag: Option<u16>, env: Option<String>) -> Result<u16, CliError> {
    if let Some(port) = flag {
        return Ok(port);
    }
    match env {
        None => Ok(DEFAULT_CONTROL_PORT),
        Some(raw) if raw.trim().is_empty() => Ok(DEFAULT_CONTROL_PORT),
        Some(raw) => raw.trim().parse::<u16>().map_err(|_| {
            CliError::new(
                EXIT_FAILURE,
                format!("MESH_AGENT_PORT must be a port number (1-65535), got {raw:?}"),
            )
        }),
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn read_control_token(data_dir: &Path, port: u16) -> Result<String, CliError> {
    let path = data_dir.join("identity.json");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(_) => return Err(CliError::agent_identity_missing(port, &path)),
    };
    let identity: IdentityFile = match serde_json::from_str(raw.trim_start_matches('\u{feff}')) {
        Ok(identity) => identity,
        Err(_) => return Err(CliError::agent_identity_missing(port, &path)),
    };
    if identity.control_token.trim().is_empty() {
        return Err(CliError::agent_identity_missing(port, &path));
    }
    Ok(identity.control_token)
}

/// An authenticated client for the agent's loopback API.
#[derive(Clone)]
pub struct AgentClient {
    http: reqwest::Client,
    base: String,
    token: String,
    pub data_dir: PathBuf,
    pub port: u16,
}

impl AgentClient {
    /// Build a client from the global flags, reading `identity.json`.
    ///
    /// This does not touch the network: callers find out the agent is down on
    /// their first request, where the error can name the exact endpoint.
    pub fn connect(global: &GlobalArgs) -> Result<Self, CliError> {
        let data_dir = resolve_data_dir(
            global.data_dir.clone(),
            std::env::var_os("MESH_AGENT_DATA_DIR"),
            home_dir(),
        );
        let port = resolve_port(global.port, std::env::var("MESH_AGENT_PORT").ok())?;
        let token = read_control_token(&data_dir, port)?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .build()
            .map_err(|error| {
                CliError::new(
                    EXIT_FAILURE,
                    format!("cannot create the HTTP client: {error}"),
                )
            })?;
        Ok(Self {
            http,
            base: format!("http://127.0.0.1:{port}"),
            token,
            data_dir,
            port,
        })
    }

    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{}", self.base, path))
            .bearer_auth(&self.token)
    }

    pub async fn get_json(&self, path: &str) -> anyhow::Result<Value> {
        let response = self
            .request(reqwest::Method::GET, path)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .with_context(|| format!("contacting mesh-agent at {}{path}", self.base))?;
        read_json(response, path, &self.data_dir).await
    }

    pub async fn post_json(&self, path: &str, body: &Value) -> anyhow::Result<Value> {
        let response = self
            .request(reqwest::Method::POST, path)
            .timeout(Duration::from_secs(15))
            .json(body)
            .send()
            .await
            .with_context(|| format!("contacting mesh-agent at {}{path}", self.base))?;
        read_json(response, path, &self.data_dir).await
    }

    /// Map a transport failure onto the exit-code contract.
    pub fn transport_err(&self, error: reqwest::Error) -> CliError {
        if error.is_connect() || error.is_timeout() {
            return CliError::agent_down(self.port);
        }
        CliError::new(
            EXIT_FAILURE,
            format!("mesh-agent request failed: {error}"),
        )
    }

    /// Map an error that may wrap a `reqwest::Error` onto the exit-code
    /// contract, keeping the `anyhow` context chain on one line.
    pub fn http_err(&self, error: anyhow::Error) -> CliError {
        if let Some(source) = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
        {
            if source.is_connect() || source.is_timeout() {
                return CliError::agent_down(self.port);
            }
        }
        CliError::new(EXIT_FAILURE, format!("{error:#}"))
    }
}

async fn read_json(
    response: reqwest::Response,
    path: &str,
    data_dir: &Path,
) -> anyhow::Result<Value> {
    let status = response.status();
    let body = response
        .text()
        .await
        .with_context(|| format!("reading the mesh-agent response for {path}"))?;

    if status == reqwest::StatusCode::UNAUTHORIZED {
        bail!(
            "mesh-agent rejected {path} (401 Unauthorized); the control token in {} \
             does not match the running agent",
            data_dir.join("identity.json").display()
        );
    }
    if !status.is_success() {
        bail!(
            "mesh-agent returned {status} for {path}: {}",
            snippet(&body)
        );
    }
    serde_json::from_str(&body)
        .with_context(|| format!("mesh-agent returned invalid JSON for {path}"))
}

fn snippet(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "(empty response)".to_string();
    }
    let shortened: String = trimmed.chars().take(200).collect();
    if trimmed.chars().count() > 200 {
        format!("{shortened}...")
    } else {
        shortened
    }
}

/// A plain HTTP client for coordinator REST endpoints (no bearer token).
#[derive(Clone)]
pub struct CoordinatorClient {
    http: reqwest::Client,
    base: String,
}

impl CoordinatorClient {
    pub fn new(base: &str) -> Result<Self, CliError> {
        let trimmed = base.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(CliError::no_coordinator());
        }
        let base = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("http://{trimmed}")
        };
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .build()
            .map_err(|error| {
                CliError::new(
                    EXIT_FAILURE,
                    format!("cannot create the HTTP client: {error}"),
                )
            })?;
        Ok(Self { http, base })
    }

    pub async fn get_json(&self, path: &str) -> anyhow::Result<Value> {
        let response = self
            .http
            .get(format!("{}{}", self.base, path))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .with_context(|| format!("contacting coordinator {}", self.base))?;
        read_coordinator_json(response, path).await
    }

    pub async fn post_json(&self, path: &str, body: &Value) -> anyhow::Result<Value> {
        let response = self
            .http
            .post(format!("{}{}", self.base, path))
            .timeout(Duration::from_secs(20))
            .json(body)
            .send()
            .await
            .with_context(|| format!("contacting coordinator {}", self.base))?;
        read_coordinator_json(response, path).await
    }

    pub fn err(&self, error: anyhow::Error) -> CliError {
        if let Some(source) = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
        {
            if source.is_connect() || source.is_timeout() {
                return CliError::coordinator_down(&self.base);
            }
        }
        CliError::new(EXIT_FAILURE, format!("{error:#}"))
    }
}

async fn read_coordinator_json(
    response: reqwest::Response,
    path: &str,
) -> anyhow::Result<Value> {
    let status = response.status();
    let body = response
        .text()
        .await
        .with_context(|| format!("reading the coordinator response for {path}"))?;
    if !status.is_success() {
        bail!(
            "coordinator returned {status} for {path}: {}",
            snippet(&body)
        );
    }
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&body)
        .with_context(|| format!("coordinator returned invalid JSON for {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_prefers_flag_then_env_then_home() {
        let home = PathBuf::from("C:/Users/example");

        let flag = resolve_data_dir(
            Some(PathBuf::from("D:/from-flag")),
            Some(OsString::from("D:/from-env")),
            home.clone(),
        );
        assert_eq!(flag, PathBuf::from("D:/from-flag"));

        let env = resolve_data_dir(None, Some(OsString::from("D:/from-env")), home.clone());
        assert_eq!(env, PathBuf::from("D:/from-env"));

        let fallback = resolve_data_dir(None, None, home.clone());
        assert_eq!(fallback, home.join(".mesh"));

        let empty_env = resolve_data_dir(None, Some(OsString::new()), home.clone());
        assert_eq!(empty_env, home.join(".mesh"));
    }

    #[test]
    fn port_precedence_and_validation() {
        assert_eq!(resolve_port(Some(1234), Some("9999".into())).unwrap(), 1234);
        assert_eq!(resolve_port(None, Some("9999".into())).unwrap(), 9999);
        assert_eq!(resolve_port(None, None).unwrap(), DEFAULT_CONTROL_PORT);
        assert_eq!(
            resolve_port(None, Some("  ".into())).unwrap(),
            DEFAULT_CONTROL_PORT
        );

        let invalid = resolve_port(None, Some("not-a-port".into())).expect_err("invalid port");
        assert_eq!(invalid.code, EXIT_FAILURE);
        assert!(invalid.message.contains("MESH_AGENT_PORT"));
    }
}
