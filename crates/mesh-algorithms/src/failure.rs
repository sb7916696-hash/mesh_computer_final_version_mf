use mesh_types::{FailureSuspicion, HeartbeatObservation, NodeId};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct HeartbeatFailureDetector {
    pub suspect_threshold_ms: i64,
    pub unreachable_threshold_ms: i64,
    last_seen: HashMap<NodeId, i64>,
}

impl Default for HeartbeatFailureDetector {
    fn default() -> Self {
        Self {
            suspect_threshold_ms: 10_000,
            unreachable_threshold_ms: 30_000,
            last_seen: HashMap::new(),
        }
    }
}

impl HeartbeatFailureDetector {
    pub fn new(suspect_ms: i64, unreachable_ms: i64) -> Self {
        Self {
            suspect_threshold_ms: suspect_ms,
            unreachable_threshold_ms: unreachable_ms,
            last_seen: HashMap::new(),
        }
    }

    pub fn observe(&mut self, obs: &HeartbeatObservation) {
        self.last_seen.insert(obs.node_id.clone(), obs.received_at_ms);
    }

    pub fn evaluate(&self, node_id: &NodeId, now_ms: i64) -> FailureSuspicion {
        match self.last_seen.get(node_id) {
            None => FailureSuspicion::Unreachable,
            Some(&last) => {
                let elapsed = now_ms - last;
                if elapsed >= self.unreachable_threshold_ms {
                    FailureSuspicion::Unreachable
                } else if elapsed >= self.suspect_threshold_ms {
                    FailureSuspicion::Suspect
                } else {
                    FailureSuspicion::Healthy
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::NodeId;

    #[test]
    fn healthy_when_recent() {
        let mut d = HeartbeatFailureDetector::default();
        let obs = HeartbeatObservation {
            node_id: NodeId("n1".into()),
            received_at_ms: 1000,
            rtt_ms: 5.0,
            jitter_ms: 1.0,
        };
        d.observe(&obs);
        assert_eq!(d.evaluate(&NodeId("n1".into()), 2000), FailureSuspicion::Healthy);
    }

    #[test]
    fn suspect_after_threshold() {
        let mut d = HeartbeatFailureDetector::default();
        let obs = HeartbeatObservation {
            node_id: NodeId("n1".into()),
            received_at_ms: 1000,
            rtt_ms: 5.0,
            jitter_ms: 1.0,
        };
        d.observe(&obs);
        assert_eq!(
            d.evaluate(&NodeId("n1".into()), 15_000),
            FailureSuspicion::Suspect
        );
    }

    #[test]
    fn unreachable_after_long() {
        let mut d = HeartbeatFailureDetector::default();
        let obs = HeartbeatObservation {
            node_id: NodeId("n1".into()),
            received_at_ms: 1000,
            rtt_ms: 5.0,
            jitter_ms: 1.0,
        };
        d.observe(&obs);
        assert_eq!(
            d.evaluate(&NodeId("n1".into()), 40_000),
            FailureSuspicion::Unreachable
        );
    }
}
