//! Local addition, see PATCHES.md: what a client says in its GCC Client
//! Core Data about its desktop scale and the graphics pipeline.
//!
//! `ironrdp-acceptor` 0.10 decodes the MCS Connect Initial PDU and keeps the
//! keyboard layout and the desktop size from it, nothing else. The server
//! reads the same PDU a second time here, off a copy of the bytes the
//! acceptor was handed.
//!
//! `ClientCoreInfo::from_connect_initial` and `FirstPdu` are public for
//! the embedding application's tests: this crate is vendored outside the
//! workspace and its own tests do not run there.

use core::pin::Pin;
use core::task::{Context, Poll};
use std::io;
use std::sync::{Arc, Mutex};

use ironrdp_core::decode;
use ironrdp_pdu::gcc::ClientEarlyCapabilityFlags;
use ironrdp_pdu::mcs;
use ironrdp_pdu::x224::{X224, X224Data};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// A TPKT header: version 3, a reserved byte, and the length of the whole
/// packet in big-endian.
const TPKT_HEADER_LEN: usize = 4;
const TPKT_VERSION: u8 = 3;

/// The largest first PDU worth keeping. A Connect Initial with the 31
/// channels the protocol allows is under 1 KiB.
const FIRST_PDU_LIMIT: usize = 16 * 1024;

/// The scale factors of [MS-RDPBCGR] 2.2.1.3.2, in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientScaleFactors {
    /// `desktopScaleFactor`: 100 to 500.
    pub desktop_percent: u32,
    /// `deviceScaleFactor`: 100, 140 or 180.
    pub device_percent: u32,
}

/// What the server keeps of a client's GCC Client Core Data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientCoreInfo {
    /// The scale factors, when the client sent both and both are in the
    /// range the protocol allows. Either one outside it voids both.
    pub scale_factors: Option<ClientScaleFactors>,
    /// `RNS_UD_CS_SUPPORT_DYNVC_GFX_PROTOCOL`: the client will open the
    /// graphics pipeline channel once its dynamic channels are up.
    pub graphics_pipeline: bool,
}

impl ClientCoreInfo {
    /// Read an X.224-framed MCS Connect Initial PDU. `None` when the packet
    /// is something else.
    pub fn from_connect_initial(packet: &[u8]) -> Option<Self> {
        let payload = decode::<X224<X224Data<'_>>>(packet).ok()?.0;
        let initial = decode::<mcs::ConnectInitial>(payload.data.as_ref()).ok()?;
        let optional = initial.conference_create_request.into_gcc_blocks().core.optional_data;
        let scale_factors = match (optional.desktop_scale_factor, optional.device_scale_factor) {
            (Some(desktop_percent), Some(device_percent))
                if (100..=500).contains(&desktop_percent) && matches!(device_percent, 100 | 140 | 180) =>
            {
                Some(ClientScaleFactors {
                    desktop_percent,
                    device_percent,
                })
            }
            _ => None,
        };
        let graphics_pipeline = optional
            .early_capability_flags
            .is_some_and(|flags| flags.contains(ClientEarlyCapabilityFlags::SUPPORT_DYN_VC_GFX_PROTOCOL));
        Some(Self {
            scale_factors,
            graphics_pipeline,
        })
    }
}

/// The first packet a client sent on a stream, as far as it has arrived.
#[derive(Debug, Default)]
pub struct FirstPdu {
    bytes: Vec<u8>,
    closed: bool,
}

impl FirstPdu {
    /// Take the next bytes read from the stream. Everything after the first
    /// packet is dropped.
    pub fn record(&mut self, data: &[u8]) {
        if self.closed {
            return;
        }
        self.bytes.extend_from_slice(data);
        if self.bytes.first().is_some_and(|version| *version != TPKT_VERSION) {
            // Not a TPKT, so not a Connect Initial (CredSSP starts here on a
            // Hybrid connection).
            self.bytes.clear();
            self.closed = true;
            return;
        }
        if self.bytes.len() < TPKT_HEADER_LEN {
            return;
        }
        let length = usize::from(u16::from_be_bytes([self.bytes[2], self.bytes[3]]));
        if !(TPKT_HEADER_LEN..=FIRST_PDU_LIMIT).contains(&length) {
            self.bytes.clear();
            self.closed = true;
        } else if self.bytes.len() >= length {
            self.bytes.truncate(length);
            self.closed = true;
        }
    }

    /// What the packet says, once all of it has arrived.
    pub fn core_info(&self) -> Option<ClientCoreInfo> {
        if !self.closed {
            return None;
        }
        ClientCoreInfo::from_connect_initial(&self.bytes)
    }

    /// How many bytes are held.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

pub(crate) type SharedFirstPdu = Arc<Mutex<FirstPdu>>;

/// Passes a stream through and keeps a copy of the first packet read from it.
pub(crate) struct FirstPduTap<S> {
    inner: S,
    first: SharedFirstPdu,
}

impl<S> FirstPduTap<S> {
    pub(crate) fn new(inner: S, first: SharedFirstPdu) -> Self {
        Self { inner, first }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for FirstPduTap<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let filled_before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            let read = &buf.filled()[filled_before..];
            if !read.is_empty() {
                this.first
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .record(read);
            }
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FirstPduTap<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
