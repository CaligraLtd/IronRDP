//! Composer addition (see PATCHES.md): reports how far a connection has got,
//! so the embedder can time the connection sequence.

use std::sync::OnceLock;

static HOOK: OnceLock<fn(&'static str)> = OnceLock::new();

/// Install the function that is told each stage a connection reaches: the
/// acceptor's state names during the connection sequence, and a few points
/// after it. One hook per process; a second call is ignored. The hook runs on
/// the connection's task and must not block.
pub fn set_connection_stage_hook(hook: fn(&'static str)) {
    let _ = HOOK.set(hook);
}

pub(crate) fn report(stage: &'static str) {
    if let Some(hook) = HOOK.get() {
        hook(stage);
    }
}
