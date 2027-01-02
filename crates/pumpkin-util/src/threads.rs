//! How a host that embeds the server runs the server's threads.
//!
//! Each thread calls a hook with its role as it starts. Pumpkin knows nothing
//! about priorities: they differ per OS.

use std::sync::OnceLock;

/// What a server thread does, for the host to rank it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadRole {
    /// The tick: the ticker and the simulation pool it runs in.
    Tick,
    /// Throughput work nothing waits on per frame: world generation,
    /// compression, chunk IO and their scheduling.
    Background,
}

static HOOK: OnceLock<fn(ThreadRole)> = OnceLock::new();

/// Sets the hook, once per process; `false` if one was set already.
pub fn set_start_hook(hook: fn(ThreadRole)) -> bool {
    HOOK.set(hook).is_ok()
}

/// Called by each server thread as it starts.
pub fn started(role: ThreadRole) {
    if let Some(hook) = HOOK.get() {
        hook(role);
    }
}
