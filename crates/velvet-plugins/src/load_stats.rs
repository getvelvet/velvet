//! Process-wide plugin-load counters.
//!
//! Benchmarks and tests read these to prove *how* a load happened (how many
//! Cranelift compilations, how many `.cwasm` cache loads, how many engines)
//! instead of inferring it from wall time. They are plain relaxed atomics and
//! cost nothing on the guest-call path: only engine construction and
//! component compilation/deserialization touch them.

use std::sync::atomic::{AtomicU64, Ordering};

static CRANELIFT_COMPILES: AtomicU64 = AtomicU64::new(0);
static CWASM_DESERIALIZES: AtomicU64 = AtomicU64::new(0);
static ENGINES_BUILT: AtomicU64 = AtomicU64::new(0);

/// Snapshot of the process-wide load counters (see [`load_counters`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadCounters {
    /// Components compiled from Wasm with Cranelift.
    pub cranelift_compiles: u64,
    /// Precompiled `.cwasm` artifacts loaded from the on-disk cache in place
    /// of a compilation.
    pub cwasm_deserializes: u64,
    /// Wasmtime engines constructed.
    pub engines_built: u64,
}

impl LoadCounters {
    /// Counters accumulated since `earlier`.
    pub fn since(&self, earlier: &LoadCounters) -> LoadCounters {
        LoadCounters {
            cranelift_compiles: self
                .cranelift_compiles
                .saturating_sub(earlier.cranelift_compiles),
            cwasm_deserializes: self
                .cwasm_deserializes
                .saturating_sub(earlier.cwasm_deserializes),
            engines_built: self.engines_built.saturating_sub(earlier.engines_built),
        }
    }
}

/// Current process-wide load counters.
#[doc(hidden)]
pub fn load_counters() -> LoadCounters {
    LoadCounters {
        cranelift_compiles: CRANELIFT_COMPILES.load(Ordering::Relaxed),
        cwasm_deserializes: CWASM_DESERIALIZES.load(Ordering::Relaxed),
        engines_built: ENGINES_BUILT.load(Ordering::Relaxed),
    }
}

pub(crate) fn note_cranelift_compile() {
    CRANELIFT_COMPILES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_cwasm_deserialize() {
    CWASM_DESERIALIZES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_engine_built() {
    ENGINES_BUILT.fetch_add(1, Ordering::Relaxed);
}
