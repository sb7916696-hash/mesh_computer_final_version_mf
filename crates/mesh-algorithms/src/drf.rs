//! Weighted Dominant Resource Fairness (DRF) for MULTIPLE mode (Section 10.7).
//!
//! `share_u = max over r in {cpu, mem, vram, gpu_time} of (alloc_{u,r} / capacity_r)`.
//! Among tasks in the same tier, serve the user with the smallest `share_u / weight_u`.

use std::collections::BTreeMap;

use mesh_types::ResourceRequest;
use serde::{Deserialize, Serialize};

/// 4-dimensional DRF vector matching Section 10.7: `{cpu, mem, vram, gpu_time}`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct DrfVector {
    pub cpu: f64,
    pub mem: f64,
    pub vram: f64,
    pub gpu_time: f64,
}

impl DrfVector {
    pub fn from_request(req: &ResourceRequest) -> Self {
        Self {
            cpu: req.cpu_cores.max(0.0) as f64,
            mem: req.mem_bytes as f64,
            vram: req.vram_bytes as f64,
            gpu_time: req.gpu_time_share.max(0.0) as f64,
        }
    }

    pub fn add(&self, other: &Self) -> Self {
        Self {
            cpu: self.cpu + other.cpu,
            mem: self.mem + other.mem,
            vram: self.vram + other.vram,
            gpu_time: self.gpu_time + other.gpu_time,
        }
    }

    pub fn sub_clamped(&self, other: &Self) -> Self {
        Self {
            cpu: (self.cpu - other.cpu).max(0.0),
            mem: (self.mem - other.mem).max(0.0),
            vram: (self.vram - other.vram).max(0.0),
            gpu_time: (self.gpu_time - other.gpu_time).max(0.0),
        }
    }
}

/// Compute dominant share `share_u = max_r(alloc_{u,r} / capacity_r)`.
pub fn dominant_share(alloc: &DrfVector, capacity: &DrfVector) -> f64 {
    let mut max_share = 0.0f64;
    for (a, c) in [
        (alloc.cpu, capacity.cpu),
        (alloc.mem, capacity.mem),
        (alloc.vram, capacity.vram),
        (alloc.gpu_time, capacity.gpu_time),
    ] {
        if c > 0.0 {
            max_share = max_share.max(a / c);
        } else if a > 0.0 {
            return f64::INFINITY;
        }
    }
    max_share
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UserDrfState {
    weight: f64,
    alloc: DrfVector,
}

/// Tracks per-user allocations and weights for Weighted DRF scheduling.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DrfTracker {
    pub capacity: DrfVector,
    users: BTreeMap<String, UserDrfState>,
}

impl DrfTracker {
    pub fn new(capacity: DrfVector) -> Self {
        Self {
            capacity,
            users: BTreeMap::new(),
        }
    }

    /// Update cluster total resource capacity.
    pub fn set_capacity(&mut self, capacity: DrfVector) {
        self.capacity = capacity;
    }

    /// Configure a user's weight (clamped > 0).
    pub fn set_user_weight(&mut self, user_id: impl Into<String>, weight: f64) {
        let w = if weight.is_finite() && weight > 0.0 {
            weight
        } else {
            1.0
        };
        let uid = user_id.into();
        let entry = self.users.entry(uid).or_insert(UserDrfState {
            weight: w,
            alloc: DrfVector::default(),
        });
        entry.weight = w;
    }

    /// Record resource allocation for `user_id`.
    pub fn allocate(&mut self, user_id: &str, amount: &DrfVector) {
        let entry = self
            .users
            .entry(user_id.to_string())
            .or_insert(UserDrfState {
                weight: 1.0,
                alloc: DrfVector::default(),
            });
        entry.alloc = entry.alloc.add(amount);
    }

    /// Record resource release for `user_id`.
    pub fn release(&mut self, user_id: &str, amount: &DrfVector) {
        if let Some(entry) = self.users.get_mut(user_id) {
            entry.alloc = entry.alloc.sub_clamped(amount);
        }
    }

    /// Return raw dominant share `share_u` for `user_id`.
    pub fn share(&self, user_id: &str) -> f64 {
        match self.users.get(user_id) {
            Some(u) => dominant_share(&u.alloc, &self.capacity),
            None => 0.0,
        }
    }

    /// Return weighted dominant share `share_u / weight_u` for `user_id`.
    pub fn weighted_share(&self, user_id: &str) -> f64 {
        match self.users.get(user_id) {
            Some(u) => dominant_share(&u.alloc, &self.capacity) / u.weight.max(1e-6),
            None => 0.0,
        }
    }

    /// Select the user from `eligible_users` with the smallest `share_u / weight_u`,
    /// breaking ties lexicographically by `user_id` for determinism.
    pub fn select_next_user<'a>(&self, eligible_users: &'a [String]) -> Option<&'a str> {
        let mut best: Option<(&'a str, f64)> = None;
        for uid in eligible_users {
            let ws = self.weighted_share(uid);
            let replace = match best {
                None => true,
                Some((best_uid, best_ws)) => {
                    ws < best_ws - 1e-12 || ((ws - best_ws).abs() <= 1e-12 && uid.as_str() < best_uid)
                }
            };
            if replace {
                best = Some((uid.as_str(), ws));
            }
        }
        best.map(|(u, _)| u)
    }

    /// Current allocation snapshot for `user_id`.
    pub fn user_alloc(&self, user_id: &str) -> DrfVector {
        self.users
            .get(user_id)
            .map(|u| u.alloc)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drf_prefers_smaller_weighted_share_and_converges() {
        let cap = DrfVector {
            cpu: 16.0,
            mem: 64.0,
            vram: 16.0,
            gpu_time: 2.0,
        };
        let mut drf = DrfTracker::new(cap);
        drf.set_user_weight("alice", 1.0);
        drf.set_user_weight("bob", 2.0);

        let req = DrfVector {
            cpu: 2.0,
            mem: 4.0,
            vram: 0.0,
            gpu_time: 0.0,
        };
        let users = vec!["alice".to_string(), "bob".to_string()];

        let mut alice_count = 0usize;
        let mut bob_count = 0usize;
        for _ in 0..12 {
            let chosen = drf.select_next_user(&users).unwrap().to_string();
            drf.allocate(&chosen, &req);
            if chosen == "alice" {
                alice_count += 1;
            } else {
                bob_count += 1;
            }
        }

        // Bob has weight 2x Alice, so over 12 equal allocations Bob gets ~8 and Alice ~4.
        assert_eq!(alice_count, 4);
        assert_eq!(bob_count, 8);
        assert!((drf.weighted_share("alice") - drf.weighted_share("bob")).abs() < 1e-6);
    }
}
