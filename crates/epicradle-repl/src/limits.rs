//! Per-session resource limits.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Caps applied to one REPL session. Every backend must honour all of them; the conformance suite
/// checks the ones that can be observed from outside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ReplLimits {
    /// Most heap the engine may use, in bytes.
    pub memory_bytes: usize,
    /// Most native stack the engine may use, in bytes.
    pub stack_bytes: usize,
    /// Most wall-clock time one `eval` may compute. Time spent waiting for the host (a tool call,
    /// a human approval) does not count.
    pub wall_clock_ms: u64,
    /// Most interrupt-handler ticks one `eval` may use: a portable stand-in for an instruction
    /// budget (engines call the handler every so many instructions).
    pub instruction_ticks: u64,
    /// Most bytes of console output kept for one `eval`. The rest is dropped and the result says
    /// so.
    pub output_bytes: usize,
    /// Most bytes of the JSON-encoded result value.
    pub result_bytes: usize,
    /// Most host calls one `eval` may make.
    pub host_calls: u32,
}

impl Default for ReplLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            stack_bytes: 512 * 1024,
            wall_clock_ms: 10_000,
            instruction_ticks: 50_000_000,
            output_bytes: 32 * 1024,
            result_bytes: 64 * 1024,
            host_calls: 200,
        }
    }
}

impl ReplLimits {
    /// The wall-clock cap as a [`Duration`].
    #[must_use]
    pub const fn wall_clock(&self) -> Duration {
        Duration::from_millis(self.wall_clock_ms)
    }

    /// Sets the memory cap.
    #[must_use]
    pub const fn with_memory_bytes(mut self, bytes: usize) -> Self {
        self.memory_bytes = bytes;
        self
    }

    /// Sets the wall-clock cap.
    #[must_use]
    pub const fn with_wall_clock_ms(mut self, ms: u64) -> Self {
        self.wall_clock_ms = ms;
        self
    }

    /// Sets the tick budget.
    #[must_use]
    pub const fn with_instruction_ticks(mut self, ticks: u64) -> Self {
        self.instruction_ticks = ticks;
        self
    }

    /// Sets the output cap.
    #[must_use]
    pub const fn with_output_bytes(mut self, bytes: usize) -> Self {
        self.output_bytes = bytes;
        self
    }

    /// Sets the host-call cap.
    #[must_use]
    pub const fn with_host_calls(mut self, calls: u32) -> Self {
        self.host_calls = calls;
        self
    }
}
