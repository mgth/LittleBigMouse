//! A connection between two nodes, from the TCP connect to the keepalive.
//!
//! It comes up in two steps, because trust is decided between them:
//!
//! 1. [`connect`] or a [`Listener`] yields a [`Pending`]: TLS is done, both sides have
//!    sent `Hello`, and the caller sees the peer's fingerprint and `Hello`. Nothing
//!    else has been said — an unknown machine gets `Hello` and nothing more.
//! 2. The caller [`accept`](Pending::accept)s (sends `Paired`, waits for the peer's)
//!    or [`refuse`](Pending::refuse)s (sends `Refused`, closes). Both sides accepting
//!    makes a [`Link`].
//!
//! A `Link` runs in a task of its own and is driven through channels, so that a
//! single-threaded `select!` loop can hold many: [`Link::next`] is cancel-safe, and
//! [`LinkSender::try_input`] never waits, so relaying input never stalls the caller
//! behind a slow network. Bulk transfers ([`LinkSender::bulk`]) wait in a queue of their
//! own that is served only when nothing else is waiting, a piece at a time: see
//! [`SEND_BUFFER`] for why that alone is not enough. The keepalive (`Ping` when idle, lost after three silent
//! intervals) runs inside the link, also while the caller is slow to take its events; the
//! caller only sees the link close. A caller slow for so long that the network's buffers
//! fill still loses it: the peer cannot write any more, and gives up as on a dead link.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncWriteExt, WriteHalf};
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

use crate::identity::Identity;
use crate::tls;
use crate::wire::{self, Bulk, Control, Frame, Hello, BULK_PIECE, PROTOCOL};

#[cfg(test)]
mod tests;

type Stream = TlsStream<TcpStream>;

/// The kernel's send buffer on every link, in bytes. What the writer hands the socket
/// leaves in order, so an input frame written behind a bulk transfer waits for all the
/// bulk the kernel already holds: with the buffer the system would size for a fast
/// transfer (megabytes), a clipboard crossing would hold the pointer up for as long.
/// Kept small, the writer is held back instead, and puts the input first. 64 KiB is
/// more than a wired network holds in flight between two desks, so a transfer still
/// goes at the network's pace there; what it costs input is a few milliseconds at worst
/// on a slow Wi-Fi.
pub const SEND_BUFFER: usize = 64 * 1024;

/// Bulk pieces waiting to leave: enough to keep the network busy, few enough that a
/// transfer that is cancelled leaves little behind.
const BULK_QUEUE: usize = 8;

/// Frames read and not looked at yet. Full, the link stops reading and the network holds
/// the peer back: only what the caller is too slow to take may fill it.
const READ_QUEUE: usize = 32;

/// See [`SEND_BUFFER`]. A failure only costs a larger buffer, which is no reason to
/// refuse the link.
fn small_send_buffer(tcp: &TcpStream) {
    let _ = socket2::SockRef::from(tcp).set_send_buffer_size(SEND_BUFFER);
}

/// The timings of a link. The defaults are the protocol's; tests shrink them.
#[derive(Debug, Clone)]
pub struct Options {
    /// How long a link may stay silent before a `Ping` is sent.
    pub keepalive: Duration,
    /// How many keepalive intervals of silence from the peer mean it is gone.
    pub missed: u32,
    /// TCP connect, TLS and the `Hello` exchange, together.
    pub handshake_timeout: Duration,
    /// How long [`Pending::accept`] waits for the other side to accept — which, for a
    /// first pairing, is a user reading a fingerprint on the other machine.
    pub pairing_timeout: Duration,
    /// Frames waiting to leave. Input beyond it is refused by
    /// [`LinkSender::try_input`] rather than queued behind a stalled network.
    pub queue: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            keepalive: Duration::from_secs(1),
            missed: 3,
            handshake_timeout: Duration::from_secs(10),
            pairing_timeout: Duration::from_secs(300),
            queue: 256,
        }
    }
}

