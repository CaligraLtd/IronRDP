pub use ironrdp_rdpsnd::server::{RdpsndServerHandler, RdpsndServerMessage};

use crate::ServerEventSender;

pub trait SoundServerFactory: ServerEventSender {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler>;
    /// Composer patch: shared counter of queued `RdpsndServerMessage::Wave`
    /// events, decremented as the server drains them so a slow client cannot
    /// grow the server event queue without bound.
    fn set_pending_waves(&mut self, _pending: std::sync::Arc<std::sync::atomic::AtomicUsize>) {}
}
