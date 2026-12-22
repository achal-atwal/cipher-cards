//! The room wire protocol: [`Request`] and [`Response`] frames over libp2p request-response,
//! with a size cap checked before a frame is buffered.

use std::io;

use async_trait::async_trait;
use cipher_cards_core::{GameId, LogEntry};
use cipher_cards_protocol::{
    decode, encode, HandoverMotion, KickMotion, RoomGenesis, RoomId, Signature, SignedCheckpoint,
    TimeoutMotion, MAX_ENVELOPE_BYTES,
};
use futures::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p::request_response;
use libp2p::StreamProtocol;
use serde::{Deserialize, Serialize};

/// The libp2p protocol name of the room protocol; the version follows
/// [`PROTOCOL_VERSION`](cipher_cards_protocol::PROTOCOL_VERSION).
pub const PROTOCOL: StreamProtocol = StreamProtocol::new("/cipher-cards/room/1");

/// Largest frame (encoded [`Request`] or [`Response`]) a peer reads or writes: one maximal
/// envelope ([`MAX_ENVELOPE_BYTES`]) plus room for framing and a log chunk's entry headers.
/// The length prefix is checked against it before anything is buffered.
pub const MAX_FRAME_BYTES: usize = MAX_ENVELOPE_BYTES + (64 << 10);

/// A message one peer sends another and answers with a [`Response`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// To the host: subscribe to the room's sequenced envelopes; answered with
    /// [`Response::Room`], or [`Response::Busy`] while the node is taking over as host.
    Hello {
        /// The addresses this peer listens on (encoded multiaddrs, at most
        /// [`MAX_PEER_ADDRS`] are kept), so it can be reached if it becomes the host.
        addrs: Vec<Vec<u8>>,
        /// Entries in this peer's log: a node taking over catches up from the longest.
        len: u64,
    },
    /// To the host: the log entries from `from` on, as many as fit in one frame; answered
    /// with [`Response::Log`], or with the first [`Response::Snapshot`] chunk if the host
    /// trimmed entry `from` (the log then continues after the snapshot). A peer answers it
    /// too, from its own log, for the node it follows (a node taking over catches up from
    /// its peers).
    FetchLog {
        /// First entry wanted.
        from: u64,
    },
    /// To the host: an encoded [`SignedEnvelope`](cipher_cards_protocol::SignedEnvelope) to
    /// order; answered with [`Response::Accepted`], [`Response::Stale`] or
    /// [`Response::Rejected`].
    Submit(Vec<u8>),
    /// From the host: an accepted envelope, in log order by its `seq` (requests may arrive
    /// out of order); answered with [`Response::Ack`].
    Sequenced(Vec<u8>),
    /// From the host: co-sign a motion it proposed; answered with [`Response::Endorsed`] or
    /// [`Response::Refused`].
    Endorse(Motion),
    /// To the host: this seat's signature on the hand-end checkpoint at log entry `seq`;
    /// answered with [`Response::Ack`].
    CheckpointSig {
        /// The hand's last log entry.
        seq: u64,
        /// The seat's signature on the checkpoint.
        sig: Signature,
    },
    /// From the host: a hand-end checkpoint signed by every voter; answered with
    /// [`Response::Ack`].
    Checkpoint(Box<SignedCheckpoint>),
    /// To any node: describe the room it hosts (room browsing); answered with
    /// [`Response::Info`] by a host and [`Response::Unwanted`] by anyone else. Does not
    /// subscribe.
    Describe,
    /// From the host: the address book of the room's peers, the host's own included, so
    /// they can reach whoever takes over; answered with [`Response::Ack`].
    Peers(Vec<PeerAddrs>),
    /// To the host: this peer's listen addresses changed since its `Hello` (a relay
    /// reservation came through or was lost, an external address was confirmed or
    /// expired; M6); answered with [`Response::Ack`], and the host shares its address
    /// book again.
    Addrs(Vec<Vec<u8>>),
    /// To the host: the next chunk of the [`RoomSnapshot`](cipher_cards_protocol::RoomSnapshot)
    /// at checkpoint `seq`, from byte `offset` on; answered with [`Response::Snapshot`]
    /// (from the start of a newer snapshot if the host trimmed again meanwhile). Appended
    /// last so the other variants keep their encoding.
    FetchSnapshot {
        /// The snapshot's checkpoint entry.
        seq: u64,
        /// First byte wanted.
        offset: u64,
    },
}

impl Request {
    /// The variant's name, for diagnostics (never the payload).
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Request::Hello { .. } => "hello",
            Request::FetchLog { .. } => "fetch-log",
            Request::Submit(_) => "submit",
            Request::Sequenced(_) => "sequenced",
            Request::Endorse(_) => "endorse",
            Request::CheckpointSig { .. } => "checkpoint-sig",
            Request::Checkpoint(_) => "checkpoint",
            Request::Describe => "describe",
            Request::Peers(_) => "peers",
            Request::Addrs(_) => "addrs",
            Request::FetchSnapshot { .. } => "fetch-snapshot",
        }
    }
}