impl Options {
    fn dead_after(&self) -> Duration {
        self.keepalive * self.missed.max(1)
    }
}

/// Why a link could not be made.
#[derive(Debug)]
pub enum LinkError {
    Io(io::Error),
    /// A step took longer than the [`Options`] allow.
    Timeout(&'static str),
    /// The peer said something out of turn, or speaks another protocol version.
    Protocol(String),
    /// The peer refused this node, with its reason.
    Refused(String),
    /// The peer closed the connection before the link was up.
    Closed(String),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkError::Io(error) => write!(f, "{error}"),
            LinkError::Timeout(step) => write!(f, "timed out during {step}"),
            LinkError::Protocol(what) => write!(f, "protocol error: {what}"),
            LinkError::Refused(reason) => write!(f, "refused by the peer: {reason}"),
            LinkError::Closed(reason) => write!(f, "the peer closed the connection: {reason}"),
        }
    }
}

impl std::error::Error for LinkError {}

impl From<io::Error> for LinkError {
    fn from(error: io::Error) -> Self {
        LinkError::Io(error)
    }
}

/// Who is at the other end.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    /// The SHA-256 of the certificate it presented: its machine id.
    pub fingerprint: String,
    pub hello: Hello,
    pub address: SocketAddr,
}

/// A node accepting connections. Each one is handshaken in a task of its own, so a
/// slow or hostile client delays nobody else.
pub struct Listener {
    local_addr: SocketAddr,
    incoming: mpsc::Receiver<Result<Pending, LinkError>>,
    task: JoinHandle<()>,
}

