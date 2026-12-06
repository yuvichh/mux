//! The wire protocol.
//!
//! Every request travels on its own bidirectional QUIC stream. The requester
//! sends one framed [`Call`] and closes its side; the responder answers
//! with one framed [`Response`], followed by raw payload bytes when the
//! response announces them. A frame is a big-endian `u32` length and a
//! postcard-encoded message.

use crate::error::{Error, Result};
use iroh::endpoint::{RecvStream, SendStream};
use model::access::Proof;
use model::artifact::{Bitfield, Hash};
use model::place::Arrived;
use model::ticket::NodeId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Protocol identifier negotiated during the TLS handshake.
pub const ALPN: &[u8] = b"mux/5";

/// Requests are tiny; anything larger is a misbehaving peer.
pub const MAX_REQUEST_BYTES: usize = 1024;

/// Bounds a response frame. The largest is a status reply, whose bitfield
/// needs one bit per chunk.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// The sender computes at most 16 MiB of chunk data per page. Pages are
/// contiguous on the wire, so a receiver can time out a stalled page.
pub(crate) fn hint_page_chunks(chunk_size: u32) -> u32 {
    (16 * 1024 * 1024 / chunk_size.max(1)).max(1)
}

/// The first frame on a new stream: a request, and the proof that the
/// requester knows the secret of what it asks for.
///
/// The proof is beside every request and not once for a connection, so
/// that no request can be answered before it has been looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    /// What [`Secret::proof`](model::access::Secret::proof) gives for the
    /// two ends of this connection.
    pub proof: Proof,
    /// What is asked for.
    pub request: Request,
}

/// What a peer is asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// The encoded manifest of an artifact.
    Manifest {
        /// The id of the artifact whose manifest is wanted.
        artifact: Hash,
    },
    /// Which chunks the peer holds and, in a swarm, which other peers it
    /// knows.
    Status {
        /// The content id being asked about. Peers that hold the same
        /// content under different names, permissions or times are one
        /// swarm.
        content: Hash,
        /// Whether the requester serves this content too, and asks to be
        /// told of to the others of the swarm. Only a swarm lists anyone.
        listed: bool,
    },
    /// One chunk.
    Chunk {
        /// The content id the chunk belongs to.
        content: Hash,
        /// Position of the chunk in the content.
        index: u64,
    },
    /// Rolling hashes in manifest chunk order, if available.
    Hints {
        /// Content whose chunks the receiver wants to find locally.
        content: Hash,
    },
    /// The artifacts the peer offers to whoever shows the secret this
    /// request comes with. It is for a machine that knows a secret and not
    /// yet what it opens, as one that was given a code is.
    Offered,
    /// Says that the requester now holds all of this content. A peer that
    /// offered it to one machine can then stop.
    Done {
        /// The content id of what was fetched.
        content: Hash,
    },
}

/// The first frame of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    /// Followed by `len` bytes of encoded manifest.
    Manifest {
        /// Length of the encoded manifest that follows.
        len: u64,
    },
    /// What the peer holds and whom it knows.
    Status(Status),
    /// Followed by `len` bytes of chunk data.
    Chunk {
        /// Length of the chunk that follows.
        len: u32,
    },
    /// The peer does not have what was asked for, or the proof beside
    /// the request is not one for anything it has: the two are not told
    /// apart, so that only who knows a secret learns what a peer holds.
    NotFound,
    /// Followed by one little-endian u64 for each chunk in the manifest.
    Hints,
    /// The requester knows the secret, and is still not let in: what it
    /// asks for is offered to other machines, or as many have fetched it
    /// as may.
    Refused,
    /// The ids of the artifacts the peer offers under the secret that was
    /// shown.
    Offered(Vec<Hash>),
    /// The peer has taken note of what it was told.
    Noted,
}

/// What a peer holds of an artifact and whom else it knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Chunks the peer holds.
    pub have: Have,
    /// Other participants the peer has seen recently. None, unless what
    /// was asked about is a swarm's.
    pub peers: Vec<PeerInfo>,
}

/// A set of chunks, with a short form for a complete artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Have {
    /// Every chunk.
    All,
    /// The chunks whose bits are set.
    Some(Bitfield),
}

