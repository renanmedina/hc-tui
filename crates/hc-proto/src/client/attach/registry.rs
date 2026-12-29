// Derived from herdr-core crates/herdr-core/src/server.rs and viewers.rs (Apache-2.0).

//! [`AttachConn`]: the lazy, single-flight registry a client holds per
//! endpoint — the first open connects, concurrent opens share that one
//! connect (and its one `hello`), a dead connection is rebuilt once by
//! the next open, and the last attach's end closes it all.

use super::conn::{Conn, Ticket};
use super::error::AttachError;
use crate::client::error::CallError;
use crate::client::single_flight::SingleFlight;
use crate::codec::{Reader, Writer};
use crate::endpoint::{CorePin, Endpoint};
use crate::terminal::AttachParams;
use crate::transport::{Guard, ReadHalf, WriteHalf};
use std::ffi::OsString;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};

use super::Attach;

/// One published attach connection paired with a shared temporary claim ticket.
///
/// The single-flight slot itself holds only a [`Weak<Conn>`] while this shared
/// outcome holds an `Arc<Ticket>` inside the `watch` channel for in-flight
/// waiters. If every waiter cancels after publication and before claiming its
/// own [`Ticket`], all `watch::Receiver`s drop, this lease drops to zero, and
/// `Conn::leave()` tears down the unclaimed transport automatically even while
/// [`AttachConn`] stays alive.
#[derive(Clone)]
struct PublishedConn {
    conn: Arc<Conn>,
    _lease: Arc<Ticket>,
}

/// A lazily connected shared attach connection for one endpoint: clone it
/// freely, every `attach` rides the same framed connection — one
/// transport, one `hello`, many channels. It connects on the first open
/// (concurrent opens share that one connect), rebuilds once on the first
/// open after the connection dies, and closes when its last attach ends.
/// The local Unix-socket path keeps [`Attach::connect`]; this is for
/// endpoints where the connect itself is expensive, like ssh.
#[derive(Clone)]
pub struct AttachConn {
    flight: Arc<SingleFlight<PublishedConn, AttachError, ConnectConfig, Weak<Conn>>>,
}

struct ConnectConfig {
    connect: Connect,
    /// Counts every connection this registry opens.
    stats: Arc<crate::stats::ConnStats>,
}

/// What a shared attach connection holds right now: attach calls waiting
/// for their reply, and the channel table's slots by state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AttachGauges {
    /// `terminal.attach` requests sent and not yet answered.
    pub calls_in_flight: usize,
    /// Installed attaches whose frames are routed to them.
    pub channels_live: usize,
    /// Channels whose reply arrived and whose attach is still installing.
    pub channels_held: usize,
    /// Channels closed by this client, waiting for the core's CLOSE.
    pub channels_dead: usize,
}

type PostNegotiate = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Where the shared connection's transport comes from.
enum Connect {
    /// A resolved endpoint — ssh for `Remote`, a socket for `Local`.
    Endpoint {
        endpoint: Endpoint,
        ssh_program: Option<OsString>,
    },
    /// Scripted transports for tests.
    Injected {
        connector: Connector,
        core_pin: Option<CorePin>,
        post_negotiate: Option<PostNegotiate>,
    },
}

impl ConnectConfig {
    fn core_pin(&self) -> Option<&CorePin> {
        match &self.connect {
            Connect::Endpoint { endpoint, .. } => endpoint.core_pin(),
            Connect::Injected { core_pin, .. } => core_pin.as_ref(),
        }
    }

    async fn open(&self) -> Result<PublishedConn, AttachError> {
        crate::client::check_core_pin_drifted(self.core_pin())?;
        let conn = match &self.connect {
            Connect::Endpoint {
                endpoint,
                ssh_program,
            } => Conn::connect(endpoint, ssh_program.as_deref(), &self.stats).await?,
            Connect::Injected {
                connector,
                core_pin,
                post_negotiate,
            } => {
                let parts = connector().await?;
                let conn = Conn::negotiate(
                    Reader::new(parts.read),
                    Writer::new(parts.write),
                    parts.guard,
                    core_pin.as_ref(),
                )
                .await?;
                if let Some(hook) = post_negotiate {
                    hook().await;
                }
                conn
            }
        };
        let lease = conn
            .try_claim()
            .ok_or(AttachError::Open(crate::client::Error::Closed))?;
        Ok(PublishedConn {
            conn,
            _lease: Arc::new(lease),
        })
    }
}

/// The halves an injected connector hands the connection.
#[doc(hidden)]
pub struct ConnectParts {
    /// Protocol bytes from the core.
    pub read: ReadHalf,
    /// Protocol bytes to the core.
    pub write: WriteHalf,
    /// The backend's lifetime, when there is one.
    pub guard: Option<Guard>,
}

/// Produces one transport — called again only after a death.
#[doc(hidden)]
pub type Connector = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<ConnectParts, AttachError>> + Send>>
        + Send
        + Sync,
>;

impl AttachConn {
    /// A shared attach connection lazily opened on `endpoint`.
    /// `ssh_program` overrides the `ssh` name for tests; production
    /// passes `None`.
    pub fn new(endpoint: Endpoint, ssh_program: Option<OsString>) -> AttachConn {
        AttachConn::with_stats(endpoint, ssh_program, Arc::default())
    }