/// Starts listening. `hello` is what this node says to everyone who connects.
pub async fn listen(
    address: impl ToSocketAddrs,
    identity: &Identity,
    hello: Hello,
    options: Options,
) -> io::Result<Listener> {
    let acceptor = TlsAcceptor::from(tls::server_config(identity)?);
    let socket = TcpListener::bind(address).await?;
    let local_addr = socket.local_addr()?;
    let (sender, incoming) = mpsc::channel(16);
    let task = tokio::spawn(async move {
        loop {
            let (tcp, address) = match socket.accept().await {
                Ok(accepted) => accepted,
                // Out of descriptors and the like: pausing keeps this from spinning
                // until whatever it is passes.
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let acceptor = acceptor.clone();
            let hello = hello.clone();
            let options = options.clone();
            let sender = sender.clone();
            tokio::spawn(async move {
                let pending = timeout(options.handshake_timeout, async {
                    tcp.set_nodelay(true)?;
                    small_send_buffer(&tcp);
                    let stream = acceptor.accept(tcp).await?;
                    handshake(TlsStream::Server(stream), address, &hello, options.clone()).await
                })
                .await
                .unwrap_or(Err(LinkError::Timeout("the handshake")));
                let _ = sender.send(pending).await;
            });
        }
    });
    Ok(Listener {
        local_addr,
        incoming,
        task,
    })
}

impl Listener {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The next connection that made it through TLS and `Hello`, or why one did not
    /// (for the log: a stranger knocking is not this node's failure). Cancel-safe.
    pub async fn next(&mut self) -> Option<Result<Pending, LinkError>> {
        self.incoming.recv().await
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Connects to a node. `hello` is what this node says.
pub async fn connect(
    address: impl ToSocketAddrs,
    identity: &Identity,
    hello: Hello,
    options: Options,
) -> Result<Pending, LinkError> {
    let connector = TlsConnector::from(tls::client_config(identity)?);
    let name = rustls::pki_types::ServerName::try_from(tls::SERVER_NAME)
        .map_err(|error| LinkError::Io(io::Error::other(error)))?;
    timeout(options.handshake_timeout, async {
        let tcp = TcpStream::connect(address).await?;
        tcp.set_nodelay(true)?;
        small_send_buffer(&tcp);
        let peer = tcp.peer_addr()?;
        let stream = connector.connect(name, tcp).await?;
        handshake(TlsStream::Client(stream), peer, &hello, options.clone()).await
    })
    .await
    .unwrap_or(Err(LinkError::Timeout("the handshake")))
}

/// Both sides say `Hello` at once and read the other's: neither waits on the other to
/// speak first, so there is no order to get wrong.
async fn handshake(
    mut stream: Stream,
    address: SocketAddr,
    hello: &Hello,
    options: Options,
) -> Result<Pending, LinkError> {
    let fingerprint = tls::peer_fingerprint(stream.get_ref().1)
        .ok_or_else(|| LinkError::Protocol("the peer presented no certificate".into()))?;
    send(&mut stream, &Control::Hello(hello.clone())).await?;
    let theirs = match wire::read_frame(&mut stream).await? {
        Frame::Control(Control::Hello(theirs)) => theirs,
        Frame::Control(Control::Refused { reason }) => return Err(LinkError::Refused(reason)),
        other => {
            return Err(LinkError::Protocol(format!(
                "expected Hello, got {}",
                describe(&other)
            )))
        }
    };
    if theirs.protocol != PROTOCOL {
        let reason = format!(
            "this node speaks protocol {PROTOCOL}, the peer protocol {}",
            theirs.protocol
        );
        let _ = send(
            &mut stream,
            &Control::Refused {
                reason: reason.clone(),
            },
        )
        .await;
        let _ = stream.shutdown().await;
        return Err(LinkError::Protocol(reason));
    }
    Ok(Pending {
        peer: PeerInfo {
            fingerprint,
            hello: theirs,
            address,
        },
        stream,
        options,
    })
}

async fn send(stream: &mut Stream, message: &Control) -> io::Result<()> {
    wire::write_frame(stream, &wire::encode_control(message)?).await
}

fn describe(frame: &Frame) -> String {
    match frame {
        Frame::Control(message) => format!("{message:?}"),
        Frame::Input(batch) => format!("an input batch of {} bytes", batch.len()),
        Frame::Bulk(piece) => format!("a piece of bulk transfer {}", piece.transfer),
    }
}

/// A connection whose peer has said who it is, waiting for this side to decide
/// whether it trusts it. Dropping it closes the connection without a word.
pub struct Pending {
    peer: PeerInfo,
    stream: Stream,
    options: Options,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending").field("peer", &self.peer).finish()
    }
}

impl Pending {
    pub fn peer(&self) -> &PeerInfo {
        &self.peer
    }

    /// Trusts the peer: says `Paired`, then waits for the peer to say it too.
    ///
    /// That wait lasts as long as the user on the other machine takes, up to
    /// [`Options::pairing_timeout`], so a caller with an event loop spawns this rather
    /// than awaiting it inline.
    pub async fn accept(mut self) -> Result<Link, LinkError> {
        if let Err(error) = send(&mut self.stream, &Control::Paired).await {
            // The peer may have refused this node and closed already: its reason, if it
            // is still there to read, says more than the broken connection does.
            let said = timeout(
                self.options.handshake_timeout,
                wire::read_frame(&mut self.stream),
            )
            .await;
            return Err(match said {
                Ok(Ok(Frame::Control(Control::Refused { reason }))) => LinkError::Refused(reason),
                _ => LinkError::Io(error),
            });
        }
        let wait = async {
            loop {
                match wire::read_frame(&mut self.stream).await {
                    Ok(Frame::Control(Control::Paired)) => return Ok(()),
                    Ok(Frame::Control(Control::Refused { reason })) => {
                        return Err(LinkError::Refused(reason))
                    }
                    Ok(Frame::Control(Control::Bye { reason })) => {
                        return Err(LinkError::Closed(reason))
                    }
                    // A newer peer may say things this one does not know; a keepalive
                    // is harmless.
                    Ok(Frame::Control(Control::Unknown | Control::Ping | Control::Pong)) => {}
                    Ok(other) => {
                        return Err(LinkError::Protocol(format!(
                            "{} before Paired",
                            describe(&other)
                        )))
                    }
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        return Err(LinkError::Closed("connection closed".into()))
                    }
                    Err(error) => return Err(LinkError::Io(error)),
                }
            }
        };
        timeout(self.options.pairing_timeout, wait)
            .await
            .unwrap_or(Err(LinkError::Timeout("pairing")))?;
        Ok(Link::start(self.peer, self.stream, self.options))
    }

    /// Does not trust the peer: says `Refused` with `reason` and closes.
    pub async fn refuse(mut self, reason: &str) {
        let refused = Control::Refused {
            reason: reason.to_owned(),
        };
        let _ = timeout(self.options.handshake_timeout, async {
            let _ = send(&mut self.stream, &refused).await;
            let _ = self.stream.shutdown().await;
            // Read what the peer still sends (its `Paired`, crossing the refusal) until it
            // closes: a connection closed with data unread is reset, and a reset can
            // throw away the `Refused` before the peer has read it — Windows does, and
            // the peer then knows only that the connection was aborted.
            while wire::read_frame(&mut self.stream).await.is_ok() {}
        })
        .await;
    }
}

/// What a link delivers.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A control message. `Ping`, `Pong`, `Bye`, a late `Hello` or `Paired` and types
    /// this build does not know are handled inside the link and never show up here.
    Control(Control),
    /// An input batch, still encoded, to relay.
    Input(Vec<u8>),
    /// A piece of a bulk transfer.
    Bulk(Bulk),
    /// The link is over; nothing follows.
    Closed(CloseReason),
}