impl Have {
    /// Expands into a bitfield of `chunks` bits, rejecting malformed input.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Protocol`] if the bitfield is malformed or does not describe `chunks`
    /// chunks.
    pub fn into_bitfield(self, chunks: u64) -> Result<Bitfield> {
        match self {
            Have::All => Ok(Bitfield::full(chunks)),
            Have::Some(bits) if bits.is_well_formed(chunks) => Ok(bits),
            Have::Some(_) => Err(Error::Protocol("malformed chunk bitfield".into())),
        }
    }
}

/// Another participant: its node id, and what is known of where it is.
///
/// The id is enough to reach a node where nodes are looked up by id.
/// What is known of where it is, is tried first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PeerInfo {
    /// The participant's node id.
    pub node: NodeId,
    /// Addresses it can be dialled at. Only the IP address and port are
    /// sent: an IPv6 scope id or flow label is local to one machine.
    pub addrs: Vec<SocketAddr>,
    /// The web address of a relay it is reached through.
    pub relay: Option<String>,
}

impl PeerInfo {
    /// A participant of which only the id is known.
    pub fn of(node: NodeId) -> Self {
        Self {
            node,
            addrs: Vec::new(),
            relay: None,
        }
    }

    /// A participant that can be dialled at `addr`.
    pub fn at(node: NodeId, addr: SocketAddr) -> Self {
        Self {
            addrs: vec![addr],
            ..Self::of(node)
        }
    }
}

/// Writes one length-prefixed message.
///
/// # Errors
///
/// Returns [`Error::Protocol`] if the message cannot be encoded, and a transport error if the
/// stream fails.
pub async fn write_frame<T: Serialize>(send: &mut SendStream, message: &T) -> Result<()> {
    let body = postcard::to_allocvec(message).map_err(|e| Error::Protocol(e.to_string()))?;
    let len = u32::try_from(body.len()).map_err(|_| Error::Protocol("frame too large".into()))?;
    send.write_all(&len.to_be_bytes()).await?;
    send.write_all(&body).await?;
    Ok(())
}

/// Reads one length-prefixed message of at most `max` bytes.
///
/// # Errors
///
/// Returns [`Error::Protocol`] if the frame is too large or cannot be decoded, and a transport
/// error if the stream fails.
pub async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream, max: usize) -> Result<T> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        return Err(Error::Protocol(format!(
            "frame of {len} bytes exceeds the {max} byte limit"
        )));
    }
    let body = read_payload(recv, len, &Arrived::default()).await?;
    postcard::from_bytes(&body).map_err(|e| Error::Protocol(e.to_string()))
}

/// Reads exactly `len` raw bytes, and adds them to `arrived` as they come.
///
/// # Errors
///
/// Returns a transport error if the stream ends early.
pub async fn read_payload(recv: &mut RecvStream, len: usize, arrived: &Arrived) -> Result<Vec<u8>> {
    let mut payload = vec![0u8; len];
    let mut filled = 0;
    while filled < len {
        let read = recv.read(&mut payload[filled..]).await?;
        let read = read.ok_or_else(|| Error::Transport("the stream ended early".into()))?;
        filled += read;
        arrived.add(read);
    }
    Ok(payload)
}

