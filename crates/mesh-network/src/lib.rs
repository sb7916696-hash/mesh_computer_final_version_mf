//! Mesh network connection management.
//!
//! Provides a simple `ConnectionManager` that tracks gRPC and QUIC connections,
//! enforces a maximum connection pool size, performs health checks, and computes
//! reconnection backoff.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use thiserror::Error;

/// Supported transport protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    Grpc,
    Quic,
}

/// Lifecycle state of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    Idle,
    Connecting,
    Connected,
    Disconnected,
    Failed,
}

/// Information about a single connection.
#[derive(Debug, Clone)]
pub struct ConnectionInfo {
    pub endpoint: String,
    pub protocol: Protocol,
    pub state: ConnectionState,
    pub last_activity: Option<Instant>,
}

impl ConnectionInfo {
    pub fn new(endpoint: impl Into<String>, protocol: Protocol) -> Self {
        Self {
            endpoint: endpoint.into(),
            protocol,
            state: ConnectionState::Idle,
            last_activity: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("connection pool is full (max {max})")]
    PoolFull { max: usize },
    #[error("connection not found: {0}")]
    NotFound(String),
    #[error("connection already exists: {0}")]
    AlreadyExists(String),
    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),
}

/// Manages a pool of gRPC/QUIC connections.
pub struct ConnectionManager {
    max_connections: usize,
    connections: Mutex<HashMap<String, ConnectionInfo>>,
    /// Base delay used for exponential backoff reconnection.
    base_backoff: Duration,
    /// Maximum backoff delay.
    max_backoff: Duration,
}

impl ConnectionManager {
    pub fn new(max_connections: usize) -> Self {
        Self {
            max_connections,
            connections: Mutex::new(HashMap::new()),
            base_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(30),
        }
    }

    pub fn with_backoff(mut self, base: Duration, max: Duration) -> Self {
        self.base_backoff = base;
        self.max_backoff = max;
        self
    }

    pub fn max_connections(&self) -> usize {
        self.max_connections
    }

    pub fn connection_count(&self) -> usize {
        self.connections.lock().unwrap().len()
    }

    /// Register a new connection (idle). Returns error if pool full or duplicate.
    pub fn connect(
        &self,
        endpoint: impl Into<String>,
        protocol: Protocol,
    ) -> Result<(), NetworkError> {
        let endpoint = endpoint.into();
        if endpoint.is_empty() {
            return Err(NetworkError::InvalidEndpoint(endpoint));
        }
        let mut guard = self.connections.lock().unwrap();
        if guard.contains_key(&endpoint) {
            return Err(NetworkError::AlreadyExists(endpoint));
        }
        if guard.len() >= self.max_connections {
            return Err(NetworkError::PoolFull {
                max: self.max_connections,
            });
        }
        let mut info = ConnectionInfo::new(endpoint.clone(), protocol);
        info.state = ConnectionState::Connecting;
        guard.insert(endpoint, info);
        Ok(())
    }

    /// Mark a connection as connected and update last activity.
    pub fn mark_connected(&self, endpoint: &str) -> Result<(), NetworkError> {
        let mut guard = self.connections.lock().unwrap();
        let info = guard
            .get_mut(endpoint)
            .ok_or_else(|| NetworkError::NotFound(endpoint.to_string()))?;
        info.state = ConnectionState::Connected;
        info.last_activity = Some(Instant::now());
        Ok(())
    }

    /// Disconnect and remove a connection.
    pub fn disconnect(&self, endpoint: &str) -> Result<(), NetworkError> {
        let mut guard = self.connections.lock().unwrap();
        if guard.remove(endpoint).is_none() {
            return Err(NetworkError::NotFound(endpoint.to_string()));
        }
        Ok(())
    }

    /// Get connection info (cloned).
    pub fn get(&self, endpoint: &str) -> Option<ConnectionInfo> {
        self.connections.lock().unwrap().get(endpoint).cloned()
    }

    /// Health check: a connection is healthy if Connected and recently active
    /// (within `stale_after`). Failed/disconnected connections are reported unhealthy.
    pub fn health_check(&self, endpoint: &str, stale_after: Duration) -> bool {
        let guard = self.connections.lock().unwrap();
        match guard.get(endpoint) {
            Some(info) => {
                if info.state != ConnectionState::Connected {
                    return false;
                }
                match info.last_activity {
                    Some(t) => t.elapsed() <= stale_after,
                    None => false,
                }
            }
            None => false,
        }
    }

