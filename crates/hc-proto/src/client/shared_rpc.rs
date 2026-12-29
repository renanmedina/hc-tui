//! The shared framed RPC opener: one lazily connected [`Client`] every
//! `OpenRpc` consumer on an endpoint rides — the watcher's refreshes,
//! the layout store and the seen writer — modeled on [`AttachConn`]'s
//! single-flight registry. Concurrent callers share one in-flight
//! connect; a live client is handed out until the wire itself dies
//! (`Client::is_closed`), then the next call rebuilds once.
//!
//! [`AttachConn`]: crate::client::AttachConn

use super::single_flight::SingleFlight;
use super::{Client, Error, check_core_pin_drifted};
use crate::endpoint::{CorePin, Endpoint};
use crate::watch::{BoxFuture, OpenRpc};
use std::ffi::OsString;
use std::sync::Arc;

/// Where the shared client's transport comes from.
enum Connect {
    /// A resolved endpoint — ssh for `Remote`, a socket for `Local`.
    Endpoint {
        endpoint: Endpoint,
        ssh_program: Option<OsString>,
        stats: Arc<crate::stats::ConnStats>,
    },
    /// Scripted openers for tests.
    Injected {
        opener: Opener,
        core_pin: Option<CorePin>,
    },
}

impl Connect {
    fn core_pin(&self) -> Option<&CorePin> {
        match self {
            Connect::Endpoint { endpoint, .. } => endpoint.core_pin(),
            Connect::Injected { core_pin, .. } => core_pin.as_ref(),
        }
    }

    async fn open(&self) -> Result<Client, Error> {
        check_core_pin_drifted(self.core_pin())?;
        match self {
            Connect::Endpoint {
                endpoint,
                ssh_program,
                stats,
            } => Client::connect_counted(endpoint, ssh_program.as_deref(), stats).await,
            Connect::Injected { opener, .. } => opener().await,
        }
    }
}

/// Produces one fully negotiated client — called again only after the
/// shared wire died.
type Opener = Arc<dyn Fn() -> BoxFuture<Result<Client, Error>> + Send + Sync>;

/// The `OpenRpc` closure the registry hands out.
fn opener(connect: Connect) -> OpenRpc {
    let flight = Arc::new(SingleFlight::<Client, Error, Connect>::new(connect));
    Arc::new(move || {
        let flight = Arc::clone(&flight);
        Box::pin(async move {
            flight
                .get_or_connect(
                    |client| (!client.is_closed()).then(|| client.clone()),
                    Clone::clone,
                    |connect| check_core_pin_drifted(connect.core_pin()),
                    |connect| async move { connect.open().await },
                    Error::clone_for_fanout,
                    || Error::Closed,
                    drop,
                )
                .await
        })
    })
}

/// The shared framed RPC connection for `endpoint`: every call returns
/// a clone of the one negotiated [`Client`] while its wire lives, so
/// the watcher's refreshes, layout actions and background seen writes
/// all multiplex onto a single transport (one ssh child, one `hello`).
/// `ssh_program` overrides the `ssh` name for tests; production passes
/// `None`.
pub fn shared_rpc(endpoint: Endpoint, ssh_program: Option<OsString>) -> OpenRpc {
    shared_rpc_counted(endpoint, ssh_program, Arc::default())
}

/// [`shared_rpc`] with every connection it opens counted into `stats`.
pub fn shared_rpc_counted(
    endpoint: Endpoint,
    ssh_program: Option<OsString>,
    stats: Arc<crate::stats::ConnStats>,
) -> OpenRpc {
    opener(Connect::Endpoint {
        endpoint,
        ssh_program,
        stats,
    })
}

/// A shared RPC opener whose clients come from `connect` instead of an
/// endpoint — tests inject scripted or counted wires this way.
#[doc(hidden)]
pub fn shared_rpc_with<F, Fut>(connect: F) -> OpenRpc
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Client, Error>> + Send + 'static,
{
    opener(Connect::Injected {
        opener: Arc::new(move || Box::pin(connect())),
        core_pin: None,
    })
}

/// Like [`shared_rpc_with`], attaching a [`CorePin`] so tests can exercise
/// drift gates deterministically against scripted openers.
#[doc(hidden)]
pub fn shared_rpc_with_pin<F, Fut>(core_pin: CorePin, connect: F) -> OpenRpc
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Client, Error>> + Send + 'static,
{
    opener(Connect::Injected {
        opener: Arc::new(move || Box::pin(connect())),
        core_pin: Some(core_pin),
    })
}