/// How a link ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The peer said `Bye`.
    Bye(String),
    /// The peer withdrew its trust (`Refused` on a live link).
    Refused(String),
    /// The peer fell silent for [`Options::missed`] keepalive intervals, or stopped
    /// taking what was sent to it.
    Lost,
    /// The connection broke or the peer sent something that is not a frame of ours.
    Failed(String),
    /// This side closed it (`LinkSender::close`, or every handle dropped).
    Local(String),
}

/// A live link to a trusted peer.
pub struct Link {
    peer: PeerInfo,
    sender: LinkSender,
    events: mpsc::Receiver<Event>,
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link").field("peer", &self.peer).finish()
    }
}

impl Link {
    fn start(peer: PeerInfo, stream: Stream, options: Options) -> Link {
        let (outgoing, queue) = mpsc::channel(options.queue.max(1));
        let (bulk, bulk_queue) = mpsc::channel(BULK_QUEUE);
        let (events_sender, events) = mpsc::channel(options.queue.max(1));
        tokio::spawn(drive(stream, options, queue, bulk_queue, events_sender));
        Link {
            peer,
            sender: LinkSender { outgoing, bulk },
            events,
        }
    }

    pub fn peer(&self) -> &PeerInfo {
        &self.peer
    }

    /// A handle to send on this link; clone it freely.
    pub fn sender(&self) -> LinkSender {
        self.sender.clone()
    }

    /// The next thing the peer sent, or how the link ended; `None` after that.
    /// Cancel-safe.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// The parts, for a caller that merges the events of several links itself.
    pub fn into_parts(self) -> (PeerInfo, LinkSender, mpsc::Receiver<Event>) {
        (self.peer, self.sender, self.events)
    }
}