    /// Mark a connection as failed (e.g. after health check failure).
    pub fn mark_failed(&self, endpoint: &str) -> Result<(), NetworkError> {
        let mut guard = self.connections.lock().unwrap();
        let info = guard
            .get_mut(endpoint)
            .ok_or_else(|| NetworkError::NotFound(endpoint.to_string()))?;
        info.state = ConnectionState::Failed;
        Ok(())
    }

    /// Compute exponential backoff delay for a given attempt number (0-based).
    pub fn backoff_delay(&self, attempt: u32) -> Duration {
        let factor = 1u64.checked_shl(attempt).unwrap_or(u64::MAX);
        let ms = self.base_backoff.as_millis() as u64 * factor;
        let delay = Duration::from_millis(ms);
        if delay > self.max_backoff {
            self.max_backoff
        } else {
            delay
        }
    }

    /// Reconnect: mark failed connection as connecting again. Caller should
    /// apply `backoff_delay` between attempts.
    pub fn reconnect(&self, endpoint: &str) -> Result<(), NetworkError> {
        let mut guard = self.connections.lock().unwrap();
        let info = guard
            .get_mut(endpoint)
            .ok_or_else(|| NetworkError::NotFound(endpoint.to_string()))?;
        info.state = ConnectionState::Connecting;
        info.last_activity = None;
        Ok(())
    }

    /// Touch last activity for a connection.
    pub fn touch(&self, endpoint: &str) -> Result<(), NetworkError> {
        let mut guard = self.connections.lock().unwrap();
        let info = guard
            .get_mut(endpoint)
            .ok_or_else(|| NetworkError::NotFound(endpoint.to_string()))?;
        info.last_activity = Some(Instant::now());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_and_count() {
        let m = ConnectionManager::new(2);
        m.connect("a:1", Protocol::Grpc).unwrap();
        m.connect("b:2", Protocol::Quic).unwrap();
        assert_eq!(m.connection_count(), 2);
    }

    #[test]
    fn pool_limit_enforced() {
        let m = ConnectionManager::new(1);
        m.connect("a:1", Protocol::Grpc).unwrap();
        let err = m.connect("b:2", Protocol::Grpc).unwrap_err();
        assert!(matches!(err, NetworkError::PoolFull { max: 1 }));
    }

    #[test]
    fn duplicate_rejected() {
        let m = ConnectionManager::new(2);
        m.connect("a:1", Protocol::Grpc).unwrap();
        assert!(matches!(
            m.connect("a:1", Protocol::Grpc).unwrap_err(),
            NetworkError::AlreadyExists(_)
        ));
    }

    #[test]
    fn invalid_endpoint() {
        let m = ConnectionManager::new(2);
        assert!(matches!(
            m.connect("", Protocol::Grpc).unwrap_err(),
            NetworkError::InvalidEndpoint(_)
        ));
    }

    #[test]
    fn health_check() {
        let m = ConnectionManager::new(2);
        m.connect("a:1", Protocol::Grpc).unwrap();
        assert!(!m.health_check("a:1", Duration::from_secs(10)));
        m.mark_connected("a:1").unwrap();
        assert!(m.health_check("a:1", Duration::from_secs(10)));
        m.mark_failed("a:1").unwrap();
        assert!(!m.health_check("a:1", Duration::from_secs(10)));
    }

    #[test]
    fn backoff_exponential() {
        let m = ConnectionManager::new(2).with_backoff(Duration::from_millis(100), Duration::from_secs(1));
        assert_eq!(m.backoff_delay(0), Duration::from_millis(100));
        assert_eq!(m.backoff_delay(1), Duration::from_millis(200));
        assert_eq!(m.backoff_delay(2), Duration::from_millis(400));
        // capped
        assert_eq!(m.backoff_delay(10), Duration::from_secs(1));
    }

    #[test]
    fn reconnect_flow() {
        let m = ConnectionManager::new(2);
        m.connect("a:1", Protocol::Grpc).unwrap();
        m.mark_connected("a:1").unwrap();
        m.mark_failed("a:1").unwrap();
        m.reconnect("a:1").unwrap();
        let info = m.get("a:1").unwrap();
        assert_eq!(info.state, ConnectionState::Connecting);
    }

    #[test]
    fn disconnect_removes() {
        let m = ConnectionManager::new(2);
        m.connect("a:1", Protocol::Grpc).unwrap();
        m.disconnect("a:1").unwrap();
        assert_eq!(m.connection_count(), 0);
        assert!(m.disconnect("a:1").is_err());
    }
}