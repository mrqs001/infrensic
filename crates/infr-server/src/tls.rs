//! The server's front door: TLS, with each agent known by its certificate.
//!
//! Every connection is TLS. A client may show a certificate of ours or none. One that shows
//! one is, for as long as that certificate lasts, the producer the certificate names. One that
//! shows none is nobody, and can do only what nobody may: fetch the authority's certificate and
//! enrol with a join token.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use axum::serve::{IncomingStream, Listener};
use rustls::ServerConfig;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::enrol;
use crate::gateway::{self, Identity};
use crate::pki::{Authority, holder_of};
use crate::store::{Registry, Store};

/// A client has this long to finish its handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Handshakes in progress at once. Past this, new connections wait to be accepted.
const HANDSHAKES: usize = 256;

/// The other end of a connection.
#[derive(Clone, Debug)]
pub struct Peer {
    pub addr: SocketAddr,
    /// Who its certificate says it is, and the last second that certificate is good for.
    pub holder: Option<(Identity, u64)>,
}

pub struct TlsListener {
    local: SocketAddr,
    ready: mpsc::Receiver<(TlsStream<TcpStream>, Peer)>,
}

impl TlsListener {
    /// Takes connections from `tcp` and hands on the ones that complete a handshake. A slow or
    /// broken handshake holds up nobody else.
    pub fn new(tcp: TcpListener, config: Arc<ServerConfig>) -> io::Result<TlsListener> {
        let local = tcp.local_addr()?;
        let (hand_on, ready) = mpsc::channel(64);
        let acceptor = TlsAcceptor::from(config);
        let room = Arc::new(Semaphore::new(HANDSHAKES));
        tokio::spawn(async move {
            loop {
                let Ok(permit) = Arc::clone(&room).acquire_owned().await else { return };
                let (stream, addr) = match tcp.accept().await {
                    Ok(accepted) => accepted,
                    Err(_) => {
                        // Out of descriptors, most likely. Not a reason to spin.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let (acceptor, hand_on) = (acceptor.clone(), hand_on.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await else { return };
                    // The handshake has checked the certificate against the authority. This reads what it says.
                    let holder = stream.get_ref().1.peer_certificates().and_then(|chain| chain.first()).and_then(|leaf| holder_of(leaf));
                    let _ = hand_on.send((stream, Peer { addr, holder })).await;
                });
            }
        });
        Ok(TlsListener { local, ready })
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = Peer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(accepted) => accepted,
            // The accepting task is gone, which it never is while the runtime lives.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(Peer { addr: self.local, holder: None })
    }
}

impl Connected<IncomingStream<'_, TlsListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, TlsListener>) -> Peer {
        stream.remote_addr().clone()
    }
}

/// Says who each request is from. A certificate that has run out since its connection was
/// made names nobody any more.
async fn identify(ConnectInfo(peer): ConnectInfo<Peer>, mut request: Request, next: Next) -> Response {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(u64::MAX, |d| d.as_secs());
    if let Some((identity, _)) = peer.holder.filter(|(_, ends)| now <= *ends) {
        request.extensions_mut().insert(identity);
    }
    next.run(request).await
}

/// Everything the server answers: batches from agents, and their enrolment.
pub fn app<S: Store + Registry>(store: Arc<S>, authority: Arc<Authority>) -> Router {
    gateway::router(Arc::clone(&store)).merge(enrol::router(store, authority)).layer(from_fn(identify))
}

/// Serves on `tcp` until the runtime stops. `names` are the names and addresses agents reach this server by.
pub async fn serve<S: Store + Registry>(tcp: TcpListener, names: &[String], store: Arc<S>, authority: Arc<Authority>) -> io::Result<()> {
    let config = authority.server_config(names).map_err(io::Error::other)?;
    let listener = TlsListener::new(tcp, config)?;
    axum::serve(listener, app(store, authority).into_make_service_with_connect_info::<Peer>()).await
}
