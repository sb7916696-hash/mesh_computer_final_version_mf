//! Class B (LLM) single-device VRAM & memory model.
//!
//! Model formula (Section 9):
//! - `weights_bytes` = GGUF file size
//! - `kv_bytes` = `2 * n_layers * n_ctx * n_kv_heads * head_dim * bytes_per_elem`
//! - `compute_overhead` = 1 GiB default
//! - Fits on one device iff `weights + kv + overhead <= vram_free - 512 MiB`

use serde::{Deserialize, Serialize};

use crate::ProfileError;

/// Default runtime compute overhead (1 GiB).
pub const DEFAULT_COMPUTE_OVERHEAD_BYTES: u64 = 1024 * 1024 * 1024;

/// Mandatory VRAM safety headroom left free on a single device (512 MiB).
pub const SINGLE_DEVICE_VRAM_RESERVE_BYTES: u64 = 512 * 1024 * 1024;

/// Parameters describing an LLM model + context configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmMemoryParams {
    pub weights_bytes: u64,
    pub n_layers: u32,
    pub n_ctx: u32,
    pub n_kv_heads: u32,
    pub head_dim: u32,
    /// Bytes per KV element (e.g., 2 for FP16, 1 for Q8_0).
    pub bytes_per_elem: u32,
    pub compute_overhead_bytes: u64,
}

impl Default for LlmMemoryParams {
    fn default() -> Self {
        Self {
            weights_bytes: 0,
            n_layers: 32,
            n_ctx: 4096,
            n_kv_heads: 8,
            head_dim: 128,
            bytes_per_elem: 2,
            compute_overhead_bytes: DEFAULT_COMPUTE_OVERHEAD_BYTES,
        }
    }
}

/// Breakdown of estimated VRAM required for serving a Class B model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmMemoryEstimate {
    pub weights_bytes: u64,
    pub kv_cache_bytes: u64,
    pub compute_overhead_bytes: u64,
    pub total_bytes: u64,
}

impl LlmMemoryParams {
    /// Compute the exact KV cache byte footprint:
    /// `2 * n_layers * n_ctx * n_kv_heads * head_dim * bytes_per_elem`.
    pub fn kv_cache_bytes(&self) -> Result<u64, ProfileError> {
        let kv: u128 = 2u128
            * u128::from(self.n_layers)
            * u128::from(self.n_ctx)
            * u128::from(self.n_kv_heads)
            * u128::from(self.head_dim)
            * u128::from(self.bytes_per_elem);
        u64::try_from(kv).map_err(|_| {
            ProfileError::InvalidMemoryModel("kv cache byte count overflows u64".into())
        })
    }

    /// Compute the full memory breakdown (`weights + kv + compute_overhead`).
    pub fn estimate(&self) -> Result<LlmMemoryEstimate, ProfileError> {
        let kv_cache_bytes = self.kv_cache_bytes()?;
        let total_bytes = self
            .weights_bytes
            .checked_add(kv_cache_bytes)
            .and_then(|s| s.checked_add(self.compute_overhead_bytes))
            .ok_or_else(|| {
                ProfileError::InvalidMemoryModel("total memory bytes overflow u64".into())
            })?;
        Ok(LlmMemoryEstimate {
            weights_bytes: self.weights_bytes,
            kv_cache_bytes,
            compute_overhead_bytes: self.compute_overhead_bytes,
            total_bytes,
        })
    }

    /// Check whether the model fits on a single device with `vram_free` bytes free:
    /// `weights + kv + overhead <= vram_free - 512 MiB`.
    pub fn fits_single_device(&self, vram_free: u64) -> Result<bool, ProfileError> {
        if vram_free < SINGLE_DEVICE_VRAM_RESERVE_BYTES {
            return Ok(false);
        }
        let est = self.estimate()?;
        Ok(est.total_bytes <= vram_free - SINGLE_DEVICE_VRAM_RESERVE_BYTES)
    }

    /// Maximum context length `n_ctx` that fits within `vram_free - 512 MiB`.
    pub fn max_context_for_vram(&self, vram_free: u64) -> Result<u32, ProfileError> {
        if vram_free < SINGLE_DEVICE_VRAM_RESERVE_BYTES {
            return Ok(0);
        }
        let usable = vram_free - SINGLE_DEVICE_VRAM_RESERVE_BYTES;
        let base = self
            .weights_bytes
            .checked_add(self.compute_overhead_bytes)
            .ok_or_else(|| {
                ProfileError::InvalidMemoryModel("weights + overhead overflow u64".into())
            })?;
        if usable <= base {
            return Ok(0);
        }
        let per_token_kv = 2u128
            * u128::from(self.n_layers)
            * u128::from(self.n_kv_heads)
            * u128::from(self.head_dim)
            * u128::from(self.bytes_per_elem);
        if per_token_kv == 0 {
            return Ok(u32::MAX);
        }
        let remaining = u128::from(usable - base);
        let max_ctx = (remaining / per_token_kv).min(u128::from(u32::MAX)) as u32;
        Ok(max_ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    #[test]
    fn exact_kv_and_total_formula() {
        let params = LlmMemoryParams {
            weights_bytes: 4 * GIB,
            n_layers: 32,
            n_ctx: 4096,
            n_kv_heads: 8,
            head_dim: 128,
            bytes_per_elem: 2,
            compute_overhead_bytes: DEFAULT_COMPUTE_OVERHEAD_BYTES,
        };
        // 2 * 32 * 4096 * 8 * 128 * 2 = 536_870_912 bytes (512 MiB)
        let est = params.estimate().unwrap();
        assert_eq!(est.kv_cache_bytes, 512 * MIB);
        assert_eq!(est.compute_overhead_bytes, GIB);
        assert_eq!(est.total_bytes, 5 * GIB + 512 * MIB);

        // Exactly vram_free - 512 MiB => total_bytes == 5.5 GiB -> needs 6 GiB free.
        assert!(params.fits_single_device(6 * GIB).unwrap());
        assert!(!params.fits_single_device(6 * GIB - 1).unwrap());
        assert!(!params.fits_single_device(256 * MIB).unwrap());
    }

    #[test]
    fn max_context_calculation_matches_fit_boundary() {
        let params = LlmMemoryParams {
            weights_bytes: 4 * GIB,
            n_layers: 32,
            n_ctx: 4096,
            n_kv_heads: 8,
            head_dim: 128,
            bytes_per_elem: 2,
            compute_overhead_bytes: DEFAULT_COMPUTE_OVERHEAD_BYTES,
        };
        let max_ctx = params.max_context_for_vram(6 * GIB).unwrap();
        assert_eq!(max_ctx, 4096);
    }
}