/// Why something could not be sent.
#[derive(Debug)]
pub enum SendError {
    /// The link is over.
    Closed,
    /// The queue is full: the network is not keeping up. Only [`LinkSender::try_input`]
    /// says this.
    Full,
    /// Not something a frame can carry (too large).
    Invalid(io::Error),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Closed => write!(f, "the link is closed"),
            SendError::Full => write!(f, "the link's queue is full"),
            SendError::Invalid(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SendError {}

enum Outgoing {
    Frame(Vec<u8>),
    Close(String),
}

/// The sending side of a [`Link`]. Frames leave in the order they were queued,
/// whichever method queued them.
#[derive(Clone, Debug)]
pub struct LinkSender {
    outgoing: mpsc::Sender<Outgoing>,
    /// Bulk pieces, encoded: served after everything in `outgoing`.
    bulk: mpsc::Sender<Vec<u8>>,
}

impl LinkSender {
    /// A sender of no link: everything sent fails as on a link closed. For a caller,
    /// a test mostly, that needs one before or without a link.
    pub fn closed() -> LinkSender {
        let (outgoing, _) = mpsc::channel(1);
        let (bulk, _) = mpsc::channel(1);
        LinkSender { outgoing, bulk }
    }

    /// Queues a control message, waiting for room if the queue is full.
    pub async fn control(&self, message: &Control) -> Result<(), SendError> {
        let frame = wire::encode_control(message).map_err(SendError::Invalid)?;
        self.outgoing
            .send(Outgoing::Frame(frame))
            .await
            .map_err(|_| SendError::Closed)
    }

    /// Queues an input batch, waiting for room if the queue is full.
    pub async fn input(&self, batch: &[u8]) -> Result<(), SendError> {
        let frame = wire::encode_input(batch).map_err(SendError::Invalid)?;
        self.outgoing
            .send(Outgoing::Frame(frame))
            .await
            .map_err(|_| SendError::Closed)
    }

    /// Queues an input batch if there is room, without waiting: what the relay of a
    /// thousand reports a second uses, so that a congested link costs input on that
    /// link only and never the caller's loop.
    pub fn try_input(&self, batch: &[u8]) -> Result<(), SendError> {
        let frame = wire::encode_input(batch).map_err(SendError::Invalid)?;
        self.outgoing
            .try_send(Outgoing::Frame(frame))
            .map_err(|error| match error {
                TrySendError::Full(_) => SendError::Full,
                TrySendError::Closed(_) => SendError::Closed,
            })
    }

    /// Queues `data` as the bulk transfer numbered `transfer`, in pieces, the last one
    /// marked; waits for room as the network takes them. Nothing queued by the other
    /// methods ever waits behind it: a piece leaves only when nothing else is waiting.
    /// Only for a peer that announced [`wire::CLIPBOARD_CAPABILITY`].
    ///
    /// Dropping the future stops the transfer where it is: the peer then sees no last
    /// piece, and is told why by the caller (`ClipboardAbort`).
    pub async fn bulk(&self, transfer: u64, data: &[u8]) -> Result<(), SendError> {
        let mut pieces = data.chunks(BULK_PIECE).peekable();
        if pieces.peek().is_none() {
            return self.piece(transfer, true, &[]).await;
        }
        while let Some(piece) = pieces.next() {
            self.piece(transfer, pieces.peek().is_none(), piece).await?;
        }
        Ok(())
    }

    /// Queues one piece of a bulk transfer, `last` or not; for a caller that produces
    /// the data as it goes. See [`LinkSender::bulk`].
    pub async fn piece(&self, transfer: u64, last: bool, data: &[u8]) -> Result<(), SendError> {
        let frame = wire::encode_bulk(&Bulk {
            transfer,
            last,
            data: data.to_vec(),
        })
        .map_err(SendError::Invalid)?;
        self.bulk.send(frame).await.map_err(|_| SendError::Closed)
    }

    /// Says `Bye` with `reason` after what is already queued, and closes.
    pub async fn close(&self, reason: &str) {
        let _ = self.outgoing.send(Outgoing::Close(reason.to_owned())).await;
    }

    pub fn is_closed(&self) -> bool {
        self.outgoing.is_closed()
    }
}

/// The link's task: reads in a task of its own (a frame read halfway cannot be
/// abandoned in a `select!`), writes, keeps alive, and reports how it ended.
async fn drive(
    stream: Stream,
    options: Options,
    mut outgoing: mpsc::Receiver<Outgoing>,
    mut bulk: mpsc::Receiver<Vec<u8>>,
    events: mpsc::Sender<Event>,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (frames, mut incoming) = mpsc::channel(READ_QUEUE);
    let read = Arc::new(AtomicU64::new(0));
    let counted = read.clone();
    let mut reading = tokio::spawn(async move {
        // The room first: a frame read is in the queue at once, and never lost with this task.
        while let Ok(room) = frames.reserve().await {
            let frame = wire::read_frame(&mut reader).await;
            let failed = frame.is_err();
            if !failed {
                counted.fetch_add(1, Ordering::Relaxed);
            }
            room.send(frame);
            if failed {
                break;
            }
        }
    });

    // What the caller has not had room for yet.
    let mut held = None;
    let mut reason = run(
        &mut writer,
        &options,
        &mut outgoing,
        &mut bulk,
        Incoming {
            frames: &mut incoming,
            read: &read,
            held: &mut held,
        },
        &events,
    )
    .await;
    if reason == CloseReason::Lost {
        // The peer may be back: only what is here already is heard, whatever time the caller
        // takes.
        reading.abort();
        let _ = (&mut reading).await;
    }
    // Whoever waits to send is told, without waiting for a slow caller.
    drop((outgoing, bulk));
    let _ = timeout(options.keepalive, writer.shutdown()).await;
    if let Some(event) = held {
        let _ = events.send(event).await;
    }
    // Found by writing, or by the silence, the end leaves frames to deliver: a release may
    // be among them, or why the peer left.
    if matches!(reason, CloseReason::Lost | CloseReason::Failed(_)) {
        while let Ok(Some(frame)) = timeout(options.dead_after(), incoming.recv()).await {
            match heard(frame) {
                Heard::Event(event) => {
                    let _ = events.send(event).await;
                }
                Heard::Ping | Heard::Nothing => {}
                Heard::Closed(why) => {
                    reason = why;
                    break;
                }
            }
        }
    }
    reading.abort();
    let _ = events.send(Event::Closed(reason)).await;
}

/// What a frame read, or the failure to read one, means to the link.
enum Heard {
    Event(Event),
    Ping,
    /// A sign of life, or something this build does not know.
    Nothing,
    Closed(CloseReason),
}

fn heard(frame: io::Result<Frame>) -> Heard {
    match frame {
        Ok(Frame::Input(batch)) => Heard::Event(Event::Input(batch)),
        Ok(Frame::Bulk(piece)) => Heard::Event(Event::Bulk(piece)),
        Ok(Frame::Control(message)) => match message {
            Control::Ping => Heard::Ping,
            Control::Bye { reason } => Heard::Closed(CloseReason::Bye(reason)),
            Control::Refused { reason } => Heard::Closed(CloseReason::Refused(reason)),
            Control::Pong | Control::Unknown | Control::Hello(_) | Control::Paired => {
                Heard::Nothing
            }
            message => Heard::Event(Event::Control(message)),
        },
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Heard::Closed(CloseReason::Failed("the peer closed the connection".into()))
        }
        Err(error) => Heard::Closed(CloseReason::Failed(error.to_string())),
    }
}

/// What the reading task hands the link.
struct Incoming<'a> {
    frames: &'a mut mpsc::Receiver<io::Result<Frame>>,
    /// The frames read so far, those still in `frames` included.
    read: &'a AtomicU64,
    /// An event the caller has no room for. While there is one, no other frame is looked
    /// at, so the events keep their order and what waits stays bounded.
    held: &'a mut Option<Event>,
}