/// What is sent is what two builds agree on. These tests hold every
/// message to the bytes it has always been sent as, and the protocol
/// page to the code.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::page;
    use std::fmt::Debug;

    fn hash(byte: u8) -> Hash {
        Hash::from_bytes([byte; 32])
    }

    /// A message as it is sent, each byte in hex.
    fn sent<T: Serialize>(message: &T) -> String {
        model::hex::encode(&postcard::to_allocvec(message).unwrap())
    }

    /// The number a request is sent as. A request that is added does not
    /// build here until it has a number, and the tests below then ask
    /// for it in [`requests`].
    fn number_of(request: &Request) -> usize {
        match request {
            Request::Manifest { .. } => 0,
            Request::Status { .. } => 1,
            Request::Chunk { .. } => 2,
            Request::Hints { .. } => 3,
            Request::Offered => 4,
            Request::Done { .. } => 5,
        }
    }

    /// The same, for a response and [`responses`].
    fn number_of_answer(response: &Response) -> usize {
        match response {
            Response::Manifest { .. } => 0,
            Response::Status(_) => 1,
            Response::Chunk { .. } => 2,
            Response::NotFound => 3,
            Response::Hints => 4,
            Response::Refused => 5,
            Response::Offered(_) => 6,
            Response::Noted => 7,
        }
    }

    /// Every request, in the order of the numbers, each with the bytes it
    /// is sent as.
    fn requests() -> Vec<(Request, &'static str)> {
        vec![
            (
                Request::Manifest {
                    artifact: hash(0x11),
                },
                concat!(
                    "00",
                    "1111111111111111111111111111111111111111111111111111111111111111",
                ),
            ),
            (
                Request::Status {
                    content: hash(0x22),
                    listed: true,
                },
                concat!(
                    "01",
                    "2222222222222222222222222222222222222222222222222222222222222222",
                    "01",
                ),
            ),
            (
                Request::Chunk {
                    content: hash(0x33),
                    index: 300,
                },
                concat!(
                    "02",
                    "3333333333333333333333333333333333333333333333333333333333333333",
                    "ac02", // 300
                ),
            ),
            (
                Request::Hints {
                    content: hash(0x44),
                },
                concat!(
                    "03",
                    "4444444444444444444444444444444444444444444444444444444444444444",
                ),
            ),
            (Request::Offered, "04"),
            (
                Request::Done {
                    content: hash(0x55),
                },
                concat!(
                    "05",
                    "5555555555555555555555555555555555555555555555555555555555555555",
                ),
            ),
        ]
    }

    /// Every response, in the order of the numbers, each with the bytes
    /// it is sent as. `Status` is here twice: for a peer that holds every
    /// chunk and knows of nobody, and for one that holds some and knows
    /// of another.
    fn responses() -> Vec<(Response, &'static str)> {
        // Ten chunks, of which the first and the last are held.
        let mut held = Bitfield::new(10);
        held.set(0);
        held.set(9);
        let other = PeerInfo {
            node: NodeId::from_bytes([0x77; 32]),
            addrs: vec![
                "10.0.0.5:4433".parse().unwrap(),
                "[2001:db8::1]:443".parse().unwrap(),
            ],
            relay: Some("https://relay.example./".into()),
        };
        vec![
            (Response::Manifest { len: 300 }, "00ac02"),
            (
                Response::Status(Status {
                    have: Have::All,
                    peers: Vec::new(),
                }),
                concat!(
                    "01", "00", // every chunk
                    "00", // and no peers
                ),
            ),
            (
                Response::Status(Status {
                    have: Have::Some(held),
                    peers: vec![other],
                }),
                concat!(
                    "01",
                    "01",   // some chunks:
                    "0a",   // of ten,
                    "02",   // in two bytes,
                    "0102", // the lowest bit first
                    "01",   // one peer: its node id,
                    "7777777777777777777777777777777777777777777777777777777777777777",
                    "02",       // two addresses:
                    "00",       // one of IPv4,
                    "0a000005", // 10.0.0.5
                    "d122",     // port 4433
                    "01",       // and one of IPv6,
                    "20010db8000000000000000000000001",
                    "bb03", // port 443
                    "01",   // and a relay,
                    "17",   // of 23 bytes
                    "68747470733a2f2f72656c61792e6578616d706c652e2f",
                ),
            ),
            (Response::Chunk { len: 5 }, "0205"),
            (Response::NotFound, "03"),
            (Response::Hints, "04"),
            (Response::Refused, "05"),
            (
                Response::Offered(vec![hash(0x66)]),
                concat!(
                    "06",
                    "01", // one id
                    "6666666666666666666666666666666666666666666666666666666666666666",
                ),
            ),
            (Response::Noted, "07"),
        ]
    }

    /// Checks that `messages` are in the order of their numbers with none
    /// left out, that each is sent as the bytes beside it, and that those
    /// bytes are read back as the message.
    fn check<T>(messages: Vec<(T, &'static str)>, kinds: usize, number_of: fn(&T) -> usize)
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        let mut numbers: Vec<usize> = messages
            .iter()
            .map(|(message, _)| number_of(message))
            .collect();
        numbers.dedup();
        assert_eq!(
            numbers,
            (0..kinds).collect::<Vec<_>>(),
            "a kind is not here"
        );
        for (message, bytes) in messages {
            assert_eq!(sent(&message), bytes, "{message:?} is sent as other bytes");
            // The number of its kind comes first.
            assert_eq!(bytes[..2], format!("{:02x}", number_of(&message)));
            let read: T = postcard::from_bytes(&model::hex::decode(bytes).unwrap()).unwrap();
            assert_eq!(read, message);
        }
    }

    /// A request that is moved, or gains, loses or moves a field, is one
    /// the builds before this one cannot read.
    #[test]
    fn every_request_is_sent_as_it_always_was() {
        check(requests(), 6, number_of);
    }

    #[test]
    fn every_response_is_sent_as_it_always_was() {
        check(responses(), 8, number_of_answer);
    }

    /// The first frame of a stream is the proof and then the request.
    #[test]
    fn a_call_is_sent_as_it_always_was() {
        let call = Call {
            proof: Proof::from_bytes([0xaa; 32]),
            request: Request::Status {
                content: hash(0x22),
                listed: false,
            },
        };
        let bytes = concat!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "01",
            "2222222222222222222222222222222222222222222222222222222222222222",
            "00",
        );
        assert_eq!(sent(&call), bytes);
        let read: Call = postcard::from_bytes(&model::hex::decode(bytes).unwrap()).unwrap();
        assert_eq!(read, call);
    }

    /// A message as the page writes it: its name, and the names of its
    /// fields in order.
    fn written<T: Debug>(message: &T) -> String {
        let shown = format!("{message:?}");
        let Some((name, fields)) = shown.split_once(" { ") else {
            return name_of(message);
        };
        let fields: Vec<&str> = fields
            .split(", ")
            .filter_map(|field| Some(field.split_once(": ")?.0))
            .collect();
        format!("{name} {{ {} }}", fields.join(", "))
    }

    /// The name of a message's kind.
    fn name_of<T: Debug>(message: &T) -> String {
        let shown = format!("{message:?}");
        let name = shown.split([' ', '(']).next().unwrap_or_default();
        name.to_owned()
    }

    /// The page's table of messages has the requests in the order of
    /// their numbers, each with its fields in the order they are sent,
    /// and answers each with a response there is. Under it, the page
    /// gives the numbers.
    #[test]
    fn the_page_lists_the_messages_as_they_are_numbered() {
        let text = page::read();
        let rows = page::table(&text, "Request");
        let ticked = |cell: &str| cell.trim_matches('`').to_owned();
        let listed: Vec<String> = rows.iter().map(|(_, cells)| ticked(&cells[0])).collect();
        let mut sent: Vec<String> = requests()
            .iter()
            .map(|(request, _)| written(request))
            .collect();
        sent.dedup();
        assert_eq!(
            listed,
            sent,
            "{}:{}: the table lists the first as the requests, and the code numbers them from \
             0 as the second",
            page::PATH,
            rows[0].0
        );
        page::says(
            &text,
            "Requests are numbered from 0 in the order of the table.",
            "requests numbered from 0",
        );

        let mut answers: Vec<String> = responses()
            .iter()
            .map(|(answer, _)| name_of(answer))
            .collect();
        answers.dedup();
        for (line, cells) in &rows {
            let answer = ticked(&cells[1]);
            let name = answer.split([' ', '(']).next().unwrap_or_default();
            assert!(
                answers.iter().any(|known| known == name),
                "{}:{line}: answers with `{answer}`, and the responses are {answers:?}",
                page::PATH
            );
        }
        let numbered: Vec<String> = answers
            .iter()
            .enumerate()
            .map(|(number, name)| format!("`{name}` {number}"))
            .collect();
        page::says(
            &text,
            &format!("Responses are numbered {}.", page::listed(&numbered)),
            "the responses in this order",
        );
    }

    /// The token two nodes agree on, and how large a frame may be.
    #[test]
    fn the_page_gives_the_token_and_the_limits_of_a_frame() {
        let text = page::read();
        let token = std::str::from_utf8(ALPN).unwrap();
        let alpn = format!("ALPN = {token:?}");
        page::says(
            &text,
            &format!("negotiated with the ALPN token `{token}`"),
            &alpn,
        );
        let version = token
            .strip_prefix("mux/")
            .expect("the token is mux/ and a number");
        page::says(
            &text,
            &format!("This describes protocol version {version},"),
            &alpn,
        );
        page::says(
            &text,
            &format!(
                "Request frames are limited to {} and response frames to {}.",
                page::size(MAX_REQUEST_BYTES),
                page::size(MAX_RESPONSE_BYTES)
            ),
            &format!(
                "MAX_REQUEST_BYTES = {MAX_REQUEST_BYTES} and MAX_RESPONSE_BYTES = \
                 {MAX_RESPONSE_BYTES}"
            ),
        );
    }
}