    /// Like [`new`](Self::new), with every connection's transport counted
    /// into `stats`.
    pub fn with_stats(
        endpoint: Endpoint,
        ssh_program: Option<OsString>,
        stats: Arc<crate::stats::ConnStats>,
    ) -> AttachConn {
        AttachConn {
            flight: Arc::new(SingleFlight::new(ConnectConfig {
                connect: Connect::Endpoint {
                    endpoint,
                    ssh_program,
                },
                stats,
            })),
        }
    }

    /// The transport counters this connection reports into.
    pub fn stats(&self) -> Arc<crate::stats::ConnStats> {
        Arc::clone(&self.flight.connect().stats)
    }

    /// What the live connection holds right now, for diagnostics.
    pub fn gauges(&self) -> AttachGauges {
        self.flight
            .with_live(|weak| {
                weak.upgrade()
                    .filter(|conn| !conn.dead())
                    .map(|conn| conn.gauges())
            })
            .flatten()
            .unwrap_or_default()
    }

    /// A shared attach connection whose transports come from `connect`
    /// instead of an endpoint — tests inject scripted wires this way.
    #[doc(hidden)]
    pub fn with_connector<F, Fut>(connect: F) -> AttachConn
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ConnectParts, AttachError>> + Send + 'static,
    {
        AttachConn {
            flight: Arc::new(SingleFlight::new(ConnectConfig {
                connect: Connect::Injected {
                    connector: Arc::new(move || Box::pin(connect())),
                    core_pin: None,
                    post_negotiate: None,
                },
                stats: Arc::default(),
            })),
        }
    }

    /// Like [`with_connector`](Self::with_connector), attaching a [`CorePin`]
    /// and a `post_negotiate` hook invoked after `Conn::negotiate` succeeds
    /// and before `Stage::Live` publication so tests can deterministically
    /// exercise the pre-publication drift gate.
    #[doc(hidden)]
    pub fn with_connector_and_pin<F, Fut, H, HFut>(
        core_pin: CorePin,
        connect: F,
        post_negotiate: H,
    ) -> AttachConn
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ConnectParts, AttachError>> + Send + 'static,
        H: Fn() -> HFut + Send + Sync + 'static,
        HFut: Future<Output = ()> + Send + 'static,
    {
        AttachConn {
            flight: Arc::new(SingleFlight::new(ConnectConfig {
                connect: Connect::Injected {
                    connector: Arc::new(move || Box::pin(connect())),
                    core_pin: Some(core_pin),
                    post_negotiate: Some(Arc::new(move || Box::pin(post_negotiate()))),
                },
                stats: Arc::default(),
            })),
        }
    }

    fn core_pin(&self) -> Option<&CorePin> {
        self.flight.connect().core_pin()
    }

    /// One attach on the shared connection. The returned `Attach` is the
    /// same handle a dedicated [`Attach::connect`] returns: same API,
    /// same guarantees, only its channel is its own.
    ///
    /// If the cached connection transitioned to `Closing` before a claim
    /// could be taken (for example, the previous last attach detached right
    /// as this open arrived), rebuild once before sending anything on the wire.
    /// An already-sent `terminal.attach` request is never replayed.
    pub async fn attach(&self, params: &AttachParams) -> Result<Attach, AttachError> {
        for attempt in 0..2 {
            let published = self.conn().await?;
            crate::client::check_core_pin_drifted(self.core_pin())?;
            let Some(ticket) = published.conn.try_claim() else {
                let conn = Arc::clone(&published.conn);
                drop(published);
                if attempt == 0 {
                    continue;
                }
                return Err(conn.diagnose(AttachError::Call(CallError::Closed)).await);
            };
            let conn = Arc::clone(&published.conn);
            // Ownership transferred to `ticket`; drop the temporary publication
            // claim so the connection's claim count reflects only real attaches.
            drop(published);
            return match conn.attach_with_ticket(ticket, params).await {
                Err(err) => Err(conn.diagnose(err).await),
                ok => ok,
            };
        }
        unreachable!("loop returns on attempt 0 or 1")
    }

    /// Test access: entries in the live connection's channel table.
    #[doc(hidden)]
    pub fn channel_map_len(&self) -> usize {
        self.flight
            .with_live(|weak| {
                weak.upgrade()
                    .filter(|conn| !conn.dead())
                    .map(|conn| conn.channel_map_len())
            })
            .flatten()
            .unwrap_or(0)
    }

    /// Test access: attach calls registered on the live connection.
    #[doc(hidden)]
    pub fn attach_call_count(&self) -> usize {
        self.flight
            .with_live(|weak| {
                weak.upgrade()
                    .filter(|conn| !conn.dead())
                    .map(|conn| conn.attach_call_count())
            })
            .flatten()
            .unwrap_or(0)
    }

    /// The live shared connection, or one freshly established. Concurrent
    /// callers share a single connect attempt on both success and failure.
    async fn conn(&self) -> Result<PublishedConn, AttachError> {
        self.flight
            .get_or_connect(
                |weak| {
                    weak.upgrade().and_then(|conn| {
                        let lease = conn.try_claim()?;
                        Some(PublishedConn {
                            conn,
                            _lease: Arc::new(lease),
                        })
                    })
                },
                |published| Arc::downgrade(&published.conn),
                |cfg| {
                    crate::client::check_core_pin_drifted(cfg.core_pin()).map_err(AttachError::Open)
                },
                |cfg| async move { cfg.open().await },
                AttachError::clone_for_fanout,
                || AttachError::Open(crate::client::Error::Closed),
                |published| published.conn.died(None, true),
            )
            .await
    }
}