/// Most addresses kept per peer in the address book.
pub const MAX_PEER_ADDRS: usize = 8;

/// Longest encoded address kept in the address book; longer ones are dropped.
pub const MAX_ADDR_BYTES: usize = 128;

/// One peer's entry in the address book ([`Request::Peers`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddrs {
    /// The encoded libp2p peer id.
    pub peer: Vec<u8>,
    /// Encoded multiaddrs it listens on.
    pub addrs: Vec<Vec<u8>>,
}

/// A motion the host asks the voters to co-sign.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Motion {
    /// Kick a seat for a stall or a rejected dealer message.
    Kick(KickMotion),
    /// Time out a disconnected seat.
    Timeout(TimeoutMotion),
    /// Confirm the node taking over as the room's host, after the last logged entry.
    Handover(HandoverMotion),
}

/// The answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    /// The room's genesis and current log length.
    Room {
        /// The genesis; its hash is the room id.
        genesis: Box<RoomGenesis>,
        /// Entries logged so far.
        len: u64,
    },
    /// A chunk of the log.
    Log {
        /// Consecutive entries from the requested position (empty at the end).
        entries: Vec<LogEntry>,
        /// Entries logged so far.
        len: u64,
    },
    /// The submitted envelope was logged at `seq`.
    Accepted {
        /// Its log position.
        seq: u64,
    },
    /// The submitted envelope was signed for another log position; the log holds `len`
    /// entries. Re-sign once caught up.
    Stale {
        /// Entries logged so far.
        len: u64,
    },
    /// The host's session rejected the envelope.
    Rejected {
        /// Why.
        reason: String,
    },
    /// Received.
    Ack,
    /// This seat's signature on the motion.
    Endorsed(Signature),
    /// This seat will not co-sign the motion.
    Refused {
        /// Why.
        reason: String,
    },
    /// The request needs the host and this peer is not it, or it came from a peer this one
    /// does not take it from.
    Unwanted,
    /// The room already holds as many peers, the host included, as its
    /// [`connection_limit`](cipher_cards_core::RoomSettings::connection_limit); the connection
    /// is closed after this answer.
    Full {
        /// The limit, in peers.
        limit: u8,
    },
    /// The room this host serves, for browsing.
    Info(RoomInfo),
    /// This node is taking over as the room's host and serves nobody yet; ask again
    /// shortly.
    Busy,
    /// A chunk of the encoded [`RoomSnapshot`](cipher_cards_protocol::RoomSnapshot) the
    /// host's trimmed log starts after. Appended last so the other variants keep their
    /// encoding.
    Snapshot {
        /// The snapshot's checkpoint entry; the log continues at `seq + 1`.
        seq: u64,
        /// Position of `bytes` in the encoding.
        offset: u64,
        /// Length of the whole encoding.
        total: u64,
        /// At most [`SNAPSHOT_CHUNK`] bytes.
        bytes: Vec<u8>,
    },
}

impl Response {
    /// The variant's name, for diagnostics (never the payload).
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Response::Room { .. } => "room",
            Response::Log { .. } => "log",
            Response::Accepted { .. } => "accepted",
            Response::Stale { .. } => "stale",
            Response::Rejected { .. } => "rejected",
            Response::Ack => "ack",
            Response::Endorsed(_) => "endorsed",
            Response::Refused { .. } => "refused",
            Response::Unwanted => "unwanted",
            Response::Full { .. } => "full",
            Response::Info(_) => "info",
            Response::Busy => "busy",
            Response::Snapshot { .. } => "snapshot",
        }
    }
}

/// Most snapshot bytes in one [`Response::Snapshot`]: one maximal envelope's worth, so the
/// frame stays under [`MAX_FRAME_BYTES`].
pub const SNAPSHOT_CHUNK: usize = MAX_ENVELOPE_BYTES;

/// What a host tells a room browser: public room facts only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RoomInfo {
    /// The room.
    pub room_id: RoomId,
    /// Its game.
    pub game: GameId,
    /// Its phase ([`Phase::name`](cipher_cards_core::Phase::name)).
    pub phase: String,
    /// Seated and pending players.
    pub players: u8,
    /// The hand number (0 before the game starts).
    pub hand_number: u32,
    /// Peers in the room now, the host included (players and spectators).
    pub peers: u8,
    /// The room's connection limit, in peers, the host included.
    pub connection_limit: u8,
}