/// A write that cannot finish is a peer that stopped reading: as gone as one that
/// stopped talking, and the same patience applies.
async fn write(
    writer: &mut WriteHalf<Stream>,
    frame: Vec<u8>,
    dead_after: Duration,
) -> Result<(), CloseReason> {
    match timeout(dead_after, wire::write_frame(writer, &frame)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(CloseReason::Failed(error.to_string())),
        Err(_) => Err(CloseReason::Lost),
    }
}

async fn run(
    writer: &mut WriteHalf<Stream>,
    options: &Options,
    outgoing: &mut mpsc::Receiver<Outgoing>,
    bulk: &mut mpsc::Receiver<Vec<u8>>,
    incoming: Incoming<'_>,
    events: &mpsc::Sender<Event>,
) -> CloseReason {
    let Incoming { frames, read, held } = incoming;
    let dead_after = options.dead_after();
    let control = |message: Control| wire::encode_control(&message).unwrap_or_default();

    // Ticking at half the interval keeps the peer's longest silence near one and a half
    // intervals, well inside the three it allows.
    let mut tick = tokio::time::interval(options.keepalive / 2);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The peer's silence, in ticks this side was awake for. Not a time since the last
    // frame: this task may have been held up for that long itself, by a stalled machine,
    // and would then find the peer dead at the very moment its frames are waiting to be
    // read. Counted as they are read, not as they are looked at: a caller slow to take its
    // events holds them up, and neither hides a peer that died nor passes for one.
    let mut silent_ticks: u32 = 0;
    let mut read_before = 0;
    let dead_ticks = options.missed.max(1).saturating_mul(2);
    let mut last_sent = Instant::now();
    loop {
        // In this order, first ready first served. The keepalive is ready twice a second
        // and costs nothing. What this side sends (control and input) goes before what it
        // reads, which a peer streaming a transfer at it would otherwise keep ready. What
        // it reads goes before its own bulk: two sides that both wrote bulk without
        // reading would fill each other's buffers and wait on each other for good.
        // Bulk last: a piece leaves only when nothing else is waiting.
        tokio::select! {
            biased;
            _ = tick.tick() => {
                let read_now = read.load(Ordering::Relaxed);
                if frames.len() >= READ_QUEUE {
                    // This side has stopped reading: it cannot tell.
                    silent_ticks = 0;
                } else if read_now != read_before {
                    silent_ticks = 1;
                } else if silent_ticks >= dead_ticks {
                    return CloseReason::Lost;
                } else {
                    silent_ticks += 1;
                }
                read_before = read_now;
                if last_sent.elapsed() >= options.keepalive {
                    if let Err(reason) = write(writer, control(Control::Ping), dead_after).await {
                        return reason;
                    }
                    last_sent = Instant::now();
                }
            }
            queued = outgoing.recv() => {
                let (frame, closing) = match queued {
                    Some(Outgoing::Frame(frame)) => (frame, None),
                    Some(Outgoing::Close(reason)) => {
                        (control(Control::Bye { reason: reason.clone() }), Some(reason))
                    }
                    None => {
                        let reason = "closed".to_owned();
                        (control(Control::Bye { reason: reason.clone() }), Some(reason))
                    }
                };
                let written = write(writer, frame, dead_after).await;
                if let Some(reason) = closing {
                    return CloseReason::Local(reason);
                }
                if let Err(reason) = written {
                    return reason;
                }
                last_sent = Instant::now();
            }
            // With nobody left to take it, `events.closed()` below ends the link.
            Ok(room) = events.reserve(), if held.is_some() => {
                if let Some(event) = held.take() {
                    room.send(event);
                }
            }
            frame = frames.recv(), if held.is_none() => {
                let Some(frame) = frame else {
                    return CloseReason::Failed("the reader stopped".into());
                };
                match heard(frame) {
                    // The keepalive and what this side sends go on while the event waits: a
                    // peer that heard nothing would give this side up.
                    Heard::Event(event) => {
                        if let Err(TrySendError::Full(event)) = events.try_send(event) {
                            *held = Some(event);
                        }
                    }
                    Heard::Ping => {
                        if let Err(reason) = write(writer, control(Control::Pong), dead_after).await {
                            return reason;
                        }
                        last_sent = Instant::now();
                    }
                    Heard::Nothing => {}
                    Heard::Closed(reason) => return reason,
                }
            }
            _ = events.closed() => {
                let _ = write(writer, control(Control::Bye { reason: "closed".into() }), dead_after).await;
                return CloseReason::Local("nobody listens to this link".into());
            }
            // Not while this side reads nothing: see the order above.
            Some(piece) = bulk.recv(), if held.is_none() => {
                if let Err(reason) = write(writer, piece, dead_after).await {
                    return reason;
                }
                last_sent = Instant::now();
            }
        }
    }
}