/// Why a frame was refused before it was read or written.
#[derive(Debug, thiserror::Error)]
#[error("a {size}-byte frame is over the {max}-byte cap")]
pub struct FrameTooLarge {
    /// The announced or encoded size.
    pub size: usize,
    /// [`MAX_FRAME_BYTES`].
    pub max: usize,
}

fn too_large(size: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        FrameTooLarge {
            size,
            max: MAX_FRAME_BYTES,
        },
    )
}

/// Reads one length-prefixed frame (a little-endian `u32` length, then the bytes). A length
/// over [`MAX_FRAME_BYTES`] fails with [`io::ErrorKind::InvalidData`] before any of the
/// frame is read or allocated.
pub async fn read_frame<T: AsyncRead + Unpin>(io: &mut T) -> io::Result<Vec<u8>> {
    let mut prefix = [0u8; 4];
    io.read_exact(&mut prefix).await?;
    let size = usize::try_from(u32::from_le_bytes(prefix)).map_err(|_| too_large(usize::MAX))?;
    if size > MAX_FRAME_BYTES {
        return Err(too_large(size));
    }
    let mut frame = vec![0; size];
    io.read_exact(&mut frame).await?;
    Ok(frame)
}

/// Writes one length-prefixed frame; a frame over [`MAX_FRAME_BYTES`] is refused unsent.
pub async fn write_frame<T: AsyncWrite + Unpin>(io: &mut T, frame: &[u8]) -> io::Result<()> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(too_large(frame.len()));
    }
    let prefix = u32::try_from(frame.len()).map_err(|_| too_large(frame.len()))?;
    io.write_all(&prefix.to_le_bytes()).await?;
    io.write_all(frame).await
}

fn invalid(e: cipher_cards_protocol::ProtocolError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

/// The request-response codec: postcard [`Request`]s and [`Response`]s in size-capped
/// frames; trailing bytes are rejected.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameCodec;

#[async_trait]
impl request_response::Codec for FrameCodec {
    type Protocol = StreamProtocol;
    type Request = Request;
    type Response = Response;

    async fn read_request<T>(&mut self, _: &StreamProtocol, io: &mut T) -> io::Result<Request>
    where
        T: AsyncRead + Unpin + Send,
    {
        decode(&read_frame(io).await?, "request").map_err(invalid)
    }

    async fn read_response<T>(&mut self, _: &StreamProtocol, io: &mut T) -> io::Result<Response>
    where
        T: AsyncRead + Unpin + Send,
    {
        decode(&read_frame(io).await?, "response").map_err(invalid)
    }

    async fn write_request<T>(
        &mut self,
        _: &StreamProtocol,
        io: &mut T,
        req: Request,
    ) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, &encode(&req, "request").map_err(invalid)?).await
    }

    async fn write_response<T>(
        &mut self,
        _: &StreamProtocol,
        io: &mut T,
        res: Response,
    ) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, &encode(&res, "response").map_err(invalid)?).await
    }
}

/// Entries from the front of `entries` that fit in one [`Response::Log`] frame; at least
/// one if any (an entry holds one capped envelope, which always fits).
pub(crate) fn log_chunk(entries: &[LogEntry]) -> Vec<LogEntry> {
    const HEADROOM: usize = 1 << 10;
    let mut size = 0;
    let mut chunk = Vec::new();
    for entry in entries {
        // seq and length varints (at most 10 bytes each) plus the previous hash.
        let entry_size = entry.payload.len() + 52;
        if !chunk.is_empty() && size + entry_size > MAX_FRAME_BYTES - HEADROOM {
            break;
        }
        size += entry_size;
        chunk.push(entry.clone());
    }
    chunk
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use cipher_cards_core::Digest;
    use futures::executor::block_on;
    use libp2p::request_response::Codec;

    use super::*;

    /// A reader that counts the bytes taken from it and never ends.
    struct Endless {
        read: usize,
    }

    impl AsyncRead for Endless {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            buf.fill(0xff);
            self.read += buf.len();
            Poll::Ready(Ok(buf.len()))
        }
    }

    #[test]
    fn frames_round_trip() {
        let requests = [
            Request::Hello {
                addrs: vec![vec![1, 2], vec![3]],
                len: 12,
            },
            Request::FetchLog { from: 7 },
            Request::Submit(vec![1, 2, 3]),
            Request::Sequenced(vec![4; 300]),
            Request::CheckpointSig {
                seq: 9,
                sig: Signature::from_bytes(&[5; 64]),
            },
            Request::Describe,
            Request::Peers(vec![PeerAddrs {
                peer: vec![0, 1],
                addrs: vec![vec![4; 20]],
            }]),
            Request::Addrs(vec![vec![5; 30]]),
            Request::FetchSnapshot { seq: 9, offset: 4 },
        ];
        for req in requests {
            let mut buf = Vec::new();
            block_on(FrameCodec.write_request(&PROTOCOL, &mut buf, req.clone())).unwrap();
            let mut reader = &buf[..];
            assert_eq!(
                block_on(FrameCodec.read_request(&PROTOCOL, &mut reader)).unwrap(),
                req
            );
            assert!(reader.is_empty());
        }
        let responses = [
            Response::Stale { len: 3 },
            Response::Full { limit: 9 },
            Response::Info(RoomInfo {
                room_id: RoomId([2; 32]),
                game: GameId::new("high-card").unwrap(),
                phase: "lobby".into(),
                players: 3,
                hand_number: 0,
                peers: 4,
                connection_limit: 16,
            }),
            Response::Busy,
            Response::Snapshot {
                seq: 9,
                offset: 0,
                total: 3,
                bytes: vec![1, 2, 3],
            },
        ];
        for res in responses {
            let mut buf = Vec::new();
            block_on(FrameCodec.write_response(&PROTOCOL, &mut buf, res.clone())).unwrap();
            assert_eq!(
                block_on(FrameCodec.read_response(&PROTOCOL, &mut &buf[..])).unwrap(),
                res
            );
        }
    }

    #[test]
    fn a_full_address_book_fits_in_a_frame() {
        let entry = PeerAddrs {
            peer: vec![0xff; 64],
            addrs: vec![vec![0xff; MAX_ADDR_BYTES]; MAX_PEER_ADDRS],
        };
        let book = Request::Peers(vec![entry; usize::from(u8::MAX)]);
        assert!(encode(&book, "request").unwrap().len() <= MAX_FRAME_BYTES);
    }

    #[test]
    fn an_oversized_frame_is_refused_before_it_is_buffered() {
        // The prefix announces 4 GiB; only the 4 prefix bytes are read.
        let mut reader = Endless { read: 0 };
        let error = block_on(read_frame(&mut reader)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(reader.read, 4);
        assert!(error.to_string().contains("over the"));

        let mut at_cap = (u32::try_from(MAX_FRAME_BYTES + 1).unwrap())
            .to_le_bytes()
            .to_vec();
        at_cap.extend([0; 16]);
        assert_eq!(
            block_on(read_frame(&mut &at_cap[..])).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let mut sink = Vec::new();
        let error = block_on(write_frame(&mut sink, &vec![0; MAX_FRAME_BYTES + 1])).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(sink.is_empty(), "nothing is written");
        // A maximal envelope fits.
        let submit = Request::Submit(vec![0; MAX_ENVELOPE_BYTES]);
        block_on(FrameCodec.write_request(&PROTOCOL, &mut sink, submit)).unwrap();
    }

    #[test]
    fn garbage_and_trailing_bytes_do_not_decode() {
        let mut buf = Vec::new();
        block_on(write_frame(&mut buf, &[0xff, 0xff])).unwrap();
        assert!(block_on(FrameCodec.read_request(&PROTOCOL, &mut &buf[..])).is_err());
        let mut frame = encode(&Request::Describe, "request").unwrap();
        frame.push(0);
        let mut buf = Vec::new();
        block_on(write_frame(&mut buf, &frame)).unwrap();
        assert!(block_on(FrameCodec.read_request(&PROTOCOL, &mut &buf[..])).is_err());
    }

    #[test]
    fn log_chunks_fit_in_a_frame() {
        let entry = |seq, size| LogEntry {
            seq,
            prev_hash: Digest::ZERO,
            payload: vec![7; size],
        };
        let entries: Vec<LogEntry> = (0..5).map(|s| entry(s, MAX_ENVELOPE_BYTES / 2)).collect();
        let chunk = log_chunk(&entries);
        assert_eq!(chunk.len(), 2);
        let res = Response::Log {
            entries: chunk,
            len: 5,
        };
        assert!(encode(&res, "response").unwrap().len() <= MAX_FRAME_BYTES);
        let big = [entry(0, MAX_ENVELOPE_BYTES), entry(1, 64 << 10)];
        assert_eq!(log_chunk(&big).len(), 1);
        let res = Response::Log {
            entries: log_chunk(&big),
            len: 2,
        };
        assert!(encode(&res, "response").unwrap().len() <= MAX_FRAME_BYTES);
        assert!(log_chunk(&[]).is_empty());
    }

    #[test]
    fn a_full_snapshot_chunk_fits_in_a_frame() {
        let res = Response::Snapshot {
            seq: u64::MAX,
            offset: u64::MAX,
            total: u64::MAX,
            bytes: vec![0xff; SNAPSHOT_CHUNK],
        };
        assert!(encode(&res, "response").unwrap().len() <= MAX_FRAME_BYTES);
    }
}
